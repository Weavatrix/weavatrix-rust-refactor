//! Rust `use` items, read by `syn` rather than by a token walk.
//!
//! The token walk this replaced lost its place on Rust 2024 syntax (`impl Trait + use<'a>` kept
//! it spinning forever) and cut use-trees at commas it guessed. `syn` parses the file, so every
//! `use` item, its outer attributes and its tree are exact; a file `syn` cannot parse is refused.
//!
//! A binding is judged in its own scope. A `use` inside `mod tests { ... }` or a function body
//! counts the occurrences inside those braces only, because nothing outside can name it. An
//! occurrence inside another `use` item counts as its first path segment — `fmt` in
//! `use std::fmt::Write` is resolved through `std`, not through a `fmt` binding — and as the
//! segment right after `self::`, `super::` or `crate::`, which resolve it through a module's own
//! bindings, imports included (`use self::inner::alpha;`, an inline child's
//! `use super::gamma as g;`).
//!
//! A private import is also visible to the module's out-of-line child modules, which reach it
//! through `use super::*` or `super::name`, so their files are read too. A child is looked for
//! where rustc looks: beside a `lib.rs`, `main.rs` or `mod.rs`; under `<stem>/` for any other
//! file; and beside the file as well when it can be a crate root (it sits in `tests/`,
//! `examples/`, `benches/` or `bin/`, or no conventional parent declares it). A child placed
//! with `#[path]`, or declared inside a block, can be anywhere, so every Rust file is read then.
//! A child whose file is not in the graph, or cannot be read, holds the import.
//!
//! A `macro_rules!` macro resolves the items its transcriber names unqualified where it is
//! invoked, so an import whose name only a macro's expansion writes is still used wherever the
//! macro expands. A macro defined in this file is read with the file. The invocations of this
//! file, and of every child module file that can reach a private import, are followed to their
//! definitions anywhere in the repository — by path, through an import or a re-export that
//! renames the macro, and through the macros a transcriber invokes in turn ([`macros`]). A
//! binding an expansion reached names is reported with the macro and its file, not removed; so
//! is every binding when a macro reached has no definition found and is not another crate's.
//!
//! A renamed import is judged as a trait by the name it renames: `use std::fmt::Write as w;`
//! can be used only through `Write`'s methods.
//!
//! A string that spells a path through the binding — `#[serde(with = "hex")]`,
//! `#[validate(custom(function = "check"))]`, `"hex::encode"` — is resolved by a macro through
//! this import without the name occurring as code; such a binding is reported, not removed.
//!
//! A removed group member takes its comma; a group left with one member loses its braces when
//! no comment would go with them; an item left empty is removed with its attributes and doc
//! comments, so a `#[cfg(...)]` never slides onto the next item. Each rewritten item is parsed
//! again and must hold exactly the surviving bindings, and the rewritten file must parse with
//! the same bindings minus the removed ones.

mod macros;

use super::import_usage::{LazyFile, has_extension, link_like};
use super::organize_imports::{
    FILE_NOT_REREAD, Fuel, Outcome, Rewrite, blocked, held_entry, line_at, own_lines, runs,
    same_names, settle, skipped_entry, splice,
};
use crate::lexical::{Classified, Context, Occurrence, code_only, on_fresh_thread};
use blazingly_json::{Value, json};
use macros::{Hold, Imported, Invocation, Macros};
use std::collections::BTreeSet;
use std::str::FromStr;
use syn::spanned::Spanned;
use weavatrix_rust::{NodeKind, RepositoryState};

const RUST_TRAIT: &str = "a CamelCase import can be a trait used only through its methods, so \
     its name not appearing does not prove it is unused";
const RUST_TRAIT_RENAMED: &str = "it renames a CamelCase item, which can be a trait used only \
     through its methods, so the new name not appearing does not prove it is unused";
const RUST_ANON: &str = "`as _` imports a trait for its methods without binding a name, so its \
     use cannot be counted";
const RUST_PUB: &str = "a `pub` or `pub(...)` use is visible to other modules, whose uses are \
     not counted here";
const RUST_GLOB: &str = "a glob import has no single name an occurrence count can prove";
const RUST_SELF: &str = "a `self`, `super` or `crate` import names a module through its path, \
     so it was left in place";
const RUST_CHILD: &str = "a child module of this file names it, and a child module can reach a \
     private import through `use super::*` or a `super::` path";
const RUST_CHILD_UNREAD: &str = "a child module of this file could not be read, or its file is \
     not in the graph, so a use through `super::` cannot be ruled out";
const RUST_MACRO: &str = "the name is used outside this scope and the file defines a \
     `macro_rules!` macro, whose expansion here could use it";
const RUST_INCLUDE: &str = "the file uses `include!`, whose included text is not read here";
const RUST_PATH_STRING: &str = "the name is a segment of a path spelled in a string (an \
     attribute such as `#[serde(with = \"...\")]`, or a `::` path), which a macro can resolve \
     through this import, so it was not removed";
const RUST_UNPARSED: &str = "the file does not parse as Rust, so its use items cannot be read \
     exactly; nothing was judged";
const RUST_SHARED_LINE: &str = "every binding is unused, but the use item shares its line with \
     other code, so it was left in place rather than cut out of the line";
const RUST_NOT_REREAD: &str = "the rewritten use item did not parse back with exactly the \
     surviving bindings, so it was left in place";
const RUST_FILE_UNPARSED: &str = "the file would not parse as Rust after this rewrite, so it was \
     left in place";

/// One binding: `name`, `name as alias`, `self` or `self as alias`.
struct Leaf {
    /// The name the scope sees: the alias, or for `self` the module it names.
    local: String,
    /// The name it renames: the segment before `as`, or for `self` the module it names.
    original: String,
    /// The element's bytes, `name` through `alias`.
    start: usize,
    end: usize,
    is_self: bool,
}

enum Tree {
    /// `prefix::rest`.
    Path(Box<Tree>),
    Leaf(Leaf),
    /// `*`, at the byte it starts at.
    Glob(usize),
    /// `{ a, b }`: the offsets of `{` and one past `}`, and the members.
    Group {
        open: usize,
        close: usize,
        items: Vec<Element>,
    },
}

/// One member of a group and the bytes it occupies.
struct Element {
    start: usize,
    end: usize,
    tree: Tree,
}

