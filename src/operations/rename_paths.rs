//! Rust paths and scopes that name a renamed item: `use` trees, `a::b::name` expressions, and
//! bare names resolved through the scopes around them.
//!
//! The graph edges a call it resolved. It does not edge `crate::a::helper()` written in full, a
//! leaf inside a grouped `use super::{other, helper}`, or a `use` in a child module — and an
//! import line chosen because it merely *contains* the name is how a different module's
//! same-named import got rewritten. Every one of those names its item by a path, and a Rust path
//! resolves without the graph: from the file's place in its crate, the inline `mod` blocks around
//! the site, and `crate` / `self` / `super` / the library's own name. A path that resolves to the
//! module declaring the item — or to a module re-exporting it by `use` or a glob — proves the
//! site. A path that does not resolve is left to the repository net, never guessed.
//!
//! A bare name resolves through its scopes: a `let`, parameter or pattern of the same function,
//! an item or `use` of an enclosing block, then the module's items, `use` leaves and globs. A bare
//! occurrence the scopes send to the item is a site; one they send anywhere else is *foreign* —
//! a graph edge that lands on it is not believed. The same resolution, run for the new name,
//! finds what a rename would capture or shadow.

use super::rename_locals::{Binder, BinderKind, Locals};
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use weavatrix_rust::{NodeKind, RepositoryState};

mod methods;

pub(super) use methods::{MethodWanted, Shape, method_sites, owner_of_method};

/// A Rust crate, named by its root (`<prefix>src/`, or a single-file target), and a module in it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModulePath {
    krate: String,
    segments: Vec<String>,
}

/// How a Rust site was proven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Proof {
    /// A `use` leaf whose path resolves to the declaring module; `binds` without `as`.
    Use { binds: bool },
    /// A qualified path expression that resolves to the declaring module.
    Path,
    /// A bare name the scopes around it resolve to the item.
    Scope,
}

/// One proven site: the file, the name's byte offset, and how it was proven.
pub(super) type PathSite = (String, usize, Proof);

/// A module, as a file and the inline `mod` path inside it.
pub(super) type ModuleKey = (String, Vec<String>);

/// Which namespaces a name lives in: a function or constant is a value, a struct both, an enum,
/// trait or module a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Namespaces {
    pub values: bool,
    pub types: bool,
}

impl Namespaces {
    /// The namespaces a symbol of `kind` fills.
    pub fn of(kind: &NodeKind) -> Self {
        match kind {
            NodeKind::Function | NodeKind::Method | NodeKind::Constant | NodeKind::Static => Self {
                values: true,
                types: false,
            },
            NodeKind::Enum | NodeKind::Trait | NodeKind::TypeAlias | NodeKind::Module => Self {
                values: false,
                types: true,
            },
            _ => Self {
                values: true,
                types: true,
            },
        }
    }

    /// Whether a binding filling `values` / `types` (`None`: unknown) can clash with these.
    fn meets(self, values: Option<bool>, types: Option<bool>) -> bool {
        (self.values && values != Some(false)) || (self.types && types != Some(false))
    }
}

/// What one parsed file says about modules, imports, items and function scopes.
#[derive(Default)]
struct Parsed {
    /// Inline `mod name { ... }` blocks: byte range and the module path below the file's own.
    modules: Vec<(usize, usize, Vec<String>)>,
    leaves: Vec<Leaf>,
    /// Module-level `use path::*`: the inline module it sits in and the path before the `*`.
    globs: Vec<(Vec<String>, Vec<String>)>,
    /// Items declared directly in a module.
    items: Vec<Declared>,
    /// Offsets of enum variant names, which live in their enum, not in any scope.
    variants: BTreeSet<usize>,
    /// What function bodies bind.
    locals: Locals,
    /// Module-level `impl` blocks, which hold associated functions and methods.
    impls: Vec<methods::ImplBlock>,
    /// Module-level `trait` blocks, by byte range.
    traits: Vec<(usize, usize)>,
    /// Module-level `type X = ...;` items: the alias's offset and name, and every identifier its
    /// target names.
    aliases: Vec<(usize, String, Vec<String>)>,
}

/// One module-level item.
struct Declared {
    /// The name's byte offset.
    offset: usize,
    ident: String,
    /// The inline module path it sits in.
    inside: Vec<String>,
    values: bool,
    types: bool,
    /// A `mod`, inline or not.
    module: bool,
}

/// One leaf of a module-level `use` tree.
struct Leaf {
    offset: usize,
    ident: String,
    /// The path segments written before the leaf (`crate`, `a`, ...).
    prefix: Vec<String>,
    /// The inline module path the `use` sits in, below the file's own module.
    inside: Vec<String>,
    /// `true` for `name`, `false` for `name as other`.
    binds: bool,
    /// The name the leaf brings into scope: `other` for `name as other`, else `name`.
    local: String,
    /// The alias's byte offset, for `name as other`.
    alias: Option<usize>,
}

/// What a bare name at one offset resolves to, from the bindings its file shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resolved {
    /// A `let`, parameter or pattern binding: the index of its binder.
    Local(usize),
    /// An item or `use` of an enclosing block: the index of its binder.
    Block(usize),
    /// A module-level item, by the name's offset.
    Item(usize),
    /// A module-level `use` leaf, by the leaf's offset.
    Leaf(usize),
    /// Nothing explicit; the module has glob imports the name may come through.
    Glob,
    /// Nothing in this file binds it: the prelude, another crate, a macro.
    Outside,
}

impl Parsed {
    /// Resolves the bare `name` written at `at`, ignoring bindings at the `ignored` offsets
    /// (ones a batch renames away) and bindings in namespaces `wanted` does not include.
    fn resolve(
        &self,
        name: &str,
        at: usize,
        wanted: Namespaces,
        ignored: &BTreeSet<usize>,
    ) -> Resolved {
        let body = self.locals.body_at(at);
        let mut best: Option<(usize, usize)> = None;
        for (index, binder) in self.locals.binders.iter().enumerate() {
            if binder.ident != name
                || ignored.contains(&binder.offset)
                || binder.scope.0 > at
                || at >= binder.scope.1
                || (binder.body.is_some() && binder.body != body)
                || !wanted.meets(binder.values(), binder.types())
            {
                continue;
            }
            if best.is_none_or(|(_, start)| binder.scope.0 >= start) {
                best = Some((index, binder.scope.0));
            }
        }
        if let Some((index, _)) = best {
            let local = self
                .locals
                .binders
                .get(index)
                .is_some_and(|binder| binder.kind == BinderKind::Local);
            return if local {
                Resolved::Local(index)
            } else {
                Resolved::Block(index)
            };
        }
        let module = module_at(self, at);
        if let Some(item) = self.items.iter().find(|item| {
            item.ident == name
                && item.inside == module
                && !ignored.contains(&item.offset)
                && wanted.meets(Some(item.values), Some(item.types))
        }) {
            return Resolved::Item(item.offset);
        }
        if let Some(leaf) = self.leaves.iter().find(|leaf| {
            leaf.local == name
                && leaf.inside == module
                && !ignored.contains(&leaf.offset)
                && (leaf.ident != "self" || wanted.types)
        }) {
            return Resolved::Leaf(leaf.offset);
        }
        if self.globs.iter().any(|(inside, _)| inside == module) {
            Resolved::Glob
        } else {
            Resolved::Outside
        }
    }

