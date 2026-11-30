//! The items of one Rust file, read with `syn` and kept as plain data.
//!
//! The braced-language extractor reads `const fn seed` as a declaration named `fn` and a `let`
//! inside a body as a sibling item, and a move that trusts it carries `use crate::a::fn;`. The
//! moved item, its siblings, the `impl` blocks of a moved type, the `mod` declarations a new file
//! needs and the `use` trees a caller wrote are all read from the real syntax tree here instead.
//! Parsing runs on a thread of its own (see [`crate::lexical::on_fresh_thread`]), so nothing
//! from `proc_macro2`'s source map outlives the call.

use syn::spanned::Spanned;

/// A written visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Vis {
    Private,
    Public,
    Crate,
    Super,
    InSelf,
    /// `pub(in path)`, segments as written.
    In(Vec<String>),
}

impl Vis {
    /// The words to write before an item or a `use` that should be exactly this visible.
    pub(super) fn prefix(&self) -> String {
        match self {
            Self::Private => String::new(),
            Self::Public => "pub ".to_owned(),
            Self::Crate => "pub(crate) ".to_owned(),
            Self::Super => "pub(super) ".to_owned(),
            Self::InSelf => "pub(self) ".to_owned(),
            Self::In(path) => format!("pub(in {}) ", path.join("::")),
        }
    }

    /// The module path (below the crate root) inside which an item declared in `module` with
    /// this visibility can be named, or `None` when a restricted path cannot be read.
    pub(super) fn scope(&self, module: &[String]) -> Option<Vec<String>> {
        match self {
            Self::Private | Self::InSelf => Some(module.to_vec()),
            Self::Public | Self::Crate => Some(Vec::new()),
            Self::Super => module.split_last().map(|(_, parent)| parent.to_vec()),
            Self::In(path) => {
                let mut scope = module.to_vec();
                for (index, segment) in path.iter().enumerate() {
                    match segment.as_str() {
                        "crate" if index == 0 => scope.clear(),
                        "self" if index == 0 => {}
                        "super" => {
                            scope.pop()?;
                        }
                        other if index > 0 => scope.push(other.to_owned()),
                        _ => return None,
                    }
                }
                Some(scope)
            }
        }
    }
}

/// The item kinds a move distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Fn,
    Struct,
    Enum,
    Union,
    Const,
    Static,
    Type,
    Trait,
    Mod,
    Use,
    Impl,
    Macro,
    Other,
}

impl Kind {
    /// Whether a declaration of this kind can be moved to another module on its own.
    pub(super) const fn movable(self) -> bool {
        matches!(
            self,
            Self::Fn
                | Self::Struct
                | Self::Enum
                | Self::Union
                | Self::Const
                | Self::Static
                | Self::Type
                | Self::Trait
        )
    }

    /// Whether `impl` blocks of a type of this kind belong with it.
    pub(super) const fn has_impls(self) -> bool {
        matches!(self, Self::Struct | Self::Enum | Self::Union)
    }
}

/// The type an `impl` block is for.
#[derive(Debug, Clone)]
pub(super) struct ImplTarget {
    /// The last segment of a plain path type, `Risk` in `impl<T> crate::a::Risk<T>`.
    pub(super) ident: Option<String>,
    /// Bytes of the self type as written.
    pub(super) span: (usize, usize),
}

/// Whether an item is compiled only under a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cfg {
    Always,
    /// `#[cfg(test)]`.
    Test,
    /// Any other `#[cfg(...)]`.
    Other,
}

