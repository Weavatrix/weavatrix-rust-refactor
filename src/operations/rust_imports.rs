//! Rust `use` items, read by `syn` rather than by a token walk.
//!
//! The token walk this replaced lost its place on Rust 2024 syntax (`impl Trait + use<'a>` kept
//! it spinning forever) and cut use-trees at commas it guessed. `syn` parses the file, so every
//! `use` item, its outer attributes and its tree are exact; a file `syn` cannot parse is refused.
//!
//! A binding is judged in its own scope. A `use` inside `mod tests { ... }` or a function body
//! counts the occurrences inside those braces only, because nothing outside can name it. A
//! private import is also visible to the module's out-of-line child modules, which reach it
//! through `use super::*` or `super::name`, so their files are read too. An occurrence inside
//! another `use` item counts only as that item's first path segment: `fmt` in
//! `use std::fmt::Write` is resolved through `std`, not through a `fmt` binding.
//!
//! A removed group member takes its comma; a group left with one member loses its braces when
//! no comment would go with them; an item left empty is removed with its attributes and doc
//! comments, so a `#[cfg(...)]` never slides onto the next item. Each rewritten item is parsed
//! again and must hold exactly the surviving bindings, and the rewritten file must parse with
//! the same bindings minus the removed ones.

use super::import_usage::{has_extension, link_like};
use super::organize_imports::{
    Fuel, Outcome, Rewrite, blocked, line_at, own_lines, runs, same_names, settle, skipped_entry,
    splice, uncertain_entry,
};
use crate::lexical::{Context, Occurrence, occurrences, on_fresh_thread};
use blazingly_json::Value;
use std::collections::BTreeMap;
use syn::spanned::Spanned;
use weavatrix_rust::{NodeKind, RepositoryState};

const RUST_TRAIT: &str = "a CamelCase import can be a trait used only through its methods, so \
     its name not appearing does not prove it is unused";
const RUST_ANON: &str = "`as _` imports a trait for its methods without binding a name, so its \
     use cannot be counted";
const RUST_PUB: &str = "a `pub` or `pub(...)` use is visible to other modules, whose uses are \
     not counted here";
const RUST_GLOB: &str = "a glob import has no single name an occurrence count can prove";
const RUST_SELF: &str = "a `self`, `super` or `crate` import names a module through its path, \
     so it was left in place";
const RUST_CHILD: &str = "a child module of this file names it, and a child module can reach a \
     private import through `use super::*` or a `super::` path";
const RUST_CHILD_UNREAD: &str = "a child module of this file could not be read, so a use \
     through `super::` cannot be ruled out";
const RUST_MACRO: &str = "the name is used outside this scope and the file defines a \
     `macro_rules!` macro, whose expansion here could use it";
const RUST_INCLUDE: &str = "the file uses `include!`, whose included text is not read here";
const RUST_UNPARSED: &str = "the file does not parse as Rust, so its use items cannot be read \
     exactly; nothing was judged";
const RUST_SHARED_LINE: &str = "every binding is unused, but the use item shares its line with \
     other code, so it was left in place rather than cut out of the line";
const RUST_NOT_REREAD: &str = "the rewritten use item did not parse back with exactly the \
     surviving bindings, so it was left in place";

/// One binding: `name`, `name as alias`, `self` or `self as alias`.
struct Leaf {
    /// The name the scope sees: the alias, or for `self` the module it names.
    local: String,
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
    /// Where each path that resolves against the scope starts.
    roots: Vec<usize>,
}

/// An out-of-line `mod name;`, whose file is a child module.
struct ChildModule {
    at: usize,
    path_attribute: bool,
}

#[derive(Default)]
struct Parsed {
    items: Vec<UseItem>,
    children: Vec<ChildModule>,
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
        parse(after).is_some_and(|reparsed| {
            let got = reparsed
                .items
                .iter()
                .flat_map(|item| surviving(&item.tree, &[]))
                .collect();
            same_names(got, &original, applied)
        })
    })?;
    Ok(outcome)
}