    /// Offsets where `name` is declared or bound rather than used: items, `use` leaves and their
    /// aliases, and every binder of a function body.
    fn binding_offsets(&self, name: &str) -> BTreeSet<usize> {
        let items = self
            .items
            .iter()
            .filter(|item| item.ident == name)
            .map(|item| item.offset);
        let leaves = self.leaves.iter().flat_map(|leaf| {
            [
                (leaf.ident == name).then_some(leaf.offset),
                leaf.alias.filter(|_| leaf.local == name),
            ]
            .into_iter()
            .flatten()
        });
        let binders = self
            .locals
            .binders
            .iter()
            .filter(|binder| binder.ident == name)
            .map(|binder| binder.offset);
        items
            .chain(leaves)
            .chain(binders)
            .chain(self.variants.iter().copied())
            .collect()
    }

    fn binder(&self, index: usize) -> Option<&Binder> {
        self.locals.binders.get(index)
    }
}

/// `prefix` with its first segment replaced by the path of the `use` that brought it into scope
/// in module `inside` — `contract::f` after `use crate::contract;` is `crate::contract::f`.
fn expand(parsed: &Parsed, inside: &[String], prefix: &[String]) -> Vec<String> {
    let Some(first) = prefix.first() else {
        return Vec::new();
    };
    if matches!(first.as_str(), "crate" | "self" | "super") {
        return prefix.to_vec();
    }
    let mut imported = parsed
        .leaves
        .iter()
        .filter(|leaf| leaf.local == *first && leaf.inside == inside);
    match (imported.next(), imported.next()) {
        (Some(leaf), None) => leaf
            .prefix
            .iter()
            .cloned()
            .chain((leaf.ident != "self").then(|| leaf.ident.clone()))
            .chain(prefix.iter().skip(1).cloned())
            .collect(),
        _ => prefix.to_vec(),
    }
}

/// One Rust file read for a rename: its place in its crate, its parse, and its code text.
struct RustFile<'a> {
    path: &'a str,
    source: &'a str,
    module: ModulePath,
    parsed: Parsed,
    code: String,
}

impl RustFile<'_> {
    /// The module the inline path `inside` names in this file.
    fn module(&self, inside: &[String]) -> ModulePath {
        let mut module = self.module.clone();
        module.segments.extend(inside.iter().cloned());
        module
    }
}

/// What the Rust half of a rename proved.
#[derive(Default)]
pub(super) struct RustSites {
    pub sites: Vec<PathSite>,
    /// Occurrences of the name no graph edge may claim: bare names the scopes around them send
    /// somewhere other than the item (a `let`, a parameter, a block-level `use` or item, another
    /// module's import) or cannot resolve, and everything in `other`.
    pub foreign: BTreeSet<(String, usize)>,
    /// Occurrences that provably name something else: a local binding and its uses, another
    /// item, a field, a member, a macro, a path into another crate or type.
    pub other: BTreeSet<(String, usize)>,
    /// Modules where the rename binds the new name by an item or an unaliased `use`.
    pub explicit: BTreeSet<ModuleKey>,
    /// Modules that reach the item through a glob import.
    pub globbed: BTreeSet<ModuleKey>,
}

/// What a rename of a Rust item is looking for.
pub(super) struct Wanted<'a> {
    /// The file declaring the item, and the byte offset of its name there.
    pub declaring: &'a str,
    pub declared: usize,
    pub name: &'a str,
    pub namespaces: Namespaces,
    /// A function, which no pattern can name.
    pub function: bool,
}

/// Proven Rust sites of the item named in `wanted`, in the `sources` given (path to text).
///
/// Empty when the declaring file has no known place in a crate or the declaration is neither a
/// module-level item nor an item of a function body (a method, an associated item).
pub(super) fn path_sites(
    state: &RepositoryState,
    wanted: &Wanted<'_>,
    sources: &BTreeMap<String, String>,
) -> RustSites {
    let files = file_labels(state);
    let Some(base) = file_module(wanted.declaring, &files) else {
        return RustSites::default();
    };
    let library = library_name(state, &base.krate);
    crate::lexical::on_fresh_thread(|| {
        let parsed = parse_all(sources, &files);
        let library = library.as_deref().map(|name| (name, base.krate.as_str()));
        prove(&parsed, wanted, library)
    })
    .unwrap_or_default()
}

fn file_labels(state: &RepositoryState) -> BTreeSet<String> {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .collect()
}

fn is_rust(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
}

/// Parses every Rust file of `sources` that has a known place in a crate.
fn parse_all<'a>(
    sources: &'a BTreeMap<String, String>,
    files: &BTreeSet<String>,
) -> Vec<RustFile<'a>> {
    parse_with(sources, files, &BTreeMap::new())
}

/// [`parse_all`], reusing the code-only texts in `codes` rather than blanking those files again.
fn parse_with<'a>(
    sources: &'a BTreeMap<String, String>,
    files: &BTreeSet<String>,
    codes: &BTreeMap<String, String>,
) -> Vec<RustFile<'a>> {
    let mut parsed = Vec::new();
    for (path, source) in sources {
        if !is_rust(path) {
            continue;
        }
        let Some(module) = file_module(path, files) else {
            continue;
        };
        let file = parse(source);
        proc_macro2::extra::invalidate_current_thread_spans();
        let Some(file) = file else {
            continue;
        };
        parsed.push(RustFile {
            path,
            source,
            module,
            parsed: file,
            code: codes
                .get(path)
                .cloned()
                .unwrap_or_else(|| crate::lexical::code_only(path, source)),
        });
    }
    parsed
}