/// One top-level item.
#[derive(Debug, Clone)]
pub(super) struct Item {
    pub(super) kind: Kind,
    pub(super) name: Option<String>,
    pub(super) vis: Vis,
    /// Bytes of the written visibility, when there is one.
    pub(super) vis_span: Option<(usize, usize)>,
    /// First byte, outer attributes and doc comments included.
    pub(super) start: usize,
    /// First byte after the outer attributes: the visibility, or the first keyword.
    pub(super) head: usize,
    pub(super) end: usize,
    pub(super) cfg: Cfg,
    /// A `mod` with `#[path = ...]`, whose file is not where the module tree says.
    pub(super) path_attr: bool,
    /// A `mod` with a body rather than a file.
    pub(super) inline: bool,
    pub(super) impl_target: Option<ImplTarget>,
    /// Fields (or tuple indices) and inherent methods only the declaring module can reach.
    pub(super) private_members: Vec<String>,
    /// Names an item macro invocation (`thread_local!`, `lazy_static!`) declares, which `syn`
    /// does not see as items; for a `macro_rules!` definition, the names its transcribers
    /// declare literally (`static LIMIT`, not `static $name`).
    pub(super) declares: Vec<String>,
    /// For an item macro invocation: the macro's path as written (`make_static`) and every
    /// identifier its arguments pass, any of which a `macro_rules!` transcriber may declare.
    pub(super) macro_arguments: Option<(String, Vec<String>)>,
    /// For a trait: its associated functions and constants, which a caller reaches only with
    /// the trait in scope.
    pub(super) trait_members: Vec<String>,
}

/// An item inside an inline module (`mod inner { .. }`), with the inline modules around it.
#[derive(Debug, Clone)]
pub(super) struct Nested {
    pub(super) scope: Vec<String>,
    pub(super) item: Item,
}

/// A `use` tree, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Tree {
    Path(String, Box<Tree>),
    Name(String),
    Rename(String, String),
    Glob,
    Group(Vec<Tree>),
}

impl Tree {
    /// The tree printed back on one line.
    pub(super) fn print(&self) -> String {
        match self {
            Self::Path(head, rest) => format!("{head}::{}", rest.print()),
            Self::Name(name) => name.clone(),
            Self::Rename(name, alias) => format!("{name} as {alias}"),
            Self::Glob => "*".to_owned(),
            Self::Group(items) => format!(
                "{{{}}}",
                items.iter().map(Self::print).collect::<Vec<_>>().join(", ")
            ),
        }
    }

    /// Every leaf with the path that leads to it.
    pub(super) fn leaves(&self) -> Vec<Leaf> {
        let mut found = Vec::new();
        self.collect(&mut Vec::new(), &mut found);
        found
    }

    fn collect(&self, prefix: &mut Vec<String>, found: &mut Vec<Leaf>) {
        match self {
            Self::Path(head, rest) => {
                prefix.push(head.clone());
                rest.collect(prefix, found);
                prefix.pop();
            }
            Self::Name(name) => found.push(Leaf {
                path: prefix.clone(),
                name: name.clone(),
                alias: None,
            }),
            Self::Rename(name, alias) => found.push(Leaf {
                path: prefix.clone(),
                name: name.clone(),
                alias: Some(alias.clone()),
            }),
            Self::Glob => found.push(Leaf {
                path: prefix.clone(),
                name: "*".to_owned(),
                alias: None,
            }),
            Self::Group(items) => {
                for item in items {
                    item.collect(prefix, found);
                }
            }
        }
    }

    /// The tree without the leaves `drop` selects, or `None` when nothing is left.
    pub(super) fn without(
        &self,
        prefix: &mut Vec<String>,
        drop: &dyn Fn(&Leaf) -> bool,
    ) -> Option<Self> {
        match self {
            Self::Path(head, rest) => {
                prefix.push(head.clone());
                let kept = rest.without(prefix, drop);
                prefix.pop();
                kept.map(|rest| Self::Path(head.clone(), Box::new(rest)))
            }
            Self::Group(items) => {
                let kept = items
                    .iter()
                    .filter_map(|item| item.without(prefix, drop))
                    .collect::<Vec<_>>();
                match kept.len() {
                    0 => None,
                    1 => kept.into_iter().next(),
                    _ => Some(Self::Group(kept)),
                }
            }
            leaf => {
                let found = leaf.leaves();
                let mut path = prefix.clone();
                let selected = found.first().is_some_and(|first| {
                    path.extend(first.path.iter().cloned());
                    drop(&Leaf {
                        path,
                        name: first.name.clone(),
                        alias: first.alias.clone(),
                    })
                });
                (!selected).then(|| leaf.clone())
            }
        }
    }
}