struct UseItem {
    /// The first byte of its first outer attribute or doc comment, or of the item.
    start: usize,
    /// The first byte of `pub` or `use`.
    body: usize,
    /// One past its `;`.
    end: usize,
    public: bool,
    /// The braces whose contents see the binding, or the whole file.
    scope: (usize, usize),
    nested: bool,
    tree: Tree,
    /// Where each path segment that resolves against a module's bindings starts.
    roots: Vec<usize>,
}

/// An out-of-line `mod name;`, whose file is a child module.
struct ChildModule {
    at: usize,
    /// Its path below this file's module directory: the inline modules around it, then its name.
    relative: String,
    /// It, or an inline module around it, is placed with `#[path]`, or it is declared inside a
    /// block: its file can be anywhere.
    anywhere: bool,
}

#[derive(Default)]
struct Parsed {
    items: Vec<UseItem>,
    children: Vec<ChildModule>,
    /// Every `#[...]` and `#![...]`, `#` through `]`; a doc comment is one too.
    attributes: Vec<(usize, usize)>,
    /// Every literal token.
    literals: Vec<(usize, usize)>,
    /// Every name a use item binds, globs included, as macro resolution reads them.
    imports: Vec<Imported>,
}

pub(super) fn organize(
    state: &RepositoryState,
    path: &str,
    source: &str,
) -> Result<Outcome, Value> {
    let Some(parsed) = parse(source) else {
        return Err(blocked(path, RUST_UNPARSED));
    };
    let mut judge = Judge::new(state, path, source, &parsed);
    let mut outcome = Outcome {
        statements: parsed.items.len(),
        ..Outcome::default()
    };
    for item in &parsed.items {
        let removed = judge.item(item, &mut outcome);
        if removed.is_empty() {
            continue;
        }
        match rewrite_item(source, item, &removed) {
            Ok(rewrite) => outcome.rewrites.push(rewrite),
            Err(reason) => outcome
                .skipped
                .push(skipped_entry(source, item.body, reason)),
        }
    }
    let original = parsed
        .items
        .iter()
        .flat_map(|item| surviving(&item.tree, &[]))
        .collect::<Vec<_>>();
    settle(path, source, &mut outcome, |after, applied| {
        let Some(reparsed) = parse(after) else {
            return Some(RUST_FILE_UNPARSED.to_owned());
        };
        let got = reparsed
            .items
            .iter()
            .flat_map(|item| surviving(&item.tree, &[]))
            .collect();
        (!same_names(got, &original, applied)).then(|| FILE_NOT_REREAD.to_owned())
    })?;
    Ok(outcome)
}

// ---------------------------------------------------------------------------------------------
// Reading the file
// ---------------------------------------------------------------------------------------------

/// The file's use items, child modules, attributes and literals, or `None` when `syn` does not
/// parse it.
fn parse(source: &str) -> Option<Parsed> {
    let masked = masked(source);
    on_fresh_thread(move || {
        let stream = proc_macro2::TokenStream::from_str(&masked).ok()?;
        let mut parsed = Parsed::default();
        if !attributes_and_literals(stream.clone(), masked.len(), &mut parsed) {
            return None;
        }
        let file = syn::parse2::<syn::File>(stream).ok()?;
        let mut reader = Reader {
            parsed,
            fuel: Fuel::for_input(masked.len()),
            modules: Vec::new(),
            displaced: false,
        };
        reader.items(&file.items, (0, masked.len()), false);
        (!reader.fuel.exhausted()).then_some(reader.parsed)
    })
    .flatten()
}

/// The names an item whose name is written inside `written` declares that a `use` item of the
/// same item list — the file, an inline module, a block — also binds: rustc refuses the pair
/// (E0255, "defined multiple times"). `None` when `syn` does not parse `source`.
pub(super) fn imported_beside(
    source: &str,
    written: std::ops::Range<usize>,
) -> Option<Vec<String>> {
    let masked = masked(source);
    on_fresh_thread(move || {
        let stream = proc_macro2::TokenStream::from_str(&masked).ok()?;
        let file = syn::parse2::<syn::File>(stream).ok()?;
        let mut clashes = Vec::new();
        let mut fuel = Fuel::for_input(masked.len());
        let items = file.items.iter().collect::<Vec<_>>();
        clashes_in(&items, &written, &mut clashes, &mut fuel);
        (!fuel.exhausted()).then_some(clashes)
    })
    .flatten()
}