/// The modules the item can be named through, and how each `use` leaf and glob resolved.
#[derive(Default)]
struct Reach {
    targets: Vec<ModulePath>,
    /// Leaves resolved to a target: (file, leaf offset).
    leaves: BTreeSet<(String, usize)>,
    explicit: BTreeSet<ModuleKey>,
    globbed: BTreeSet<ModuleKey>,
}

impl Reach {
    fn contains(&self, module: Option<&ModulePath>) -> bool {
        module.is_some_and(|module| self.targets.contains(module))
    }
}

/// Starts from the declaring module and follows every `use` and glob that re-exports the item
/// until nothing new resolves: `pub use crate::a::alpha;` in `lib.rs` makes `crate::alpha` the
/// item too, and `use super::*` in a child module brings it into that module.
fn reach(
    parsed: &[RustFile<'_>],
    wanted: &Wanted<'_>,
    library: Option<(&str, &str)>,
) -> Option<Reach> {
    let declaring = parsed.iter().find(|file| file.path == wanted.declaring)?;
    let mut reach = Reach::default();
    if let Some(item) = declaring
        .parsed
        .items
        .iter()
        .find(|item| item.offset == wanted.declared && item.ident == wanted.name)
    {
        reach.targets.push(declaring.module(&item.inside));
        reach
            .explicit
            .insert((wanted.declaring.to_owned(), item.inside.clone()));
    } else if !declaring
        .parsed
        .locals
        .binders
        .iter()
        .any(|binder| binder.offset == wanted.declared && binder.ident == wanted.name)
    {
        return None;
    }
    loop {
        let mut grew = false;
        for file in parsed {
            for leaf in file
                .parsed
                .leaves
                .iter()
                .filter(|leaf| leaf.ident == wanted.name)
            {
                let key = (file.path.to_owned(), leaf.offset);
                if reach.leaves.contains(&key) {
                    continue;
                }
                let from = file.module(&leaf.inside);
                let prefix = expand(&file.parsed, &leaf.inside, &leaf.prefix);
                if !reach.contains(resolve(&from, &prefix, library).as_ref()) {
                    continue;
                }
                reach.leaves.insert(key);
                grew = true;
                if leaf.binds {
                    reach
                        .explicit
                        .insert((file.path.to_owned(), leaf.inside.clone()));
                    if !reach.targets.contains(&from) {
                        reach.targets.push(from);
                    }
                }
            }
            for (inside, prefix) in &file.parsed.globs {
                let key = (file.path.to_owned(), inside.clone());
                if reach.globbed.contains(&key) {
                    continue;
                }
                let from = file.module(inside);
                let prefix = expand(&file.parsed, inside, prefix);
                if reach.contains(resolve(&from, &prefix, library).as_ref()) {
                    reach.globbed.insert(key);
                    grew = true;
                    if !reach.targets.contains(&from) {
                        reach.targets.push(from);
                    }
                }
            }
        }
        if !grew {
            return Some(reach);
        }
    }
}

fn prove(parsed: &[RustFile<'_>], wanted: &Wanted<'_>, library: Option<(&str, &str)>) -> RustSites {
    let Some(reach) = reach(parsed, wanted, library) else {
        return RustSites::default();
    };
    let mut declaring_modules = Vec::new();
    for file in parsed {
        for item in file
            .parsed
            .items
            .iter()
            .filter(|item| item.ident == wanted.name)
        {
            declaring_modules.push(file.module(&item.inside));
        }
    }
    let other_leaves = other_leaves(parsed, wanted, &reach, &declaring_modules, library);
    let context = Proving {
        wanted,
        reach: &reach,
        library,
        declaring_modules: &declaring_modules,
        other_leaves: &other_leaves,
    };
    let mut found = RustSites::default();
    found.foreign.extend(other_leaves.iter().cloned());
    found.other.extend(other_leaves.iter().cloned());
    for file in parsed {
        for leaf in &file.parsed.leaves {
            if leaf.ident == wanted.name
                && reach.leaves.contains(&(file.path.to_owned(), leaf.offset))
            {
                found.sites.push((
                    file.path.to_owned(),
                    leaf.offset,
                    Proof::Use { binds: leaf.binds },
                ));
            }
        }
        for (binder, prefix, at) in file.parsed.locals.uses_of(wanted.name) {
            if context.through_use(file, binder.offset, prefix) {
                found
                    .sites
                    .push((file.path.to_owned(), at, Proof::Use { binds: true }));
            }
        }
        file_sites(file, &context, &mut found);
    }
    found.explicit = reach.explicit;
    found.globbed = reach.globbed;
    found
}

/// `use` leaves of the name that import *another* module's item of that name — `use
/// crate::seed_b::helper;` beside a rename of `seed_a::helper` — as (file, leaf offset).
///
/// The leaf's path resolves to a module that declares its own item of the name and does not
/// reach the renamed one, so the leaf, and every bare use it binds, provably names something
/// else.
fn other_leaves(
    parsed: &[RustFile<'_>],
    wanted: &Wanted<'_>,
    reach: &Reach,
    declaring_modules: &[ModulePath],
    library: Option<(&str, &str)>,
) -> BTreeSet<(String, usize)> {
    let mut found = BTreeSet::new();
    for file in parsed {
        for leaf in &file.parsed.leaves {
            let key = (file.path.to_owned(), leaf.offset);
            if leaf.ident != wanted.name || reach.leaves.contains(&key) {
                continue;
            }
            let from = file.module(&leaf.inside);
            let prefix = expand(&file.parsed, &leaf.inside, &leaf.prefix);
            let module = resolve(&from, &prefix, library);
            if module.as_ref().is_some_and(|module| {
                declaring_modules.contains(module) && !reach.contains(Some(module))
            }) {
                found.insert(key);
            }
        }
    }
    found
}

/// Everything a file's occurrences are judged against.
struct Proving<'a> {
    wanted: &'a Wanted<'a>,
    reach: &'a Reach,
    library: Option<(&'a str, &'a str)>,
    /// Modules that declare an item of the same name.
    declaring_modules: &'a [ModulePath],
    /// `use` leaves that import another module's item of the name (see [`other_leaves`]).
    other_leaves: &'a BTreeSet<(String, usize)>,
}

/// What one occurrence of the name is.
enum Verdict {
    /// The item: a site.
    Site(Proof),
    /// Provably something else.
    Other,
    /// Unresolved: neither renamed nor explained.
    Unknown,
}

impl Proving<'_> {
    /// Whether a `use` written at `offset` with path `prefix` imports the item.
    fn through_use(&self, file: &RustFile<'_>, offset: usize, prefix: &[String]) -> bool {
        let inside = module_at(&file.parsed, offset);
        let prefix = expand(&file.parsed, inside, prefix);
        self.reach
            .contains(resolve(&file.module(inside), &prefix, self.library).as_ref())
    }

    /// A value-only item (a function, constant or static) can never be a type, a field or a
    /// member.
    fn value_only(&self) -> bool {
        !self.wanted.namespaces.types
    }

    /// A function can never be a pattern either; a constant or a unit struct can
    /// (`match x { LIMIT => .. }` reads `LIMIT`, it does not bind it), so for those a pattern
    /// binding of the name is never taken as proof of something else.
    fn not_a_pattern(&self) -> bool {
        self.wanted.function
    }

    /// A qualified `a::b::name`: the item when the path resolves to a module reaching it;
    /// something else when it resolves to a module declaring its own item of the name, or into
    /// another crate or a type (`SystemTime::now`, `Self::new`); unknown otherwise.
    fn qualified(&self, file: &RustFile<'_>, at: usize, prefix: &[String]) -> Verdict {
        let inside = module_at(&file.parsed, at);
        let prefix = expand(&file.parsed, inside, prefix);
        let module = resolve(&file.module(inside), &prefix, self.library);
        if self.reach.contains(module.as_ref()) {
            return Verdict::Site(Proof::Path);
        }
        if module
            .as_ref()
            .is_some_and(|module| self.declaring_modules.contains(module))
        {
            return Verdict::Other;
        }
        // A path into this crate may still reach the item through a re-export nobody here
        // names; one into another crate, or through a type or an enum, cannot.
        let local = prefix.first().is_some_and(|first| {
            matches!(first.as_str(), "crate" | "self" | "super")
                || self.library.is_some_and(|(library, _)| library == first)
                || file
                    .parsed
                    .items
                    .iter()
                    .any(|item| item.module && item.ident == *first)
        });
        if local {
            Verdict::Unknown
        } else {
            Verdict::Other
        }
    }

    /// A bare name: whatever the scopes around it resolve it to.
    fn bare(&self, file: &RustFile<'_>, at: usize) -> Verdict {
        let wanted = self.wanted;
        let own = file.path == wanted.declaring;
        let resolved = file
            .parsed
            .resolve(wanted.name, at, wanted.namespaces, &BTreeSet::new());
        let site = match resolved {
            Resolved::Item(offset) => own && offset == wanted.declared,
            Resolved::Leaf(offset) => self.reach.leaves.contains(&(file.path.to_owned(), offset)),
            Resolved::Block(index) => file.parsed.binder(index).is_some_and(|binder| match &binder
                .kind
            {
                BinderKind::Use { prefix, ident, .. } if ident == wanted.name => {
                    self.through_use(file, binder.offset, prefix)
                }
                _ => own && binder.offset == wanted.declared,
            }),
            Resolved::Glob => self
                .reach
                .globbed
                .contains(&(file.path.to_owned(), module_at(&file.parsed, at).to_vec())),
            Resolved::Local(_) | Resolved::Outside => false,
        };
        if site {
            return Verdict::Site(Proof::Scope);
        }
        match resolved {
            Resolved::Local(_) if !self.not_a_pattern() => Verdict::Unknown,
            Resolved::Local(_) | Resolved::Item(_) => Verdict::Other,
            Resolved::Leaf(offset)
                if self.other_leaves.contains(&(file.path.to_owned(), offset)) =>
            {
                Verdict::Other
            }
            Resolved::Block(index) => {
                let item = file
                    .parsed
                    .binder(index)
                    .is_some_and(|binder| !matches!(binder.kind, BinderKind::Use { .. }));
                if item {
                    Verdict::Other
                } else {
                    Verdict::Unknown
                }
            }
            Resolved::Leaf(_) | Resolved::Glob | Resolved::Outside => Verdict::Unknown,
        }
    }

    /// Judges one code occurrence that is not a module-level `use` leaf of the name.
    fn judge(&self, file: &RustFile<'_>, at: usize, end: usize, binding: bool) -> Verdict {
        let wanted = self.wanted;
        if file.parsed.variants.contains(&at) {
            return Verdict::Other;
        }
        if binding {
            // Another item, a local binding, or a `use` leaf the leaf pass already judged.
            let own = file.path == wanted.declaring && at == wanted.declared;
            let local = file
                .parsed
                .locals
                .binders
                .iter()
                .any(|binder| binder.offset == at && binder.kind == BinderKind::Local);
            let item = file.parsed.items.iter().any(|item| item.offset == at)
                || file.parsed.locals.binders.iter().any(|binder| {
                    binder.offset == at && matches!(binder.kind, BinderKind::Item { .. })
                });
            return if !own && (item || (local && self.not_a_pattern())) {
                Verdict::Other
            } else {
                Verdict::Unknown
            };
        }
        if file.parsed.locals.opaque(at) {
            return Verdict::Unknown;
        }
        let Some(prefix) = path_before(&file.code, at) else {
            return if self.value_only() {
                Verdict::Other
            } else {
                Verdict::Unknown
            };
        };
        if !prefix.is_empty() {
            return self.qualified(file, at, &prefix);
        }
        if !bare_use(&file.code, at, end, wanted.namespaces) {
            // A member, a field label, a macro, a lifetime, a declaration of something else, or
            // a module path. `r#name` is the name itself, written raw, and for a type `Name:` may
            // be a bound in a `where` clause rather than a field.
            let tail = file.code[end..].trim_start();
            let label = tail.starts_with(':') && !tail.starts_with("::");
            return if file.code[..at].ends_with('#') || (label && !self.value_only()) {
                Verdict::Unknown
            } else {
                Verdict::Other
            };
        }
        if shorthand(&file.code, at, end) {
            return match file
                .parsed
                .resolve(wanted.name, at, wanted.namespaces, &BTreeSet::new())
            {
                Resolved::Local(_) if self.not_a_pattern() => Verdict::Other,
                _ => Verdict::Unknown,
            };
        }
        self.bare(file, at)
    }
}

/// The path expressions and bare names in one file that name the item, the ones that provably
/// name something else, and the bare names no edge may claim.
fn file_sites(file: &RustFile<'_>, context: &Proving<'_>, found: &mut RustSites) {
    let name = context.wanted.name;
    let bindings = file.parsed.binding_offsets(name);
    let leaves = file
        .parsed
        .leaves
        .iter()
        .filter(|leaf| leaf.ident == name)
        .map(|leaf| leaf.offset)
        .collect::<BTreeSet<_>>();
    let block_uses = file
        .parsed
        .locals
        .uses_of(name)
        .map(|(_, _, at)| at)
        .collect::<BTreeSet<_>>();
    for occurrence in crate::lexical::occurrences(file.path, file.source, name) {
        let at = occurrence.start;
        if !occurrence.context.is_code() || leaves.contains(&at) || block_uses.contains(&at) {
            continue;
        }
        let key = (file.path.to_owned(), at);
        let bare = path_before(&file.code, at).is_some_and(|path| path.is_empty());
        match context.judge(file, at, occurrence.end, bindings.contains(&at)) {
            Verdict::Site(proof) => found.sites.push((file.path.to_owned(), at, proof)),
            Verdict::Other => {
                found.foreign.insert(key.clone());
                found.other.insert(key);
            }
            Verdict::Unknown if bare && !bindings.contains(&at) => {
                found.foreign.insert(key);
            }
            Verdict::Unknown => {}
        }
    }
}

/// Keywords after which a name is being declared or bound, never used.
const DECLARING: [&str; 15] = [
    "fn",
    "struct",
    "enum",
    "trait",
    "type",
    "const",
    "static",
    "mod",
    "let",
    "union",
    "macro_rules",
    "use",
    "as",
    "mut",
    "ref",
];

/// Whether the unqualified occurrence at `start..end` of blanked-code text is a use of a name:
/// not a member (`x.name`), a lifetime or a macro variable, a macro call (`name!`), a field label
/// (`name:` in a struct literal, pattern or definition), or a name being declared. For a symbol
/// that is only a value, `name::x` is a module or type path and not a use either; for a type,
/// `x as Name` is a cast to it, which is.
fn bare_use(code: &str, start: usize, end: usize, namespaces: Namespaces) -> bool {
    let head = code[..start].trim_end();
    if (head.ends_with('.') && !head.ends_with("..")) || code[..start].ends_with(['\'', '$', '#']) {
        return false;
    }
    let word_start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    let word = &head[word_start..];
    if DECLARING.contains(&word) && !(namespaces.types && word == "as") {
        return false;
    }
    let tail = code[end..].trim_start();
    if (tail.starts_with('!') && !tail.starts_with("!="))
        || (tail.starts_with(':') && !tail.starts_with("::"))
    {
        return false;
    }
    namespaces.types || !tail.starts_with("::") || tail.starts_with("::<")
}

/// `Point { name }` or `Point { x, name, .. }`: a field written by its value's name, which a
/// rename cannot rewrite without spelling the field out. A block whose tail is the bare name
/// reads the same and is treated the same — unproven, never guessed.
fn shorthand(code: &str, start: usize, end: usize) -> bool {
    let before = code[..start].trim_end();
    let after = code[end..].trim_start();
    if !(before.ends_with(['{', ',']) && after.starts_with(['}', ','])) {
        return false;
    }
    let mut depth = 0_i32;
    for (index, byte) in before.bytes().enumerate().rev().take(4096) {
        match byte {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' if depth == 0 => return false,
            b'{' if depth == 0 => {
                let head = before[..index].trim_end();
                return head.ends_with(|character: char| {
                    character.is_alphanumeric() || character == '_' || character == '>'
                });
            }
            b'(' | b'[' | b'{' => depth -= 1,
            _ => {}
        }
    }
    false
}

/// The inline module path around `offset`, innermost wins.
fn module_at(parsed: &Parsed, offset: usize) -> &[String] {
    parsed
        .modules
        .iter()
        .filter(|(start, end, _)| *start <= offset && offset < *end)
        .max_by_key(|(_, _, path)| path.len())
        .map_or(&[], |(_, _, path)| path.as_slice())
}

// ---------------------------------------------------------------------------------------------
// The new name
// ---------------------------------------------------------------------------------------------

/// What a rename of a Rust item has to keep free.
pub(super) struct NewName<'a> {
    pub old: &'a str,
    pub new: &'a str,
    pub namespaces: Namespaces,
    /// Planned unqualified references, by file.
    pub references: &'a BTreeMap<String, Vec<usize>>,
    pub explicit: &'a BTreeSet<ModuleKey>,
    pub globbed: &'a BTreeSet<ModuleKey>,
    /// Occurrences a batch renames away from the new name: they will not be in the way.
    pub away: &'a BTreeSet<(String, usize)>,
}