/// One imported name: `a::b::c as d` is path `[a, b]`, name `c`, alias `d`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Leaf {
    pub(super) path: Vec<String>,
    /// The last segment, `self`, or `*` for a glob.
    pub(super) name: String,
    pub(super) alias: Option<String>,
}

impl Leaf {
    /// The whole path, the leaf name included (`self` and a glob excluded).
    pub(super) fn path_with_name(&self) -> Vec<String> {
        let mut path = self.path.clone();
        if self.name != "self" && self.name != "*" {
            path.push(self.name.clone());
        }
        path
    }

    /// The name this leaf binds in scope, or `None` for a glob or `as _`.
    pub(super) fn binding(&self) -> Option<&str> {
        if self.name == "*" {
            return None;
        }
        let bound = match (&self.alias, self.name.as_str()) {
            (Some(alias), _) => alias.as_str(),
            (None, "self") => self.path.last()?.as_str(),
            (None, name) => name,
        };
        (bound != "_").then_some(bound)
    }

    /// How an answer names this leaf: the name it binds, or the path it imports for a glob or
    /// `as _` (`std::fmt::Write as _`), which bind nothing.
    pub(super) fn described(&self) -> String {
        if let Some(bound) = self.binding() {
            return bound.to_owned();
        }
        let path = self.path_with_name().join("::");
        match (self.name.as_str(), &self.alias) {
            ("*", _) => format!("{path}::*"),
            (_, Some(alias)) => format!("{path} as {alias}"),
            _ => path,
        }
    }
}

/// One `use` item, anywhere in the file's module tree outside function bodies.
#[derive(Debug, Clone)]
pub(super) struct Use {
    pub(super) start: usize,
    pub(super) end: usize,
    /// Attributes and visibility before the `use` keyword, exactly as written.
    pub(super) prefix: String,
    /// Bytes of the tree after `use` and any leading `::`.
    pub(super) tree_span: (usize, usize),
    pub(super) tree: Tree,
    /// Inline modules between the file's own module and this `use`.
    pub(super) scope: Vec<String>,
    /// The visibility written on the `use`.
    pub(super) vis: Vis,
}

/// What one file declares.
#[derive(Debug, Clone, Default)]
pub(super) struct RustFile {
    pub(super) items: Vec<Item>,
    pub(super) uses: Vec<Use>,
    /// The items of every inline module, at any depth.
    pub(super) nested: Vec<Nested>,
}

impl RustFile {
    /// Top-level `use` items.
    pub(super) fn top_uses(&self) -> impl Iterator<Item = &Use> {
        self.uses.iter().filter(|found| found.scope.is_empty())
    }

    /// The items declared directly in the inline module `scope` (the file's own items for an
    /// empty scope).
    pub(super) fn items_in<'f>(
        &'f self,
        scope: &'f [String],
    ) -> Box<dyn Iterator<Item = &'f Item> + 'f> {
        if scope.is_empty() {
            Box::new(self.items.iter())
        } else {
            Box::new(
                self.nested
                    .iter()
                    .filter(move |nested| nested.scope == scope)
                    .map(|nested| &nested.item),
            )
        }
    }

    /// Whether the inline modules `scope` exist, each declared inline inside the one before.
    pub(super) fn has_inline(&self, scope: &[String]) -> bool {
        (1..=scope.len()).all(|depth| {
            let (Some(parent), Some(name)) = (scope.get(..depth - 1), scope.get(depth - 1)) else {
                return false;
            };
            self.items_in(parent).any(|item| {
                item.kind == Kind::Mod && item.inline && item.name.as_ref() == Some(name)
            })
        })
    }
}