// ---------------------------------------------------------------------------------------------
// Reading the file
// ---------------------------------------------------------------------------------------------

/// The file's use items and child modules, or `None` when `syn` does not parse it.
fn parse(source: &str) -> Option<Parsed> {
    let masked = masked(source);
    on_fresh_thread(move || {
        let file = syn::parse_file(&masked).ok()?;
        let mut reader = Reader {
            parsed: Parsed::default(),
            fuel: Fuel::for_input(masked.len()),
        };
        reader.items(&file.items, (0, masked.len()), false);
        (!reader.fuel.exhausted()).then_some(reader.parsed)
    })
    .flatten()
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

struct Reader {
    parsed: Parsed,
    fuel: Fuel,
}

impl Reader {
    fn items(&mut self, items: &[syn::Item], scope: (usize, usize), nested: bool) {
        for item in items {
            if !self.fuel.step() {
                return;
            }
            match item {
                syn::Item::Use(item) => self.use_item(item, scope, nested),
                syn::Item::Mod(module) => match &module.content {
                    Some((brace, inner)) => {
                        let open = range(brace.span.open()).0;
                        let close = range(brace.span.close()).1;
                        self.items(inner, (open, close), true);
                    }
                    None => self.parsed.children.push(ChildModule {
                        at: range(module.span()).0,
                        path_attribute: module
                            .attrs
                            .iter()
                            .any(|attribute| attribute.path().is_ident("path")),
                    }),
                },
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

    /// The items declared directly in a block. Uses deeper inside expressions are not read;
    /// their names still count as occurrences.
    fn block(&mut self, block: &syn::Block) {
        let scope = (
            range(block.brace_token.span.open()).0,
            range(block.brace_token.span.close()).1,
        );
        for statement in &block.stmts {
            if let syn::Stmt::Item(item) = statement {
                self.items(std::slice::from_ref(item), scope, true);
            }
        }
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
                    local,
                    start,
                    end,
                    is_self,
                })
            }
            syn::UseTree::Rename(rename) => Tree::Leaf(Leaf {
                local: ident_text(&rename.rename),
                start: range(rename.ident.span()).0,
                end: range(rename.rename.span()).1,
                is_self: rename.ident == "self",
            }),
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

/// The first segment of every path in a use tree: the only part that resolves against scope.
fn collect_roots(tree: &syn::UseTree, roots: &mut Vec<usize>) {
    match tree {
        syn::UseTree::Path(path) => roots.push(range(path.ident.span()).0),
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

/// The child module files of this file, read once.
struct Children {
    files: Vec<(String, String)>,
    unreadable: bool,
}

struct Judge<'a> {
    state: &'a RepositoryState,
    path: &'a str,
    source: &'a str,
    parsed: &'a Parsed,
    macro_rules: bool,
    include: bool,
    found: BTreeMap<String, Vec<Occurrence>>,
    children: Option<Children>,
}

impl<'a> Judge<'a> {
    fn new(state: &'a RepositoryState, path: &'a str, source: &'a str, parsed: &'a Parsed) -> Self {
        let code = |name: &str| {
            occurrences(path, source, name)
                .into_iter()
                .filter(|found| found.context.is_code())
                .collect::<Vec<_>>()
        };
        let include = code("include").iter().any(|found| {
            source
                .get(found.end..)
                .is_some_and(|rest| rest.trim_start().starts_with('!'))
        });
        Self {
            state,
            path,
            source,
            parsed,
            macro_rules: !code("macro_rules").is_empty(),
            include,
            found: BTreeMap::new(),
            children: None,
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
            outcome
                .uncertain
                .push(uncertain_entry("*", RUST_GLOB, line));
        }
        let mut removed = Vec::new();
        for leaf in leaves {
            let line = line_at(self.source, leaf.start);
            if leaf.local == "_" {
                let label = self.source.get(leaf.start..leaf.end).unwrap_or("_");
                outcome
                    .uncertain
                    .push(uncertain_entry(label, RUST_ANON, line));
                continue;
            }
            match self.verdict(item, &leaf.local) {
                Verdict::Used => {}
                Verdict::Hold(reason) => {
                    outcome
                        .uncertain
                        .push(uncertain_entry(&leaf.local, reason, line));
                }
                Verdict::Remove => removed.push(leaf.start),
            }
        }
        removed
    }

    fn verdict(&mut self, item: &UseItem, name: &str) -> Verdict {
        let (inside, outside) = self.uses(item, name);
        if inside {
            return Verdict::Used;
        }
        let hold = if item.public {
            Some(RUST_PUB)
        } else if matches!(name, "self" | "super" | "crate" | "Self") {
            Some(RUST_SELF)
        } else if possible_trait(name) {
            Some(RUST_TRAIT)
        } else if self.include {
            Some(RUST_INCLUDE)
        } else if item.nested && outside && self.macro_rules {
            Some(RUST_MACRO)
        } else {
            self.child_hold(item, name)
        };
        hold.map_or(Verdict::Remove, Verdict::Hold)
    }

    /// Whether `name` is used inside the item's scope, and whether anywhere else in the file.
    fn uses(&mut self, item: &UseItem, name: &str) -> (bool, bool) {
        let found = self
            .found
            .entry(name.to_owned())
            .or_insert_with(|| occurrences(self.path, self.source, name))
            .clone();
        let mut inside = false;
        let mut outside = false;
        for occurrence in found {
            if !self.counts(item, &occurrence) {
                continue;
            }
            if item.scope.0 <= occurrence.start && occurrence.end <= item.scope.1 {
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
        if !code || (item.start <= occurrence.start && occurrence.end <= item.end) {
            return false;
        }
        self.parsed
            .items
            .iter()
            .find(|other| other.body <= occurrence.start && occurrence.end <= other.end)
            .is_none_or(|other| other.roots.contains(&occurrence.start))
    }

    /// A hold when an out-of-line child module in the item's scope can reach the binding.
    fn child_hold(&mut self, item: &UseItem, name: &str) -> Option<&'static str> {
        let in_scope = self
            .parsed
            .children
            .iter()
            .any(|child| item.scope.0 <= child.at && child.at < item.scope.1);
        if !in_scope {
            return None;
        }
        let children = self.children.get_or_insert_with(|| {
            let anywhere = self
                .parsed
                .children
                .iter()
                .any(|child| child.path_attribute);
            child_files(self.state, self.path, anywhere)
        });
        let named = children.files.iter().any(|(file, source)| {
            occurrences(file, source, name)
                .iter()
                .any(|found| found.context.is_code())
        });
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
    Remove,
}

/// Whether a name can be a trait: CamelCase, or a single capital. `ALL_CAPS` is a constant.
fn possible_trait(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
        && (name.chars().any(char::is_lowercase) || name.chars().count() == 1)
}

/// The Rust files under this file's module directory — or every Rust file when a child module
/// is placed with `#[path]`.
fn child_files(state: &RepositoryState, path: &str, anywhere: bool) -> Children {
    let normalized = path.replace('\\', "/");
    let (directory, file) = normalized
        .rsplit_once('/')
        .unwrap_or(("", normalized.as_str()));
    let base = if matches!(file, "lib.rs" | "main.rs" | "mod.rs") {
        directory.to_owned()
    } else {
        let stem = file.strip_suffix(".rs").unwrap_or(file);
        if directory.is_empty() {
            stem.to_owned()
        } else {
            format!("{directory}/{stem}")
        }
    };
    let prefix = if base.is_empty() || anywhere {
        String::new()
    } else {
        format!("{base}/")
    };
    let mut children = Children {
        files: Vec::new(),
        unreadable: false,
    };
    let candidates = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|label| {
            has_extension(label, "rs") && label.starts_with(&prefix) && *label != normalized
        })
        .collect::<Vec<_>>();
    for file in candidates {
        match crate::evidence::read_source(state.root(), &file) {
            Some(source) => children.files.push((file, source)),
            None => children.unreadable = true,
        }
    }
    children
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
                runs(&spans, &drop)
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
    use super::{masked, parse, possible_trait};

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
}