/// One place the new name is already taken.
pub(super) struct Clash {
    /// `CAPTURE`, `NAME_TAKEN` or `SHADOWS`.
    pub kind: &'static str,
    pub file: String,
    pub offset: usize,
    pub reason: String,
}

/// Every place where giving the item the new name would bind it twice, capture a renamed
/// reference, or rebind an existing use of the new name — in the files `sources` holds.
///
/// * A renamed reference whose scopes already bind the new name (a `let`, a parameter, a block
///   item or `use`, an item of the module) would resolve to that binding: `CAPTURE`, or
///   `NAME_TAKEN` when the item sits beside the renamed import or declaration.
/// * A module where the rename binds the new name — by the item, an unaliased `use`, or a glob
///   that reaches it — must not already declare or import it (`NAME_TAKEN`), and must not use it
///   unqualified where it now resolves to the prelude, another crate or another glob
///   (`SHADOWS`): after the rename that use would silently call the renamed item.
pub(super) fn clashes(
    state: &RepositoryState,
    request: &NewName<'_>,
    sources: &BTreeMap<String, String>,
) -> Vec<Clash> {
    let files = file_labels(state);
    crate::lexical::on_fresh_thread(|| {
        let mut found = Vec::new();
        for file in parse_all(sources, &files) {
            let ignored = request
                .away
                .iter()
                .filter(|(path, _)| path == file.path)
                .map(|(_, offset)| *offset)
                .collect::<BTreeSet<_>>();
            captured(&file, request, &ignored, &mut found);
            taken(&file, request, &ignored, &mut found);
            shadowed(&file, request, &ignored, &mut found);
        }
        found
    })
    .unwrap_or_default()
}