/// Parses `source`, or `None` when it does not parse or its byte offsets cannot be trusted.
pub(super) fn parse(source: &str) -> Option<RustFile> {
    // `syn` strips a byte-order mark and a shebang before lexing, which shifts every span.
    if source.starts_with('\u{feff}') || (source.starts_with("#!") && !source.starts_with("#![")) {
        return None;
    }
    crate::lexical::on_fresh_thread(|| {
        let file = syn::parse_file(source).ok()?;
        let mut uses = Vec::new();
        collect_uses(source, &file.items, &mut Vec::new(), &mut uses);
        let items = file
            .items
            .iter()
            .map(|item| item_of(source, item))
            .collect();
        let mut nested = Vec::new();
        collect_nested(source, &file.items, &mut Vec::new(), &mut nested);
        Some(RustFile {
            items,
            uses,
            nested,
        })
    })
    .flatten()
}

/// The items of every inline module below `items`, each with the inline modules around it.
fn collect_nested(
    source: &str,
    items: &[syn::Item],
    scope: &mut Vec<String>,
    found: &mut Vec<Nested>,
) {
    for item in items {
        if !scope.is_empty() {
            found.push(Nested {
                scope: scope.clone(),
                item: item_of(source, item),
            });
        }
        if let syn::Item::Mod(inner) = item
            && let Some((_, content)) = &inner.content
        {
            scope.push(inner.ident.to_string());
            collect_nested(source, content, scope, found);
            scope.pop();
        }
    }
}

fn range(span: proc_macro2::Span) -> (usize, usize) {
    let range = span.byte_range();
    (range.start, range.end)
}

fn vis_of(vis: &syn::Visibility) -> (Vis, Option<(usize, usize)>) {
    match vis {
        syn::Visibility::Inherited => (Vis::Private, None),
        syn::Visibility::Public(_) => (Vis::Public, Some(range(vis.span()))),
        syn::Visibility::Restricted(restricted) => {
            let segments = restricted
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>();
            let kind = if restricted.in_token.is_some() {
                Vis::In(segments)
            } else {
                match segments.first().map(String::as_str) {
                    Some("crate") => Vis::Crate,
                    Some("super") => Vis::Super,
                    Some("self") => Vis::InSelf,
                    _ => Vis::In(segments),
                }
            };
            (kind, Some(range(vis.span())))
        }
    }
}

struct Attributes {
    cfg: Cfg,
    path: bool,
}

fn attributes(source: &str, attrs: &[syn::Attribute]) -> Attributes {
    let mut found = Attributes {
        cfg: Cfg::Always,
        path: false,
    };
    for attr in attrs {
        if attr.path().is_ident("cfg") {
            let (start, end) = range(attr.span());
            let text = source
                .get(start..end)
                .unwrap_or_default()
                .split_whitespace()
                .collect::<String>();
            found.cfg = if text == "#[cfg(test)]" && found.cfg == Cfg::Always {
                Cfg::Test
            } else {
                Cfg::Other
            };
        } else if attr.path().is_ident("path") {
            found.path = true;
        }
    }
    found
}

fn fields_private(fields: &syn::Fields) -> Vec<String> {
    fields
        .iter()
        .enumerate()
        .filter(|(_, field)| matches!(field.vis, syn::Visibility::Inherited))
        .map(|(index, field)| {
            field
                .ident
                .as_ref()
                .map_or_else(|| index.to_string(), ToString::to_string)
        })
        .collect()
}

fn impl_target(block: &syn::ItemImpl) -> ImplTarget {
    let ident = match block.self_ty.as_ref() {
        syn::Type::Path(path) if path.qself.is_none() => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    };
    let span = range(block.self_ty.span());
    ImplTarget { ident, span }
}

fn private_methods(block: &syn::ItemImpl) -> Vec<String> {
    if block.trait_.is_some() {
        return Vec::new();
    }
    block
        .items
        .iter()
        .filter_map(|inner| match inner {
            syn::ImplItem::Fn(function) if matches!(function.vis, syn::Visibility::Inherited) => {
                Some(function.sig.ident.to_string())
            }
            _ => None,
        })
        .collect()
}