fn clashes_in(
    items: &[&syn::Item],
    written: &std::ops::Range<usize>,
    clashes: &mut Vec<String>,
    fuel: &mut Fuel,
) {
    let mut bound = Vec::new();
    for item in items {
        if let syn::Item::Use(item) = item {
            parsed_names(&item.tree, None, &mut bound);
        }
    }
    for item in items {
        if !fuel.step() {
            return;
        }
        if let Some(ident) = item_ident(item)
            && written.contains(&range(ident.span()).0)
        {
            let name = ident_text(ident);
            if name != "_" && bound.contains(&name) && !clashes.contains(&name) {
                clashes.push(name);
            }
        }
        let bodies = match item {
            syn::Item::Mod(module) => {
                if let Some((_, inner)) = &module.content {
                    let inner = inner.iter().collect::<Vec<_>>();
                    clashes_in(&inner, written, clashes, fuel);
                }
                Vec::new()
            }
            syn::Item::Fn(function) => vec![&*function.block],
            syn::Item::Impl(block) => block
                .items
                .iter()
                .filter_map(|member| match member {
                    syn::ImplItem::Fn(function) => Some(&function.block),
                    _ => None,
                })
                .collect(),
            syn::Item::Trait(definition) => definition
                .items
                .iter()
                .filter_map(|member| match member {
                    syn::TraitItem::Fn(function) => function.default.as_ref(),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        for body in bodies {
            let inner = body
                .stmts
                .iter()
                .filter_map(|statement| match statement {
                    syn::Stmt::Item(item) => Some(item),
                    _ => None,
                })
                .collect::<Vec<_>>();
            clashes_in(&inner, written, clashes, fuel);
        }
    }
}

/// The name an item declares in its module's type or value namespace.
fn item_ident(item: &syn::Item) -> Option<&syn::Ident> {
    match item {
        syn::Item::Fn(function) => Some(&function.sig.ident),
        syn::Item::Struct(item) => Some(&item.ident),
        syn::Item::Enum(item) => Some(&item.ident),
        syn::Item::Union(item) => Some(&item.ident),
        syn::Item::Const(item) => Some(&item.ident),
        syn::Item::Static(item) => Some(&item.ident),
        syn::Item::Type(item) => Some(&item.ident),
        syn::Item::Trait(item) => Some(&item.ident),
        syn::Item::TraitAlias(item) => Some(&item.ident),
        syn::Item::Mod(item) => Some(&item.ident),
        _ => None,
    }
}

/// `source` with a byte-order mark and a shebang line blanked, byte for byte.
///
/// `syn::parse_file` strips both before lexing, which would shift every span; blanking them
/// keeps each span's byte range an offset into `source`.
fn masked(source: &str) -> String {
    let mut text = source.to_owned();
    let skip = if text.starts_with('\u{feff}') {
        text.replace_range(..'\u{feff}'.len_utf8(), "   ");
        3
    } else {
        0
    };
    let rest = &text[skip..];
    if rest.starts_with("#!") && !rest[2..].trim_start().starts_with('[') {
        let line_end = rest.find('\n').map_or(text.len(), |index| skip + index);
        let blank = " ".repeat(line_end - skip);
        text.replace_range(skip..line_end, &blank);
    }
    text
}

/// Records every attribute (`#` or `#!` before a bracket group) and every literal, through all
/// nested groups. `false` when the walk ran out of steps.
fn attributes_and_literals(
    stream: proc_macro2::TokenStream,
    length: usize,
    parsed: &mut Parsed,
) -> bool {
    use proc_macro2::{Delimiter, TokenTree};
    let mut fuel = Fuel::for_input(length);
    let mut pending = vec![stream];
    while let Some(stream) = pending.pop() {
        // The `#` of an attribute whose brackets may come next.
        let mut hash: Option<usize> = None;
        for tree in stream {
            if !fuel.step() {
                return false;
            }
            match tree {
                TokenTree::Punct(punct) if punct.as_char() == '#' => {
                    hash = Some(range(punct.span()).0);
                }
                // `#!` keeps the `#` of an inner attribute pending.
                TokenTree::Punct(punct) if punct.as_char() == '!' => {}
                TokenTree::Group(group) => {
                    if let Some(start) = hash.take()
                        && group.delimiter() == Delimiter::Bracket
                    {
                        parsed.attributes.push((start, range(group.span_close()).1));
                    }
                    pending.push(group.stream());
                }
                TokenTree::Literal(literal) => {
                    hash = None;
                    parsed.literals.push(range(literal.span()));
                }
                TokenTree::Punct(_) | TokenTree::Ident(_) => hash = None,
            }
        }
    }
    true
}

fn range(span: proc_macro2::Span) -> (usize, usize) {
    let bytes = span.byte_range();
    (bytes.start, bytes.end)
}

/// An identifier as occurrences spell it: `r#type` is found as `type`.
fn ident_text(ident: &syn::Ident) -> String {
    let text = ident.to_string();
    if let Some(raw) = text.strip_prefix("r#") {
        return raw.to_owned();
    }
    text
}

/// Whether an attribute places a module's file: `#[path = "..."]`, or a `cfg_attr` that can.
fn places_module(attribute: &syn::Attribute) -> bool {
    attribute.path().is_ident("path")
        || (attribute.path().is_ident("cfg_attr")
            && matches!(&attribute.meta, syn::Meta::List(list)
                if list.tokens.to_string().contains("path")))
}

struct Reader {
    parsed: Parsed,
    fuel: Fuel,
    /// The inline modules around the items being read, outermost first.
    modules: Vec<String>,
    /// The items being read sit in a block, or in an inline module placed with `#[path]`, so a
    /// child module declared among them has no conventional file.
    displaced: bool,
}

impl Reader {
    fn items(&mut self, items: &[syn::Item], scope: (usize, usize), nested: bool) {
        for item in items {
            if !self.fuel.step() {
                return;
            }
            match item {
                syn::Item::Use(item) => self.use_item(item, scope, nested),
                syn::Item::Mod(module) => self.module(module),
                syn::Item::Fn(function) => self.block(&function.block),
                syn::Item::Impl(block) => {
                    for member in &block.items {
                        if let syn::ImplItem::Fn(function) = member {
                            self.block(&function.block);
                        }
                    }
                }
                syn::Item::Trait(definition) => {
                    for member in &definition.items {
                        if let syn::TraitItem::Fn(function) = member
                            && let Some(body) = &function.default
                        {
                            self.block(body);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn module(&mut self, module: &syn::ItemMod) {
        let placed = module.attrs.iter().any(places_module);
        let name = ident_text(&module.ident);
        if let Some((brace, inner)) = &module.content {
            let scope = (range(brace.span.open()).0, range(brace.span.close()).1);
            let displaced = self.displaced;
            self.displaced |= placed;
            self.modules.push(name);
            self.items(inner, scope, true);
            self.modules.pop();
            self.displaced = displaced;
            return;
        }
        let relative = self
            .modules
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(name.as_str()))
            .collect::<Vec<_>>()
            .join("/");
        self.parsed.children.push(ChildModule {
            at: range(module.span()).0,
            relative,
            anywhere: self.displaced || placed,
        });
    }

    /// The items declared directly in a block. Uses deeper inside expressions are not read;
    /// their names still count as occurrences.
    fn block(&mut self, block: &syn::Block) {
        let scope = (
            range(block.brace_token.span.open()).0,
            range(block.brace_token.span.close()).1,
        );
        let displaced = std::mem::replace(&mut self.displaced, true);
        for statement in &block.stmts {
            if let syn::Stmt::Item(item) = statement {
                self.items(std::slice::from_ref(item), scope, true);
            }
        }
        self.displaced = displaced;
    }

    fn use_item(&mut self, item: &syn::ItemUse, scope: (usize, usize), nested: bool) {
        let public = !matches!(item.vis, syn::Visibility::Inherited);
        let body = if public {
            range(item.vis.span()).0
        } else {
            range(item.use_token.span()).0
        };
        let (start, end) = range(item.span());
        let mut roots = Vec::new();
        if item.leading_colon.is_none() {
            collect_roots(&item.tree, &mut roots);
        }
        let head = item.leading_colon.map(|_| "::");
        collect_imports(&item.tree, head, None, &mut self.parsed.imports);
        let tree = self.convert(&item.tree, None);
        self.parsed.items.push(UseItem {
            start: start.min(body),
            body,
            end,
            public,
            scope,
            nested,
            tree,
            roots,
        });
    }

    fn convert(&mut self, tree: &syn::UseTree, parent: Option<&syn::Ident>) -> Tree {
        if !self.fuel.step() {
            return Tree::Glob(0);
        }
        match tree {
            syn::UseTree::Path(path) => {
                Tree::Path(Box::new(self.convert(&path.tree, Some(&path.ident))))
            }
            syn::UseTree::Name(name) => {
                let is_self = name.ident == "self";
                let local = match parent {
                    Some(parent) if is_self => ident_text(parent),
                    _ => ident_text(&name.ident),
                };
                let (start, end) = range(name.ident.span());
                Tree::Leaf(Leaf {
                    original: local.clone(),
                    local,
                    start,
                    end,
                    is_self,
                })
            }
            syn::UseTree::Rename(rename) => {
                let is_self = rename.ident == "self";
                let original = match parent {
                    Some(parent) if is_self => ident_text(parent),
                    _ => ident_text(&rename.ident),
                };
                Tree::Leaf(Leaf {
                    local: ident_text(&rename.rename),
                    original,
                    start: range(rename.ident.span()).0,
                    end: range(rename.rename.span()).1,
                    is_self,
                })
            }
            syn::UseTree::Glob(glob) => Tree::Glob(range(glob.star_token.span()).0),
            syn::UseTree::Group(group) => {
                let mut items = Vec::new();
                for member in &group.items {
                    let (start, end) = range(member.span());
                    let tree = self.convert(member, parent);
                    items.push(Element { start, end, tree });
                }
                Tree::Group {
                    open: range(group.brace_token.span.open()).0,
                    close: range(group.brace_token.span.close()).1,
                    items,
                }
            }
        }
    }
}

/// The path segments of a use tree that resolve against a module's own bindings: the first
/// segment of every path, and the segment after each `self::`, `super::` or `crate::`.
fn collect_roots(tree: &syn::UseTree, roots: &mut Vec<usize>) {
    match tree {
        syn::UseTree::Path(path) => {
            roots.push(range(path.ident.span()).0);
            if path.ident == "self" || path.ident == "super" || path.ident == "crate" {
                collect_roots(&path.tree, roots);
            }
        }
        syn::UseTree::Name(name) => roots.push(range(name.ident.span()).0),
        syn::UseTree::Rename(rename) => roots.push(range(rename.ident.span()).0),
        syn::UseTree::Glob(_) => {}
        syn::UseTree::Group(group) => {
            for member in &group.items {
                collect_roots(member, roots);
            }
        }
    }
}

/// Every name a use tree binds, with the name it renames and the first segment of its path
/// (`::` for a path with a leading `::`).
fn collect_imports(
    tree: &syn::UseTree,
    head: Option<&str>,
    parent: Option<&syn::Ident>,
    imports: &mut Vec<Imported>,
) {
    let head_or = |ident: &syn::Ident| head.map_or_else(|| ident_text(ident), str::to_owned);
    let named = |ident: &syn::Ident| match parent {
        Some(parent) if ident == "self" => ident_text(parent),
        _ => ident_text(ident),
    };
    match tree {
        syn::UseTree::Path(path) => {
            let head = head_or(&path.ident);
            collect_imports(&path.tree, Some(&head), Some(&path.ident), imports);
        }
        syn::UseTree::Name(name) => {
            let original = named(&name.ident);
            imports.push(Imported {
                local: original.clone(),
                original,
                head: head_or(&name.ident),
                glob: false,
            });
        }
        syn::UseTree::Rename(rename) => imports.push(Imported {
            local: ident_text(&rename.rename),
            original: named(&rename.ident),
            head: head_or(&rename.ident),
            glob: false,
        }),
        syn::UseTree::Glob(_) => imports.push(Imported {
            local: "*".to_owned(),
            original: "*".to_owned(),
            head: head.unwrap_or("::").to_owned(),
            glob: true,
        }),
        syn::UseTree::Group(group) => {
            for member in &group.items {
                collect_imports(member, head, parent, imports);
            }
        }
    }
}

/// The names a tree still binds once the leaves starting at `removed` are gone, `*` for a glob.
fn surviving(tree: &Tree, removed: &[usize]) -> Vec<String> {
    let mut names = Vec::new();
    let mut pending = vec![tree];
    while let Some(tree) = pending.pop() {
        match tree {
            Tree::Path(inner) => pending.push(inner),
            Tree::Leaf(leaf) if !removed.contains(&leaf.start) => names.push(leaf.local.clone()),
            Tree::Leaf(_) => {}
            Tree::Glob(_) => names.push("*".to_owned()),
            Tree::Group { items, .. } => {
                pending.extend(items.iter().rev().map(|element| &element.tree));
            }
        }
    }
    names
}

/// The names a parsed use tree binds, in source order, as [`surviving`] names them.
fn parsed_names(tree: &syn::UseTree, parent: Option<&syn::Ident>, names: &mut Vec<String>) {
    match tree {
        syn::UseTree::Path(path) => parsed_names(&path.tree, Some(&path.ident), names),
        syn::UseTree::Name(name) => names.push(match parent {
            Some(parent) if name.ident == "self" => ident_text(parent),
            _ => ident_text(&name.ident),
        }),
        syn::UseTree::Rename(rename) => names.push(ident_text(&rename.rename)),
        syn::UseTree::Glob(_) => names.push("*".to_owned()),
        syn::UseTree::Group(group) => {
            for member in &group.items {
                parsed_names(member, parent, names);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Judging bindings
// ---------------------------------------------------------------------------------------------

/// The child module files of this file, read once and lexed when first searched.
struct Children {
    files: Vec<LazyFile>,
    unreadable: bool,
}

struct Judge<'a> {
    state: &'a RepositoryState,
    path: &'a str,
    source: &'a str,
    parsed: &'a Parsed,
    /// The file, lexed once for every name looked up in it.
    classified: Classified,
    macro_rules: bool,
    include: bool,
    children: Option<Children>,
    /// The repository's `macro_rules!` macros, read when a binding would first be removed.
    macros: Option<Macros>,
    /// This file's macro invocations, read when a binding would first be removed.
    invocations: Option<Vec<Invocation>>,
    /// The child module files that invoke a macro, read once a child module is in the scope of
    /// a binding that would be removed.
    callers: Option<Vec<ChildCaller>>,
}

/// A child module file's macro invocations, with the imports they resolve through.
struct ChildCaller {
    path: String,
    invocations: Vec<Invocation>,
    imports: Vec<Imported>,
}

/// A binding kept because a macro this file or a child module file invokes may expand to its
/// name.
struct MacroHold {
    reason: String,
    /// The definition that spells the name, and its file; none for an unknown macro.
    definition: Option<(String, String)>,
}

impl MacroHold {
    /// The hold for `name`, in this file or in the child module file `child`.
    fn new(hold: &Hold<'_>, name: &str, child: Option<&str>) -> Self {
        let site = child.map_or_else(
            || "this file invokes".to_owned(),
            |child| {
                format!(
                    "the child module file {child}, which can reach this import through `use \
                     super::*` or a `super::` path, invokes"
                )
            },
        );
        match hold {
            Hold::Expands {
                definition,
                invoked,
                resolved,
            } => {
                let (macro_name, file) = (&definition.name, &definition.file);
                let reason = if *resolved {
                    format!(
                        "{site} `{invoked}!`, and the `macro_rules!` macro `{macro_name}` \
                         ({file}) expands to `{name}` where it is invoked (the macro itself, \
                         under an import or a re-export that renames it, or through another \
                         macro its transcriber invokes); a macro's expansion resolves item \
                         names at the call site, so this import may be what it uses and is kept"
                    )
                } else {
                    format!(
                        "{site} `{invoked}!`, another crate's macro this scan does not read, and \
                         the `macro_rules!` macro `{macro_name}` ({file}) expands to `{name}` \
                         where it is invoked; if `{invoked}!` is that macro re-exported under \
                         another name, its expansion resolves `{name}` through this import, so \
                         the import is kept"
                    )
                };
                Self {
                    reason,
                    definition: Some((macro_name.clone(), file.clone())),
                }
            }
            Hold::Unknown {
                invoked,
                missing,
                unread,
            } => {
                let through = if missing == invoked {
                    String::new()
                } else {
                    format!(", whose expansion invokes `{missing}!`")
                };
                let reason = if *unread {
                    format!(
                        "{site} `{invoked}!`{through}, whose definition was not found, and a \
                         Rust file of the repository could not be read or lexed, so a \
                         `macro_rules!` body there naming it cannot be ruled out"
                    )
                } else {
                    format!(
                        "{site} `{invoked}!`{through}, which is not another crate's and has no \
                         `macro_rules!` definition in the repository (a procedural macro, \
                         `#[macro_use] extern crate`, a definition another macro generates), so \
                         its expansion could name it"
                    )
                };
                Self {
                    reason,
                    definition: None,
                }
            }
        }
    }
}

impl<'a> Judge<'a> {
    fn new(state: &'a RepositoryState, path: &'a str, source: &'a str, parsed: &'a Parsed) -> Self {
        let classified = Classified::new(path, source);
        let code = |name: &str| {
            classified
                .occurrences(name)
                .into_iter()
                .filter(|found| found.context.is_code())
                .collect::<Vec<_>>()
        };
        let include = code("include").iter().any(|found| {
            source
                .get(found.end..)
                .is_some_and(|rest| rest.trim_start().starts_with('!'))
        });
        let macro_rules = !code("macro_rules").is_empty();
        Self {
            state,
            path,
            source,
            parsed,
            classified,
            macro_rules,
            include,
            children: None,
            macros: None,
            invocations: None,
            callers: None,
        }
    }

    /// Reports what cannot be judged and returns the start of every leaf that can go.
    fn item(&mut self, item: &UseItem, outcome: &mut Outcome) -> Vec<usize> {
        let mut leaves = Vec::new();
        let mut globs = Vec::new();
        let mut pending = vec![&item.tree];
        while let Some(tree) = pending.pop() {
            match tree {
                Tree::Path(inner) => pending.push(inner),
                Tree::Leaf(leaf) => leaves.push(leaf),
                Tree::Glob(at) => globs.push(*at),
                Tree::Group { items, .. } => {
                    pending.extend(items.iter().rev().map(|element| &element.tree));
                }
            }
        }
        outcome.checked += leaves.len() + globs.len();
        for at in globs {
            let line = line_at(self.source, at);
            outcome.held.push(held_entry("*", RUST_GLOB, line));
        }
        let mut removed = Vec::new();
        for leaf in leaves {
            let line = line_at(self.source, leaf.start);
            if leaf.local == "_" {
                let label = self.source.get(leaf.start..leaf.end).unwrap_or("_");
                outcome.held.push(held_entry(label, RUST_ANON, line));
                continue;
            }
            match self.verdict(item, leaf) {
                Verdict::Used => {}
                Verdict::Hold(reason) => {
                    outcome.held.push(held_entry(&leaf.local, reason, line));
                }
                Verdict::Expands(hold) => {
                    let mut entry = held_entry(&leaf.local, &hold.reason, line);
                    if let Some((definition, file)) = hold.definition {
                        entry["macro"] = json!(definition);
                        entry["macroFile"] = json!(file);
                    }
                    outcome.held.push(entry);
                }
                Verdict::Remove => removed.push(leaf.start),
            }
        }
        removed
    }

    fn verdict(&mut self, item: &UseItem, leaf: &Leaf) -> Verdict {
        let name = leaf.local.as_str();
        let found = self.classified.occurrences(name);
        let (inside, outside) = self.uses(item, &found);
        if inside {
            return Verdict::Used;
        }
        let hold = if item.public {
            Some(RUST_PUB)
        } else if matches!(name, "self" | "super" | "crate" | "Self") {
            Some(RUST_SELF)
        } else if possible_trait(name) {
            Some(RUST_TRAIT)
        } else if possible_trait(&leaf.original) {
            Some(RUST_TRAIT_RENAMED)
        } else if self.include {
            Some(RUST_INCLUDE)
        } else if item.nested && outside && self.macro_rules {
            Some(RUST_MACRO)
        } else if self.spelled_as_path(item, &found) {
            Some(RUST_PATH_STRING)
        } else {
            self.child_hold(item, name)
        };
        if let Some(reason) = hold {
            return Verdict::Hold(reason);
        }
        self.child_macro_hold(item, name)
            .or_else(|| self.macro_hold(name))
            .map_or(Verdict::Remove, Verdict::Expands)
    }

    /// A hold when a macro this file invokes may expand to the name: `macro_rules!` resolves an
    /// item its transcriber names where it is invoked, so the expansion here uses this import
    /// without the name appearing in the file. A macro whose expansion is unknown holds every
    /// binding.
    fn macro_hold(&mut self, name: &str) -> Option<MacroHold> {
        let invocations = self
            .invocations
            .get_or_insert_with(|| macros::invocations(self.path, self.source));
        if invocations.is_empty() {
            return None;
        }
        let table = self.macros.get_or_insert_with(|| Macros::read(self.state));
        let hold = table.holding(invocations, &self.parsed.imports, name)?;
        Some(MacroHold::new(&hold, name, None))
    }

    /// A hold when a macro an out-of-line child module in the item's scope invokes may expand
    /// to the name there, where `use super::*` or a `super::` path reaches this file's private
    /// imports.
    fn child_macro_hold(&mut self, item: &UseItem, name: &str) -> Option<MacroHold> {
        if !self.child_in_scope(item) {
            return None;
        }
        if self.callers.is_none() {
            let children = self
                .children
                .get_or_insert_with(|| child_files(self.state, self.path, &self.parsed.children));
            let callers = children
                .files
                .iter()
                .filter(|file| file.source().contains('!'))
                .map(|file| ChildCaller {
                    path: file.path().to_owned(),
                    invocations: macros::invocations(file.path(), file.source()),
                    imports: parse(file.source())
                        .map(|parsed| parsed.imports)
                        .unwrap_or_default(),
                })
                .filter(|caller| !caller.invocations.is_empty())
                .collect();
            self.callers = Some(callers);
        }
        let callers = self.callers.as_deref().unwrap_or_default();
        if callers.is_empty() {
            return None;
        }
        let table = self.macros.get_or_insert_with(|| Macros::read(self.state));
        callers.iter().find_map(|caller| {
            let hold = table.holding(&caller.invocations, &caller.imports, name)?;
            Some(MacroHold::new(&hold, name, Some(&caller.path)))
        })
    }

    /// Whether an out-of-line child module is declared in the item's scope.
    fn child_in_scope(&self, item: &UseItem) -> bool {
        self.parsed
            .children
            .iter()
            .any(|child| item.scope.0 <= child.at && child.at < item.scope.1)
    }

    /// Whether `name` is used inside the item's scope, and whether anywhere else in the file.
    fn uses(&self, item: &UseItem, found: &[Occurrence]) -> (bool, bool) {
        let mut inside = false;
        let mut outside = false;
        for occurrence in found {
            if !self.counts(item, occurrence) {
                continue;
            }
            if within(item.scope, occurrence) {
                inside = true;
            } else {
                outside = true;
            }
        }
        (inside, outside)
    }

    fn counts(&self, item: &UseItem, occurrence: &Occurrence) -> bool {
        let code = occurrence.context.is_code()
            || (occurrence.context == Context::Comment
                && link_like(self.source, occurrence.start, occurrence.end));
        if !code || within((item.start, item.end), occurrence) {
            return false;
        }
        self.parsed
            .items
            .iter()
            .find(|other| other.body <= occurrence.start && occurrence.end <= other.end)
            .is_none_or(|other| other.roots.contains(&occurrence.start))
    }

    /// Whether a string in the item's scope spells a path with the name as a segment: inside an
    /// attribute (`with = "hex"`), or anywhere once the path has a `::` (`"hex::encode"`).
    fn spelled_as_path(&self, item: &UseItem, found: &[Occurrence]) -> bool {
        found.iter().any(|occurrence| {
            occurrence.context == Context::StringText
                && within(item.scope, occurrence)
                && !within((item.start, item.end), occurrence)
                && self
                    .parsed
                    .literals
                    .iter()
                    .find(|(start, end)| *start <= occurrence.start && occurrence.end <= *end)
                    .and_then(|(start, end)| self.source.get(*start..*end))
                    .and_then(literal_content)
                    .is_some_and(|content| {
                        is_path(content)
                            && (content.contains("::")
                                || self.parsed.attributes.iter().any(|(start, end)| {
                                    *start <= occurrence.start && occurrence.end <= *end
                                }))
                    })
        })
    }

    /// A hold when an out-of-line child module in the item's scope can reach the binding.
    fn child_hold(&mut self, item: &UseItem, name: &str) -> Option<&'static str> {
        if !self.child_in_scope(item) {
            return None;
        }
        let children = self
            .children
            .get_or_insert_with(|| child_files(self.state, self.path, &self.parsed.children));
        let mut named = false;
        for file in &mut children.files {
            if file.names(name) {
                named = true;
                break;
            }
        }
        if named {
            Some(RUST_CHILD)
        } else {
            children.unreadable.then_some(RUST_CHILD_UNREAD)
        }
    }
}

enum Verdict {
    Used,
    Hold(&'static str),
    Expands(MacroHold),
    Remove,
}

fn within(range: (usize, usize), occurrence: &Occurrence) -> bool {
    range.0 <= occurrence.start && occurrence.end <= range.1
}

/// The text between the quotes of a string literal (`"a"`, `r#"a"#`, `b"a"`); `None` for any
/// other literal.
fn literal_content(text: &str) -> Option<&str> {
    let unprefixed = text.trim_start_matches(|character: char| character.is_ascii_alphabetic());
    let hashes = unprefixed.len() - unprefixed.trim_start_matches('#').len();
    let body = unprefixed.get(hashes..)?.strip_prefix('"')?;
    let body = body.get(..body.len().checked_sub(hashes)?)?;
    body.strip_suffix('"')
}

/// Whether `text` is a Rust path: identifiers joined by `::`, maybe with a leading `::`.
fn is_path(text: &str) -> bool {
    let rest = text.strip_prefix("::").unwrap_or(text);
    !rest.is_empty()
        && rest.split("::").all(|segment| {
            let segment = segment.strip_prefix("r#").unwrap_or(segment);
            let mut characters = segment.chars();
            characters
                .next()
                .is_some_and(|first| first.is_alphabetic() || first == '_')
                && characters.all(|character| character.is_alphanumeric() || character == '_')
        })
}

/// Whether a name can be a trait: CamelCase, or a single capital. `ALL_CAPS` is a constant.
fn possible_trait(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
        && (name.chars().any(char::is_lowercase) || name.chars().count() == 1)
}

fn joined(base: &str, relative: &str) -> String {
    if base.is_empty() {
        relative.to_owned()
    } else {
        format!("{base}/{relative}")
    }
}

/// The files of this file's child modules: each child's own file and everything under its
/// directory, in every directory a child can be looked for in — or every Rust file when a child
/// can be anywhere. A child whose own file is not in the graph makes the set unreadable.
fn child_files(state: &RepositoryState, path: &str, children: &[ChildModule]) -> Children {
    let normalized = path.replace('\\', "/");
    let rust_files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|label| has_extension(label, "rs") && *label != normalized)
        .collect::<BTreeSet<_>>();
    let mut unreadable = false;
    let wanted = if children.iter().any(|child| child.anywhere) {
        rust_files
    } else {
        let bases = module_directories(state, &normalized, &rust_files);
        let mut wanted = BTreeSet::new();
        for child in children {
            let stems = bases
                .iter()
                .map(|base| joined(base, &child.relative))
                .collect::<Vec<_>>();
            unreadable |= !stems.iter().any(|stem| {
                rust_files.contains(&format!("{stem}.rs"))
                    || rust_files.contains(&format!("{stem}/mod.rs"))
            });
            for stem in &stems {
                let file = format!("{stem}.rs");
                let folder = format!("{stem}/");
                wanted.extend(
                    rust_files
                        .iter()
                        .filter(|candidate| **candidate == file || candidate.starts_with(&folder))
                        .cloned(),
                );
            }
        }
        wanted
    };
    let mut files = Vec::new();
    for file in wanted {
        match crate::evidence::read_source(state.root(), &file) {
            Some(source) => files.push(LazyFile::new(file, source)),
            None => unreadable = true,
        }
    }
    Children { files, unreadable }
}

/// The directories this file's child modules are looked for in.
///
/// Beside a `lib.rs`, `main.rs` or `mod.rs`; under `<stem>/` for any other file, and beside it
/// as well when the file can be a crate root (`tests/it.rs`, `src/bin/tool.rs`, `build.rs`).
fn module_directories(
    state: &RepositoryState,
    path: &str,
    rust_files: &BTreeSet<String>,
) -> Vec<String> {
    let (directory, file) = path.rsplit_once('/').unwrap_or(("", path));
    if matches!(file, "lib.rs" | "main.rs" | "mod.rs") {
        return vec![directory.to_owned()];
    }
    let stem = file.strip_suffix(".rs").unwrap_or(file);
    let mut bases = vec![joined(directory, stem)];
    if may_be_crate_root(state, directory, stem, rust_files) {
        bases.push(directory.to_owned());
    }
    bases
}

/// Whether `<directory>/<stem>.rs` can be a crate root: it sits in `tests/`, `examples/`,
/// `benches/` or `bin/`, or no conventional parent (`mod.rs`, `lib.rs` or `main.rs` beside it,
/// or `<directory>.rs`) declares `mod <stem>`.
fn may_be_crate_root(
    state: &RepositoryState,
    directory: &str,
    stem: &str,
    rust_files: &BTreeSet<String>,
) -> bool {
    let folder = directory.rsplit('/').next().unwrap_or(directory);
    if matches!(folder, "tests" | "examples" | "benches" | "bin") {
        return true;
    }
    let mut parents = ["mod.rs", "lib.rs", "main.rs"]
        .iter()
        .map(|file| joined(directory, file))
        .collect::<Vec<_>>();
    if !directory.is_empty() {
        parents.push(format!("{directory}.rs"));
    }
    !parents
        .iter()
        .filter(|parent| rust_files.contains(*parent))
        .any(|parent| {
            crate::evidence::read_source(state.root(), parent)
                .is_some_and(|source| declares_module(parent, &source, stem))
        })
}

/// Whether `source` declares `mod name` in its code (not in a comment or a string).
fn declares_module(path: &str, source: &str, name: &str) -> bool {
    let code = code_only(path, source);
    let part = |character: char| character.is_alphanumeric() || character == '_';
    code.match_indices("mod").any(|(at, _)| {
        let before = code[..at].chars().next_back().is_none_or(|c| !part(c));
        let rest = &code[at + "mod".len()..];
        let declared = rest.trim_start();
        before
            && declared.len() < rest.len()
            && declared
                .strip_prefix("r#")
                .unwrap_or(declared)
                .strip_prefix(name)
                .is_some_and(|after| after.chars().next().is_none_or(|c| !part(c)))
    })
}

// ---------------------------------------------------------------------------------------------
// Rewriting an item
// ---------------------------------------------------------------------------------------------

/// The item without the leaves starting at `removed`, checked by parsing it again.
fn rewrite_item(source: &str, item: &UseItem, removed: &[usize]) -> Result<Rewrite, &'static str> {
    let names = removed_names(&item.tree, removed);
    let mut cuts = Vec::new();
    if !prune(source, &item.tree, removed, false, &mut cuts) {
        let (start, end) = own_lines(source, item.start, item.end, "//").ok_or(RUST_SHARED_LINE)?;
        return Ok(Rewrite {
            start,
            end,
            after: String::new(),
            removed: names,
        });
    }
    let after = splice(source, item.start, item.end, &cuts).ok_or(RUST_NOT_REREAD)?;
    let expected = surviving(&item.tree, removed);
    let text = after.clone();
    let reread = on_fresh_thread(move || {
        syn::parse_str::<syn::ItemUse>(&text).ok().map(|parsed| {
            let mut names = Vec::new();
            parsed_names(&parsed.tree, None, &mut names);
            names
        })
    })
    .flatten();
    if reread.as_ref() != Some(&expected) {
        return Err(RUST_NOT_REREAD);
    }
    Ok(Rewrite {
        start: item.start,
        end: item.end,
        after,
        removed: names,
    })
}

fn removed_names(tree: &Tree, removed: &[usize]) -> Vec<String> {
    let mut names = Vec::new();
    let mut pending = vec![tree];
    while let Some(tree) = pending.pop() {
        match tree {
            Tree::Path(inner) => pending.push(inner),
            Tree::Leaf(leaf) if removed.contains(&leaf.start) => names.push(leaf.local.clone()),
            Tree::Group { items, .. } => {
                pending.extend(items.iter().rev().map(|element| &element.tree));
            }
            Tree::Leaf(_) | Tree::Glob(_) => {}
        }
    }
    names
}

/// Collects the cuts that drop the leaves starting at `removed`; `false` when nothing survives.
///
/// `under_path` says the tree follows `prefix::`, where a one-member group can lose its braces.
fn prune(
    source: &str,
    tree: &Tree,
    removed: &[usize],
    under_path: bool,
    cuts: &mut Vec<(usize, usize, String)>,
) -> bool {
    match tree {
        Tree::Path(inner) => prune(source, inner, removed, true, cuts),
        Tree::Leaf(leaf) => !removed.contains(&leaf.start),
        Tree::Glob(_) => true,
        Tree::Group { open, close, items } => {
            let mut keep = Vec::with_capacity(items.len());
            let mut inner = Vec::with_capacity(items.len());
            for element in items {
                let mut own = Vec::new();
                keep.push(prune(source, &element.tree, removed, false, &mut own));
                inner.push(own);
            }
            let survivors = keep
                .iter()
                .enumerate()
                .filter(|(_, kept)| **kept)
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            if survivors.is_empty() {
                return false;
            }
            if let [only] = survivors.as_slice()
                && items.len() > 1
                && under_path
                && let Some(element) = items.get(*only)
                && unwrappable(source, *open, *close, element)
                && let Some(text) = splice(source, element.start, element.end, &inner[*only])
            {
                cuts.push((*open, *close, text));
                return true;
            }
            for (own, kept) in inner.into_iter().zip(&keep) {
                if *kept {
                    cuts.extend(own);
                }
            }
            let spans = items
                .iter()
                .map(|element| (element.start, element.end))
                .collect::<Vec<_>>();
            let drop = keep.iter().map(|kept| !kept).collect::<Vec<_>>();
            cuts.extend(
                runs(source, &spans, &drop, "//")
                    .into_iter()
                    .map(|(start, end)| (start, end, String::new())),
            );
            true
        }
    }
}

/// Whether `prefix::{member}` can become `prefix::member`: not for `self`, and not when a
/// comment inside the braces would go with them.
fn unwrappable(source: &str, open: usize, close: usize, element: &Element) -> bool {
    if matches!(&element.tree, Tree::Leaf(leaf) if leaf.is_self) {
        return false;
    }
    let outside = [
        source.get(open..element.start),
        source.get(element.end..close),
    ];
    outside
        .iter()
        .all(|part| part.is_some_and(|text| !text.contains("//") && !text.contains("/*")))
}

#[cfg(test)]
mod tests {
    use super::{declares_module, is_path, literal_content, masked, parse, possible_trait};

    #[test]
    fn items_keep_their_attributes_and_doc_comments() {
        let source =
            "/// Docs.\n#[cfg(test)]\nuse crate::a::b;\n\nfn f() {\n    use std::fmt;\n}\n";
        let parsed = parse(source).expect("parses");
        assert_eq!(parsed.items.len(), 2);
        assert_eq!(
            parsed.items[0].start, 0,
            "the doc comment belongs to the item"
        );
        assert_eq!(
            &source[parsed.items[0].body..parsed.items[0].end],
            "use crate::a::b;"
        );
        assert!(parsed.items[1].nested);
        assert_eq!(
            &source[parsed.items[1].scope.0..parsed.items[1].scope.1],
            "{\n    use std::fmt;\n}"
        );
    }

    #[test]
    fn precise_capturing_parses() {
        let source = "use crate::a::b;\n\npub fn f<'a>(t: &'a str) -> impl Iterator<Item = char> + use<'a> {\n    let c = t.chars();\n    c\n}\n";
        assert_eq!(parse(source).expect("parses").items.len(), 1);
    }

    #[test]
    fn a_bom_and_a_shebang_keep_offsets() {
        let source = "\u{feff}#!/usr/bin/env run\nuse crate::a::b;\n";
        let text = masked(source);
        assert_eq!(text.len(), source.len());
        let parsed = parse(source).expect("parses");
        assert_eq!(
            &source[parsed.items[0].body..parsed.items[0].end],
            "use crate::a::b;"
        );
    }

    #[test]
    fn camel_case_may_be_a_trait_and_all_caps_may_not() {
        assert!(possible_trait("Write"));
        assert!(possible_trait("T"));
        assert!(!possible_trait("VERSION"));
        assert!(!possible_trait("helper"));
    }

    #[test]
    fn paths_after_self_super_and_crate_are_roots() {
        let source =
            "use self::inner::alpha;\nuse super::{gamma as g, deep::x};\nuse std::fmt::Write;\n";
        let parsed = parse(source).expect("parses");
        let roots = parsed
            .items
            .iter()
            .flat_map(|item| item.roots.iter().map(|at| &source[*at..*at + 5]))
            .collect::<Vec<_>>();
        assert_eq!(
            roots,
            vec!["self:", "inner", "super", "gamma", "deep:", "std::"]
        );
    }

    #[test]
    fn attributes_literals_and_child_modules_are_recorded() {
        let source = "#![allow(dead_code)]\n/// Doc.\n#[derive(Debug)]\nstruct S {\n    #[serde(with = \"hex\")]\n    v: u32,\n}\nmod a {\n    mod b;\n}\n#[path = \"x.rs\"]\nmod c;\nfn f() {\n    let _ = \"s\";\n}\n";
        let parsed = parse(source).expect("parses");
        let attributes = parsed
            .attributes
            .iter()
            .map(|(start, end)| &source[*start..*end])
            .collect::<Vec<_>>();
        assert!(
            attributes.contains(&"#![allow(dead_code)]"),
            "{attributes:?}"
        );
        assert!(
            attributes.contains(&"#[serde(with = \"hex\")]"),
            "{attributes:?}"
        );
        assert!(attributes.contains(&"#[path = \"x.rs\"]"), "{attributes:?}");
        let literals = parsed
            .literals
            .iter()
            .map(|(start, end)| &source[*start..*end])
            .collect::<Vec<_>>();
        assert!(literals.contains(&"\"hex\""), "{literals:?}");
        assert!(literals.contains(&"\"s\""), "{literals:?}");
        let children = parsed
            .children
            .iter()
            .map(|child| (child.relative.as_str(), child.anywhere))
            .collect::<Vec<_>>();
        assert_eq!(children, vec![("a/b", false), ("c", true)]);
    }

    #[test]
    fn string_paths_are_read_exactly() {
        assert_eq!(literal_content("\"hex\""), Some("hex"));
        assert_eq!(literal_content("r#\"a::b\"#"), Some("a::b"));
        assert_eq!(literal_content("'x'"), None);
        assert_eq!(literal_content("12"), None);
        assert!(is_path("hex"));
        assert!(is_path("::crate_x::codec::hex"));
        assert!(!is_path("failed to hex"));
        assert!(!is_path("a::"));
        assert!(!is_path(""));
    }

    #[test]
    fn a_module_declaration_is_found_in_code_only() {
        assert!(declares_module(
            "src/lib.rs",
            "pub mod fixture;\npub mod p;\n",
            "p"
        ));
        assert!(declares_module("src/lib.rs", "pub(crate) mod  p {}\n", "p"));
        assert!(!declares_module("src/lib.rs", "pub mod pp;\n", "p"));
        assert!(!declares_module(
            "src/lib.rs",
            "// mod p;\nfn model() {}\n",
            "p"
        ));
    }
}