/// Whether the new name's binding at `offset` is a module imported by `use`, used only as a
/// path (`width::base()`), which a value of the same name does not clash with.
fn module_import(file: &RustFile<'_>, request: &NewName<'_>, offset: usize) -> bool {
    if request.namespaces.types {
        return false;
    }
    let Some(leaf) = file.parsed.leaves.iter().find(|leaf| leaf.offset == offset) else {
        return false;
    };
    if leaf.ident == "self" {
        return true;
    }
    let bindings = file.parsed.binding_offsets(request.new);
    crate::lexical::occurrences(file.path, file.source, request.new)
        .iter()
        .filter(|occurrence| {
            occurrence.context.is_code()
                && !bindings.contains(&occurrence.start)
                && module_at(&file.parsed, occurrence.start) == leaf.inside.as_slice()
                && path_before(&file.code, occurrence.start).is_some_and(|path| path.is_empty())
        })
        .all(|occurrence| {
            let tail = file.code[occurrence.end..].trim_start();
            tail.starts_with("::") && !tail.starts_with("::<")
        })
}

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset.min(source.len())].matches('\n').count() + 1
}

/// Renamed references whose scopes already bind the new name.
fn captured(
    file: &RustFile<'_>,
    request: &NewName<'_>,
    ignored: &BTreeSet<usize>,
    found: &mut Vec<Clash>,
) {
    let Some(references) = request.references.get(file.path) else {
        return;
    };
    for at in references {
        let through = file
            .parsed
            .resolve(request.old, *at, request.namespaces, &BTreeSet::new());
        let (kind, offset) =
            match file
                .parsed
                .resolve(request.new, *at, request.namespaces, ignored)
            {
                Resolved::Local(index) | Resolved::Block(index) => {
                    let Some(binder) = file.parsed.binder(index) else {
                        continue;
                    };
                    // A renamed block item nearer than the new name's binding still wins.
                    if let Resolved::Block(own) = through
                        && file
                            .parsed
                            .binder(own)
                            .is_some_and(|own| own.scope.0 > binder.scope.0)
                    {
                        continue;
                    }
                    ("CAPTURE", binder.offset)
                }
                Resolved::Item(offset) | Resolved::Leaf(offset) => {
                    if module_import(file, request, offset) {
                        continue;
                    }
                    let kind = if through == Resolved::Glob {
                        "CAPTURE"
                    } else {
                        "NAME_TAKEN"
                    };
                    (kind, offset)
                }
                Resolved::Glob | Resolved::Outside => continue,
            };
        found.push(Clash {
            kind,
            file: file.path.to_owned(),
            offset,
            reason: format!(
                "`{}` is already bound where `{}` is used at line {}; the renamed reference \
                 would resolve to that binding instead",
                request.new,
                request.old,
                line_of(file.source, *at)
            ),
        });
    }
}