struct Head {
    kind: Kind,
    name: Option<String>,
    vis: (Vis, Option<(usize, usize)>),
    attrs: Vec<syn::Attribute>,
}

fn head(item: &syn::Item) -> Head {
    let named = |kind, ident: &syn::Ident, vis: &syn::Visibility, attrs: &[syn::Attribute]| Head {
        kind,
        name: Some(ident.to_string()),
        vis: vis_of(vis),
        attrs: attrs.to_vec(),
    };
    match item {
        syn::Item::Fn(inner) => named(Kind::Fn, &inner.sig.ident, &inner.vis, &inner.attrs),
        syn::Item::Struct(inner) => named(Kind::Struct, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Enum(inner) => named(Kind::Enum, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Union(inner) => named(Kind::Union, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Const(inner) => named(Kind::Const, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Static(inner) => named(Kind::Static, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Type(inner) => named(Kind::Type, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Trait(inner) => named(Kind::Trait, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::TraitAlias(inner) => named(Kind::Other, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::Mod(inner) => named(Kind::Mod, &inner.ident, &inner.vis, &inner.attrs),
        syn::Item::ExternCrate(inner) => {
            let bound = inner
                .rename
                .as_ref()
                .map_or(&inner.ident, |(_, alias)| alias);
            named(Kind::Other, bound, &inner.vis, &inner.attrs)
        }
        syn::Item::Use(inner) => Head {
            kind: Kind::Use,
            name: None,
            vis: vis_of(&inner.vis),
            attrs: inner.attrs.clone(),
        },
        syn::Item::Impl(inner) => Head {
            kind: Kind::Impl,
            name: None,
            vis: (Vis::Private, None),
            attrs: inner.attrs.clone(),
        },
        syn::Item::Macro(inner) => Head {
            kind: Kind::Macro,
            name: inner.ident.as_ref().map(ToString::to_string),
            vis: (Vis::Private, None),
            attrs: inner.attrs.clone(),
        },
        _ => Head {
            kind: Kind::Other,
            name: None,
            vis: (Vis::Private, None),
            attrs: Vec::new(),
        },
    }
}

fn item_of(source: &str, item: &syn::Item) -> Item {
    let head = head(item);
    let attrs = attributes(source, &head.attrs);
    let (start, end) = range(item.span());
    let attributes_end = head
        .attrs
        .iter()
        .map(|attr| range(attr.span()).1)
        .max()
        .unwrap_or(start);
    let mut found = Item {
        kind: head.kind,
        name: head.name,
        vis: head.vis.0,
        vis_span: head.vis.1,
        start,
        head: past_trivia(source, attributes_end).min(end),
        end,
        cfg: attrs.cfg,
        path_attr: attrs.path,
        inline: false,
        impl_target: None,
        private_members: Vec::new(),
        declares: Vec::new(),
        macro_arguments: None,
        trait_members: Vec::new(),
    };
    match item {
        syn::Item::Macro(inner) if inner.ident.is_none() => {
            found.declares = macro_declares(source.get(start..end).unwrap_or_default());
            let path = inner
                .mac
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            let (body, _) = range(inner.mac.delimiter.span().open());
            let arguments = macro_arguments(source.get(body..end).unwrap_or_default());
            found.macro_arguments = Some((path, arguments));
        }
        syn::Item::Macro(_) => {
            found.declares = macro_declares(source.get(start..end).unwrap_or_default())
                .into_iter()
                .filter(|name| !name.starts_with('$'))
                .collect();
        }
        syn::Item::Trait(inner) => {
            found.trait_members = inner
                .items
                .iter()
                .filter_map(|member| match member {
                    syn::TraitItem::Fn(function) => Some(function.sig.ident.to_string()),
                    syn::TraitItem::Const(constant) => Some(constant.ident.to_string()),
                    _ => None,
                })
                .collect();
        }
        syn::Item::Struct(inner) => found.private_members = fields_private(&inner.fields),
        syn::Item::Union(inner) => {
            found.private_members = inner
                .fields
                .named
                .iter()
                .filter(|field| matches!(field.vis, syn::Visibility::Inherited))
                .filter_map(|field| field.ident.as_ref().map(ToString::to_string))
                .collect();
        }
        syn::Item::Mod(inner) => found.inline = inner.content.is_some(),
        syn::Item::Impl(inner) => {
            found.impl_target = Some(impl_target(inner));
            found.private_members = private_methods(inner);
        }
        _ => {}
    }
    found
}

/// The names an item macro invocation declares the way `static`, `const`, `fn`, `struct`,
/// `enum`, `union`, `type`, `trait` and `mod` declare them: `COUNTER` in
/// `thread_local! { static COUNTER: Cell<u32> = .. }` or `lazy_static! { static ref X: T = .. }`.
fn macro_declares(invocation: &str) -> Vec<String> {
    let code = crate::lexical::code_only("item.rs", invocation);
    let words = super::text::words(&code);
    let mut declared = Vec::new();
    let mut expecting = false;
    let mut previous_end = 0;
    for (offset, word) in words {
        let adjacent = code
            .get(previous_end..offset)
            .is_some_and(|gap| gap.trim().is_empty());
        if expecting && adjacent {
            if matches!(word, "ref" | "mut" | "fn") {
                previous_end = offset + word.len();
                continue;
            }
            if !declared.iter().any(|name| name == word) {
                declared.push(word.to_owned());
            }
        }
        expecting = matches!(
            word,
            "static" | "const" | "fn" | "struct" | "enum" | "union" | "type" | "trait" | "mod"
        );
        previous_end = offset + word.len();
    }
    declared
}

/// The identifiers an item macro invocation passes (its body, delimiters included): every
/// word a `macro_rules!` transcriber could turn into a declaration. Paths' later segments,
/// fields, macro names, keywords, primitive types and prelude names are not.
fn macro_arguments(body: &str) -> Vec<String> {
    let code = crate::lexical::code_only("item.rs", body);
    let mut found: Vec<String> = Vec::new();
    for (offset, word) in super::text::words(&code) {
        let rest = code.get(offset + word.len()..).unwrap_or_default();
        let next = rest.trim_start();
        let call = (next.starts_with('!') && !next.starts_with("!=")) || next.starts_with("::");
        if call
            || super::text::before(&code, offset) != super::text::Before::Other
            || NOT_DECLARED.contains(&word)
            || super::rust_modules::is_keyword(word)
            || found.iter().any(|seen| seen == word)
        {
            continue;
        }
        found.push(word.to_owned());
    }
    found
}

/// Names an item macro can pass without declaring them: primitive types, prelude names and
/// the roots of paths.
const NOT_DECLARED: [&str; 31] = [
    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32",
    "f64", "bool", "char", "str", "String", "Vec", "Option", "Some", "None", "Result", "Ok", "Err",
    "Box", "std", "core", "alloc", "ident", "expr",
];

/// The first byte at or after `offset` that is not whitespace or a comment.
fn past_trivia(source: &str, mut offset: usize) -> usize {
    loop {
        let rest = source.get(offset..).unwrap_or_default();
        let trimmed = rest.trim_start();
        offset += rest.len() - trimmed.len();
        if trimmed.starts_with("//") {
            offset += trimmed.find('\n').map_or(trimmed.len(), |index| index + 1);
        } else if trimmed.starts_with("/*") {
            offset += trimmed.find("*/").map_or(trimmed.len(), |index| index + 2);
        } else {
            return offset;
        }
    }
}

fn tree_of(tree: &syn::UseTree) -> Tree {
    match tree {
        syn::UseTree::Path(path) => {
            Tree::Path(path.ident.to_string(), Box::new(tree_of(&path.tree)))
        }
        syn::UseTree::Name(name) => Tree::Name(name.ident.to_string()),
        syn::UseTree::Rename(rename) => {
            Tree::Rename(rename.ident.to_string(), rename.rename.to_string())
        }
        syn::UseTree::Glob(_) => Tree::Glob,
        syn::UseTree::Group(group) => Tree::Group(group.items.iter().map(tree_of).collect()),
    }
}

fn collect_uses(source: &str, items: &[syn::Item], scope: &mut Vec<String>, found: &mut Vec<Use>) {
    for item in items {
        match item {
            syn::Item::Use(inner) => {
                let (start, end) = range(item.span());
                let keyword = inner.use_token.span.byte_range().start;
                found.push(Use {
                    start,
                    end,
                    prefix: source.get(start..keyword).unwrap_or_default().to_owned(),
                    tree_span: range(inner.tree.span()),
                    tree: tree_of(&inner.tree),
                    scope: scope.clone(),
                    vis: vis_of(&inner.vis).0,
                });
            }
            syn::Item::Mod(inner) => {
                if let Some((_, content)) = &inner.content {
                    scope.push(inner.ident.to_string());
                    collect_uses(source, content, scope, found);
                    scope.pop();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, Tree, Vis, macro_declares, parse};

    #[test]
    fn an_item_macro_declares_its_statics() {
        let file = parse(
            "thread_local! {\n    static COUNTER: Cell<u32> = const { Cell::new(0) };\n    pub static ref_NAME: u8 = 1;\n}\nlazy_static! { static ref TABLE: Vec<u8> = vec![]; }\n",
        )
        .expect("parses");
        let declared = file
            .items
            .iter()
            .flat_map(|item| item.declares.clone())
            .collect::<Vec<_>>();
        assert_eq!(declared, ["COUNTER", "ref_NAME", "TABLE"]);
        assert!(file.items.iter().all(|item| item.kind == Kind::Macro));
        assert_eq!(macro_declares("my_macro!(Foo, Bar);"), Vec::<String>::new());
    }

    #[test]
    fn a_const_fn_is_named_by_its_identifier() {
        let file = parse("const fn seed() -> u32 { 1 }\npub fn moved() {}\n").expect("parses");
        let names = file
            .items
            .iter()
            .map(|item| item.name.clone().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(names, ["seed", "moved"]);
        assert_eq!(file.items[0].kind, Kind::Fn);
        assert_eq!(file.items[0].vis, Vis::Private);
        assert_eq!(file.items[1].vis, Vis::Public);
    }

    #[test]
    fn an_item_span_starts_at_its_doc_comment() {
        let source = "use x::y;\n\n/// Doc.\n#[must_use]\npub fn one() {}\n";
        let file = parse(source).expect("parses");
        let one = file
            .items
            .iter()
            .find(|item| item.kind == Kind::Fn)
            .expect("fn");
        assert_eq!(
            &source[one.start..one.end],
            "/// Doc.\n#[must_use]\npub fn one() {}"
        );
    }

    #[test]
    fn a_group_without_one_leaf_prints_without_artifacts() {
        let file = parse("use crate::core::{helper, other};\n").expect("parses");
        let tree = &file.uses[0].tree;
        let kept = tree
            .without(&mut Vec::new(), &|leaf| leaf.name == "helper")
            .expect("one left");
        assert_eq!(kept.print(), "crate::core::other");
        assert_eq!(tree.without(&mut Vec::new(), &|_| true), None);
        assert_eq!(
            Tree::Group(vec![Tree::Name("a".into()), Tree::Glob]).print(),
            "{a, *}"
        );
    }

    #[test]
    fn restricted_visibility_scopes_resolve_against_the_module() {
        let module = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(Vis::Super.scope(&module), Some(vec!["a".to_owned()]));
        assert_eq!(Vis::Private.scope(&module), Some(module.clone()));
        assert_eq!(
            Vis::In(vec!["crate".into(), "a".into()]).scope(&module),
            Some(vec!["a".to_owned()])
        );
        assert_eq!(Vis::Crate.scope(&module), Some(Vec::new()));
    }
}