/// Items and `use` leaves of the new name in a module where the rename binds it explicitly.
fn taken(
    file: &RustFile<'_>,
    request: &NewName<'_>,
    ignored: &BTreeSet<usize>,
    found: &mut Vec<Clash>,
) {
    let modules = request
        .explicit
        .iter()
        .filter(|(path, _)| path == file.path)
        .map(|(_, inside)| inside.as_slice())
        .collect::<Vec<_>>();
    if modules.is_empty() {
        return;
    }
    let items = file
        .parsed
        .items
        .iter()
        .filter(|item| {
            request
                .namespaces
                .meets(Some(item.values), Some(item.types))
        })
        .map(|item| (item.offset, &item.ident, &item.inside));
    let leaves = file
        .parsed
        .leaves
        .iter()
        .map(|leaf| (leaf.offset, &leaf.local, &leaf.inside));
    for (offset, ident, inside) in items.chain(leaves) {
        if ident != request.new
            || ignored.contains(&offset)
            || !modules.contains(&inside.as_slice())
            || module_import(file, request, offset)
        {
            continue;
        }
        found.push(Clash {
            kind: "NAME_TAKEN",
            file: file.path.to_owned(),
            offset,
            reason: format!(
                "`{}` is already declared or imported in the module that would also bind the \
                 renamed `{}`",
                request.new, request.old
            ),
        });
    }
}

/// Unqualified uses of the new name, in a module where the rename binds it, that today resolve
/// to the prelude, another crate or another glob.
fn shadowed(
    file: &RustFile<'_>,
    request: &NewName<'_>,
    ignored: &BTreeSet<usize>,
    found: &mut Vec<Clash>,
) {
    let modules = request
        .explicit
        .iter()
        .chain(request.globbed)
        .filter(|(path, _)| path == file.path)
        .map(|(_, inside)| inside.as_slice())
        .collect::<Vec<_>>();
    if modules.is_empty() {
        return;
    }
    let bindings = file.parsed.binding_offsets(request.new);
    for occurrence in crate::lexical::occurrences(file.path, file.source, request.new) {
        let at = occurrence.start;
        if !occurrence.context.is_code()
            || bindings.contains(&at)
            || ignored.contains(&at)
            || file.parsed.locals.opaque(at)
            || !modules.contains(&module_at(&file.parsed, at))
            || path_before(&file.code, at).is_none_or(|path| !path.is_empty())
            || !bare_use(&file.code, at, occurrence.end, request.namespaces)
        {
            continue;
        }
        if matches!(
            file.parsed
                .resolve(request.new, at, request.namespaces, ignored),
            Resolved::Glob | Resolved::Outside
        ) {
            found.push(Clash {
                kind: "SHADOWS",
                file: file.path.to_owned(),
                offset: at,
                reason: format!(
                    "`{}` here resolves to something outside this module (the prelude, another \
                     crate or a glob import); once `{}` is renamed it would resolve to the \
                     renamed item instead",
                    request.new, request.old
                ),
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Crates, modules and paths
// ---------------------------------------------------------------------------------------------

/// A file's crate and module, or `None` when its place in a crate is not known from its path.
///
/// `<prefix>src/lib.rs` is the library root and every other file under `<prefix>src/` a module
/// of it (`a.rs` and `a/mod.rs` are `a`). `src/main.rs` beside a `lib.rs`, a `src/bin/` target, and a
/// single file directly in `tests/`, `examples/` or `benches/` are crates of their own.
fn file_module(path: &str, files: &BTreeSet<String>) -> Option<ModulePath> {
    let path = path.replace('\\', "/");
    let stem = path.strip_suffix(".rs")?;
    let own = || {
        Some(ModulePath {
            krate: path.clone(),
            segments: Vec::new(),
        })
    };
    // A `src/` directory decides: `src/tests/a.rs` is a module, and so is
    // `tests/fixture/src/a.rs`, of the fixture's own crate. Only a path with no `src/` can be a
    // single-file test, example or bench target.
    let marker = |name: &str| {
        if stem.starts_with(name) {
            Some(0)
        } else {
            stem.rfind(&format!("/{name}")).map(|at| at + 1)
        }
    };
    let Some(at) = marker("src/") else {
        let rest_at = ["tests/", "examples/", "benches/"]
            .into_iter()
            .filter_map(|name| marker(name).map(|at| at + name.len()))
            .max()?;
        return if stem[rest_at..].contains('/') {
            None
        } else {
            own()
        };
    };
    let (prefix, rest) = (&stem[..at], &stem[at + 4..]);
    let root = format!("{prefix}src/");
    if let Some(binary) = rest.strip_prefix("bin/") {
        return if binary.contains('/') && !binary.ends_with("/main") {
            None
        } else {
            own()
        };
    }
    if rest == "main" && files.contains(&format!("{root}lib.rs")) {
        return own();
    }
    let mut segments = rest.split('/').map(str::to_owned).collect::<Vec<_>>();
    if matches!(rest, "lib" | "main") {
        segments.clear();
    } else if segments.last().is_some_and(|last| last == "mod") {
        segments.pop();
    }
    Some(ModulePath {
        krate: root,
        segments,
    })
}

/// The library's name as other targets write it (`my-lib` is `my_lib`), from its manifest.
fn library_name(state: &RepositoryState, krate: &str) -> Option<String> {
    let prefix = krate.strip_suffix("src/")?;
    let manifest = crate::evidence::read_source(state.root(), &format!("{prefix}Cargo.toml"))?;
    let mut section = "";
    let mut package = None;
    let mut library = None;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some(value) = line
            .strip_prefix("name")
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix('='))
            .map(|rest| rest.trim().trim_matches('"').to_owned())
        else {
            continue;
        };
        match section {
            "[package]" => package = Some(value),
            "[lib]" => library = Some(value),
            _ => {}
        }
    }
    library.or(package).map(|name| name.replace('-', "_"))
}

/// The module a `prefix` path names when written in module `from`, or `None` when it does not
/// resolve inside this repository.
fn resolve(
    from: &ModulePath,
    prefix: &[String],
    library: Option<(&str, &str)>,
) -> Option<ModulePath> {
    let (first, rest) = prefix.split_first()?;
    let (krate, mut segments, rest) = match first.as_str() {
        "crate" => (from.krate.clone(), Vec::new(), rest),
        "self" | "super" => (from.krate.clone(), from.segments.clone(), prefix),
        "" => return None,
        name => match library {
            Some((library, krate)) if library == name && krate != from.krate => {
                (krate.to_owned(), Vec::new(), rest)
            }
            _ => (from.krate.clone(), from.segments.clone(), prefix),
        },
    };
    for segment in rest {
        match segment.as_str() {
            "self" => {}
            "super" => {
                segments.pop()?;
            }
            "crate" => return None,
            other => segments.push(other.to_owned()),
        }
    }
    Some(ModulePath { krate, segments })
}

/// The `a::b::` path written right before `at` in blanked-code text, outermost first: `Some`
/// and empty when nothing qualifies the name, `None` when the qualifier is not a plain module
/// path (`<T as Trait>::`, `Vec::<u8>::`, a leading `::`).
fn path_before(code: &str, at: usize) -> Option<Vec<String>> {
    let bytes = code.as_bytes();
    let mut end = at;
    let mut segments = Vec::new();
    loop {
        let mut cursor = end;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor < 2 || &bytes[cursor - 2..cursor] != b"::" {
            break;
        }
        cursor -= 2;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        let stop = cursor;
        while cursor > 0 && (bytes[cursor - 1].is_ascii_alphanumeric() || bytes[cursor - 1] == b'_')
        {
            cursor -= 1;
        }
        if cursor == stop {
            return None;
        }
        segments.push(code.get(cursor..stop)?.to_owned());
        end = cursor;
    }
    segments.reverse();
    Some(segments)
}

/// Parses a file for its modules, `use` leaves, items and function scopes, or `None` when its
/// spans would not line up with the text (a byte-order mark, a shebang) or it does not parse.
fn parse(source: &str) -> Option<Parsed> {
    if source.starts_with('\u{feff}') || (source.starts_with("#!") && !source.starts_with("#![")) {
        return None;
    }
    let file = syn::parse_file(source).ok()?;
    let mut parsed = Parsed::default();
    collect(&file.items, &[], &mut parsed);
    Some(parsed)
}

fn collect(items: &[syn::Item], inside: &[String], parsed: &mut Parsed) {
    for item in items {
        match item {
            syn::Item::Use(item) if item.leading_colon.is_none() => {
                let mut prefix = Vec::new();
                leaves(&item.tree, &mut prefix, inside, parsed);
                super::rename_locals::note_attributes(&item.attrs, &mut parsed.locals);
            }
            syn::Item::Mod(module) => {
                let mut nested = inside.to_vec();
                nested.push(module.ident.to_string());
                parsed.items.push(Declared {
                    offset: module.ident.span().byte_range().start,
                    ident: module.ident.to_string(),
                    inside: inside.to_vec(),
                    values: false,
                    types: true,
                    module: true,
                });
                super::rename_locals::note_attributes(&module.attrs, &mut parsed.locals);
                if let Some((_, content)) = &module.content {
                    let range = module.span().byte_range();
                    parsed
                        .modules
                        .push((range.start, range.end, nested.clone()));
                    collect(content, &nested, parsed);
                }
            }
            other => {
                if let syn::Item::Enum(item) = other {
                    parsed.variants.extend(
                        item.variants
                            .iter()
                            .map(|variant| variant.ident.span().byte_range().start),
                    );
                }
                methods::note_item(other, parsed);
                if let Some((ident, values, types)) = item_ident(other) {
                    parsed.items.push(Declared {
                        offset: ident.span().byte_range().start,
                        ident: ident.to_string(),
                        inside: inside.to_vec(),
                        values,
                        types,
                        module: false,
                    });
                }
                super::rename_locals::walk_item(other, &mut parsed.locals);
            }
        }
    }
}

/// An item's name and whether it fills the value and the type namespace.
fn item_ident(item: &syn::Item) -> Option<(&syn::Ident, bool, bool)> {
    match item {
        syn::Item::Fn(item) => Some((&item.sig.ident, true, false)),
        syn::Item::Struct(item) => Some((
            &item.ident,
            !matches!(item.fields, syn::Fields::Named(_)),
            true,
        )),
        syn::Item::Enum(item) => Some((&item.ident, false, true)),
        syn::Item::Const(item) => Some((&item.ident, true, false)),
        syn::Item::Static(item) => Some((&item.ident, true, false)),
        syn::Item::Trait(item) => Some((&item.ident, false, true)),
        syn::Item::TraitAlias(item) => Some((&item.ident, false, true)),
        syn::Item::Type(item) => Some((&item.ident, false, true)),
        syn::Item::Union(item) => Some((&item.ident, false, true)),
        syn::Item::Macro(item) => item.ident.as_ref().map(|ident| (ident, false, false)),
        _ => None,
    }
}

fn leaves(tree: &syn::UseTree, prefix: &mut Vec<String>, inside: &[String], parsed: &mut Parsed) {
    let mut push = |ident: &syn::Ident, alias: Option<&syn::Ident>, prefix: &[String]| {
        parsed.leaves.push(Leaf {
            offset: ident.span().byte_range().start,
            ident: ident.to_string(),
            prefix: prefix.to_vec(),
            inside: inside.to_vec(),
            binds: alias.is_none(),
            // `use a::b::{self}` brings `b` into scope.
            local: match alias {
                Some(alias) => alias.to_string(),
                None if ident == "self" => prefix.last().cloned().unwrap_or_default(),
                None => ident.to_string(),
            },
            alias: alias.map(|alias| alias.span().byte_range().start),
        });
    };
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            leaves(&path.tree, prefix, inside, parsed);
            prefix.pop();
        }
        syn::UseTree::Name(name) => push(&name.ident, None, prefix),
        syn::UseTree::Rename(rename) => push(&rename.ident, Some(&rename.rename), prefix),
        syn::UseTree::Group(group) => {
            for item in &group.items {
                leaves(item, prefix, inside, parsed);
            }
        }
        syn::UseTree::Glob(_) => parsed.globs.push((inside.to_vec(), prefix.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ModulePath, Namespaces, Resolved, bare_use, file_module, parse, path_before, resolve,
        shorthand,
    };
    use std::collections::BTreeSet;

    fn module(krate: &str, segments: &[&str]) -> ModulePath {
        ModulePath {
            krate: krate.to_owned(),
            segments: segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect(),
        }
    }

    fn strings(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    const VALUES: Namespaces = Namespaces {
        values: true,
        types: false,
    };

    #[test]
    fn files_map_to_their_crate_and_module() {
        let files = ["src/lib.rs".to_owned()]
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(file_module("src/lib.rs", &files), Some(module("src/", &[])));
        assert_eq!(
            file_module("src/a.rs", &files),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            file_module("src/a/mod.rs", &files),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            file_module("crates/x/src/a/b.rs", &files),
            Some(module("crates/x/src/", &["a", "b"]))
        );
        assert_eq!(
            file_module("src/main.rs", &files),
            Some(module("src/main.rs", &[]))
        );
        assert_eq!(
            file_module("tests/it.rs", &files),
            Some(module("tests/it.rs", &[]))
        );
        assert_eq!(file_module("tests/common/mod.rs", &files), None);
        assert_eq!(
            file_module("src/tests/a.rs", &files),
            Some(module("src/", &["tests", "a"]))
        );
        assert_eq!(
            file_module("tests/fixture/src/a.rs", &files),
            Some(module("tests/fixture/src/", &["a"]))
        );
        assert_eq!(file_module("build/a.py", &files), None);
    }

    #[test]
    fn paths_resolve_from_their_module() {
        let from = module("src/", &["a", "tests"]);
        assert_eq!(
            resolve(&from, &strings(&["super"]), None),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            resolve(&from, &strings(&["crate", "b"]), None),
            Some(module("src/", &["b"]))
        );
        assert_eq!(
            resolve(&from, &strings(&["inner"]), None),
            Some(module("src/", &["a", "tests", "inner"]))
        );
        let test = module("tests/it.rs", &[]);
        assert_eq!(
            resolve(
                &test,
                &strings(&["fixture", "a"]),
                Some(("fixture", "src/"))
            ),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            resolve(&module("src/", &[]), &strings(&["super"]), None),
            None
        );
    }

    #[test]
    fn the_qualifier_before_a_name_is_read_back_to_front() {
        let code = "x + crate::a::helper() + helper() + <T as Tr>::helper()";
        let at = code.find("helper").expect("first");
        assert_eq!(path_before(code, at), Some(strings(&["crate", "a"])));
        let bare = code[at + 1..].find("helper").expect("second") + at + 1;
        assert_eq!(path_before(code, bare), Some(Vec::new()));
        let qualified = code.rfind("helper").expect("third");
        assert_eq!(path_before(code, qualified), None);
    }

    #[test]
    fn a_bare_name_resolves_through_the_scopes_around_it() {
        let source = "use crate::a::helper;\n\nfn one() -> u8 {\n    helper()\n}\n\nfn two() -> u8 {\n    use crate::b::helper;\n    helper()\n}\n\nfn three(helper: u8) -> u8 {\n    helper\n}\n\nmod inner {\n    use super::*;\n    fn x() -> u8 {\n        helper()\n    }\n}\n";
        let parsed = parse(source).expect("parses");
        let none = BTreeSet::new();
        let at = |nth: usize| {
            source
                .match_indices("helper")
                .nth(nth)
                .map(|(at, _)| at)
                .expect("occurrence")
        };
        assert_eq!(
            parsed.resolve("helper", at(1), VALUES, &none),
            Resolved::Leaf(at(0))
        );
        assert!(matches!(
            parsed.resolve("helper", at(3), VALUES, &none),
            Resolved::Block(_)
        ));
        assert!(matches!(
            parsed.resolve("helper", at(5), VALUES, &none),
            Resolved::Local(_)
        ));
        assert_eq!(
            parsed.resolve("helper", at(6), VALUES, &none),
            Resolved::Glob
        );
    }

    #[test]
    fn labels_macros_members_and_shorthand_fields_are_not_bare_uses() {
        let code = "Rect { width: compute() } + x.width + width!() + width(1) + Rect { width }";
        let label = code.find("width").expect("label");
        assert!(!bare_use(code, label, label + 5, VALUES));
        let call = code.find("width(1)").expect("call");
        assert!(bare_use(code, call, call + 5, VALUES));
        let field = code.rfind("width").expect("shorthand");
        assert!(shorthand(code, field, field + 5));
        assert!(!shorthand(code, call, call + 5));
    }
}
