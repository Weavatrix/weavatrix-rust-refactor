//! Where a Rust declaration lives, and what a name means there.
//!
//! The extract planners move code between modules. That preserves behaviour only when the moved
//! text means the same thing at its new home, and the new home is reachable from every old one:
//!
//! * `tests/a.rs` and `tests/b.rs` are two crates, and `src/main.rs` is a third: nothing is
//!   shared between them through a `crate::` path. [`file_module`] names a file's crate and
//!   module, and gives up on a layout it cannot place — `tests/common/mod.rs`, which several
//!   test crates may include, or a package without `src/lib.rs` or `src/main.rs`.
//! * A function in a private module is invisible to a sibling, whatever its own `pub(crate)`
//!   says. [`Place::hidden_from`] walks every module declaration on the way: its visibility,
//!   and whether a `cfg` makes it conditional. A `#[path]` module is not placed at all.
//! * `LIMIT` is `alpha::LIMIT` in one file and `beta::LIMIT` in another. [`Scope::meaning`]
//!   resolves a name the way a module scope does — declared there, imported there, brought by
//!   a glob, or from outside every module (prelude, extern crate) — and [`disagreement`] names
//!   the first word of a text that means different things in two scopes.
//!
//! * `x.bump()` is `Double::bump` where `Double` is imported and `Triple::bump` where `Triple`
//!   is. When a text calls a method or an associated function, the traits each module brings
//!   into scope — imports that may name a trait, `as _` imports, globs, traits declared there —
//!   must be the same.
//! * `module_path!()`, `file!()`, `line!()` and the `include*!` macros expand to where they are
//!   compiled, and a macro this crate cannot see may expand to them.
//! * `src/util.rs` is in the library, but `src/main.rs` may also compile it with `mod util;`.
//!   Such a file, and every file when a crate root has a `#[path]` module, is not placed.
//!
//! Every answer leans to "different": a name an item-level macro may declare, a macro found by
//! textual scope, or a `self::` / `super::` path counts as a disagreement between two modules.

use crate::evidence::read_source;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use weavatrix_rust::RepositoryState;

/// Macros that expand to where they are compiled: two modules never read them the same way.
const LOCATION_MACROS: [&str; 7] = [
    "module_path",
    "file",
    "line",
    "column",
    "include",
    "include_str",
    "include_bytes",
];

/// Item-level macros whose declarations are named in their own tokens.
const DECLARING_MACROS: [&str; 2] = ["thread_local", "lazy_static"];

/// Standard-library types an import may name that are not traits, so importing one never
/// changes what a method call resolves to.
const STD_TYPES: [&str; 32] = [
    "Arc",
    "BTreeMap",
    "BTreeSet",
    "BinaryHeap",
    "Box",
    "Cell",
    "Command",
    "Cow",
    "Duration",
    "Entry",
    "File",
    "HashMap",
    "HashSet",
    "Instant",
    "LinkedList",
    "Mutex",
    "OnceCell",
    "OnceLock",
    "Ordering",
    "OsStr",
    "OsString",
    "Path",
    "PathBuf",
    "PhantomData",
    "Rc",
    "RefCell",
    "RwLock",
    "String",
    "SystemTime",
    "Vec",
    "VecDeque",
    "Weak",
];

/// Macros every module sees the same way: the standard library's.
pub(super) const STD_MACROS: [&str; 33] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "include",
    "include_bytes",
    "include_str",
    "line",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "print",
    "println",
    "stringify",
    "thread_local",
    "todo",
    "vec",
    "write",
    "writeln",
];

/// Primitive types: no module, glob or prelude changes what they name.
const PRIMITIVES: [&str; 17] = [
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64",
];

/// Words that never name an item.
const KEYWORDS: [&str; 47] = [
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "abstract",
    "become",
    "box",
    "do",
    "final",
    "macro",
    "override",
    "yield",
    "macro_rules",
];

/// The crate a file compiles into and the module path it gives its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileModule {
    /// The package directory and the target: `lib`, `bin:main`, `tests:smoke`.
    pub krate: String,
    /// The package directory, empty or ending in `/`.
    package: String,
    /// The crate root file the module tree starts from.
    root: String,
    /// `crate` first, then one segment per module.
    pub path: Vec<String>,
}

/// A repository's crate layout, read once per plan: which `src/` files a crate root other than
/// the library may compile too.
pub(super) struct Layout<'a> {
    state: &'a RepositoryState,
    /// Per package: the file modules `src/main.rs` declares, or `None` when some crate root has
    /// a `#[path]` module or does not parse, so no `src/` file is placed.
    others: RefCell<BTreeMap<String, Option<BTreeSet<String>>>>,
    /// Per package: whether its manifest names edition 2021 or later.
    editions: RefCell<BTreeMap<String, bool>>,
    /// Per library crate: the names its `pub use` items bring, or `None` when it may re-export
    /// anything ([`reexported_names`]).
    reexported: RefCell<BTreeMap<String, Option<BTreeSet<String>>>>,
}

impl<'a> Layout<'a> {
    pub(super) fn new(state: &'a RepositoryState) -> Self {
        Self {
            state,
            others: RefCell::new(BTreeMap::new()),
            editions: RefCell::new(BTreeMap::new()),
            reexported: RefCell::new(BTreeMap::new()),
        }
    }

    /// Whether the crate of `place` is edition 2021 or later, where a trait never stands as a
    /// bare type: a name used as one is a type.
    pub(super) fn modern(&self, place: &Place) -> bool {
        let mut editions = self.editions.borrow_mut();
        *editions.entry(place.package.clone()).or_insert_with(|| {
            read_source(self.state.root(), &format!("{}Cargo.toml", place.package))
                .is_some_and(|manifest| modern_manifest(&manifest))
        })
    }

    /// Whether a crate root other than `root` may compile `src/<first>` too.
    fn included_elsewhere(&self, package: &str, root: &str, first: &str) -> bool {
        let mut others = self.others.borrow_mut();
        others
            .entry(package.to_owned())
            .or_insert_with(|| other_roots(self.state, package, root))
            .as_ref()
            .is_none_or(|declared| declared.contains(first))
    }
}

/// Whether a manifest's `[package]` names an edition of 2021 or later; an inherited or missing
/// edition (2015) is not.
fn modern_manifest(manifest: &str) -> bool {
    manifest.lines().any(|line| {
        let Some(value) = line.trim().strip_prefix("edition") else {
            return false;
        };
        let Some(value) = value.trim_start().strip_prefix('=') else {
            return false;
        };
        value
            .trim()
            .trim_matches('"')
            .parse::<u32>()
            .is_ok_and(|year| year >= 2021)
    })
}

/// The crate and module of `file`, or `None` when the layout does not say.
pub(super) fn file_module(layout: &Layout<'_>, file: &str) -> Option<FileModule> {
    let state = layout.state;
    let normalized = file.replace('\\', "/");
    let stem = normalized.strip_suffix(".rs")?;
    let parts = stem.split('/').collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        if !matches!(*part, "src" | "tests" | "benches" | "examples") {
            continue;
        }
        let mut package = String::new();
        for segment in &parts[..index] {
            package.push_str(segment);
            package.push('/');
        }
        if exists(state, &format!("{package}Cargo.toml")) {
            return target(layout, &package, part, &parts[index + 1..]);
        }
    }
    None
}

fn exists(state: &RepositoryState, file: &str) -> bool {
    state.root().join(file).is_file()
}

fn crate_root(package: &str, krate: &str, root: String) -> FileModule {
    FileModule {
        krate: format!("{package}{krate}"),
        package: package.to_owned(),
        root,
        path: vec!["crate".to_owned()],
    }
}

fn target(layout: &Layout<'_>, package: &str, kind: &str, rest: &[&str]) -> Option<FileModule> {
    let file = |tail: &str| format!("{package}{kind}/{tail}.rs");
    match (kind, rest) {
        ("src", ["lib"]) => Some(crate_root(package, "lib", file("lib"))),
        ("src", ["main"]) => Some(crate_root(package, "bin:main", file("main"))),
        ("src", ["bin", name]) => Some(crate_root(
            package,
            &format!("bin:{name}"),
            file(&format!("bin/{name}")),
        )),
        ("src", ["bin", name, "main"]) => Some(crate_root(
            package,
            &format!("bin:{name}"),
            file(&format!("bin/{name}/main")),
        )),
        ("src", ["bin", ..]) | (_, []) => None,
        ("src", modules) => library_module(layout, package, modules),
        (_, [name]) => Some(crate_root(package, &format!("{kind}:{name}"), file(name))),
        (_, [name, "main"]) => Some(crate_root(
            package,
            &format!("{kind}:{name}"),
            file(&format!("{name}/main")),
        )),
        _ => None,
    }
}

fn library_module(layout: &Layout<'_>, package: &str, modules: &[&str]) -> Option<FileModule> {
    let state = layout.state;
    let lib = format!("{package}src/lib.rs");
    let main = format!("{package}src/main.rs");
    let (krate, root) = if exists(state, &lib) {
        ("lib", lib)
    } else if exists(state, &main) {
        ("bin:main", main)
    } else {
        return None;
    };
    let modules = modules.strip_suffix(&["mod"]).unwrap_or(modules);
    if modules.is_empty() || !modules.iter().all(|module| is_ident(module)) {
        return None;
    }
    if layout.included_elsewhere(package, &root, modules[0]) {
        return None;
    }
    let mut module = crate_root(package, krate, root);
    module
        .path
        .extend(modules.iter().map(|segment| (*segment).to_owned()));
    Some(module)
}

/// The file modules `src/main.rs` declares when it is not `root`, or `None` when a binary, test,
/// example or bench root has a `#[path]` module or does not parse: it may compile any file.
fn other_roots(state: &RepositoryState, package: &str, root: &str) -> Option<BTreeSet<String>> {
    let main = format!("{package}src/main.rs");
    let mut roots = vec![main.clone()];
    for directory in ["src/bin", "tests", "examples", "benches"] {
        roots.extend(rust_files(state, &format!("{package}{directory}")));
    }
    let mut declared = BTreeSet::new();
    for other in roots.into_iter().filter(|other| other != root) {
        let Some(source) = read_source(state.root(), &other) else {
            continue;
        };
        if !source.contains("mod") {
            continue;
        }
        let parsed = syn::parse_file(&source).ok()?;
        if has_path_module(&parsed.items) {
            return None;
        }
        if other == main {
            declared.extend(parsed.items.iter().filter_map(|item| match item {
                syn::Item::Mod(module) if module.content.is_none() => {
                    Some(module.ident.to_string())
                }
                _ => None,
            }));
        }
    }
    Some(declared)
}

/// The `.rs` files directly in `directory` and its `name/main.rs` roots.
fn rust_files(state: &RepositoryState, directory: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(state.root().join(directory)) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if super::is_tool_state_name(&name) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let main = format!("{directory}/{name}/main.rs");
            if exists(state, &main) {
                files.push(main);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(format!("{directory}/{name}"));
        }
    }
    files
}

/// Whether `items`, inline modules included, hold a `#[path]` module.
fn has_path_module(items: &[syn::Item]) -> bool {
    items.iter().any(|item| {
        let syn::Item::Mod(module) = item else {
            return false;
        };
        module.attrs.iter().any(|attribute| {
            attribute.path().is_ident("path")
                || (attribute.path().is_ident("cfg_attr")
                    && contains_word(&quote_attribute(attribute), "path"))
        }) || module
            .content
            .as_ref()
            .is_some_and(|(_, inner)| has_path_module(inner))
    })
}

fn quote_attribute(attribute: &syn::Attribute) -> String {
    match &attribute.meta {
        syn::Meta::List(list) => list.tokens.to_string(),
        _ => String::new(),
    }
}

fn is_ident(word: &str) -> bool {
    let mut characters = word.chars();
    characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
        && !KEYWORDS.contains(&word)
}

/// Who may name an item: any code in the crate, or code inside one module.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reach {
    Crate,
    Within(Vec<String>),
}

/// One module on the way to an item: its name, who may see it, whether it is `pub` (other
/// crates may name it too), and whether a `cfg` gates it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    name: String,
    reach: Reach,
    public: bool,
    gated: bool,
}

/// An item's module: its crate and every module declaration from the crate root down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    pub krate: String,
    /// The package directory, empty or ending in `/`.
    package: String,
    steps: Vec<Step>,
}

impl Place {
    /// The module path, `crate` first.
    pub(super) fn path(&self) -> Vec<String> {
        let mut path = vec!["crate".to_owned()];
        path.extend(self.steps.iter().map(|step| step.name.clone()));
        path
    }

    /// The module path as Rust source: `crate::fx::alpha`.
    pub(super) fn path_text(&self) -> String {
        self.path().join("::")
    }

    /// Whether another crate may name a `pub` item of this module: the crate is the package's
    /// library, the one crate others depend on, and either every module on the way is `pub` or
    /// a `pub use` in the library may re-export the item, `name`, or a module on the way
    /// ([`may_reexport`]).
    pub(super) fn exported(&self, layout: &Layout<'_>, name: &str) -> bool {
        if self.krate != format!("{}lib", self.package) {
            return false;
        }
        if self.steps.iter().all(|step| step.public) {
            return true;
        }
        let mut names = vec![name];
        names.extend(self.steps.iter().map(|step| step.name.as_str()));
        may_reexport(layout, self, &names)
    }

    /// Why code in module `from` of the same crate cannot name an item of this module that is
    /// itself `pub(crate)`, or `None` when it can.
    pub(super) fn hidden_from(&self, from: &[String]) -> Option<String> {
        let mut own = vec!["crate".to_owned()];
        for step in &self.steps {
            own.push(step.name.clone());
            if let Reach::Within(scope) = &step.reach
                && !from.starts_with(scope)
            {
                return Some(format!(
                    "module `{}` is private to `{}`",
                    own.join("::"),
                    scope.join("::")
                ));
            }
            if step.gated && !from.starts_with(&own) {
                return Some(format!(
                    "module `{}` exists only under a cfg attribute",
                    own.join("::")
                ));
            }
        }
        None
    }
}

/// The module that holds byte `offset` of `file`: the file's module, then every inline
/// `mod name { ... }` around the offset. Also returns that module's own items.
pub(super) fn place_at<'a>(
    layout: &Layout<'_>,
    file: &str,
    parsed: &'a syn::File,
    offset: usize,
) -> Option<(Place, &'a [syn::Item])> {
    let module = file_module(layout, file)?;
    let mut steps = file_steps(layout.state, &module)?;
    let mut path = module.path.clone();
    let mut items = parsed.items.as_slice();
    'descend: loop {
        for item in items {
            let syn::Item::Mod(inline) = item else {
                continue;
            };
            let Some((_, inner)) = &inline.content else {
                continue;
            };
            if !inline.span().byte_range().contains(&offset) {
                continue;
            }
            let reach = reach(&inline.vis, &path)?;
            path.push(inline.ident.to_string());
            steps.push(Step {
                name: inline.ident.to_string(),
                reach,
                public: matches!(inline.vis, syn::Visibility::Public(_)),
                gated: gated(&inline.attrs),
            });
            items = inner.as_slice();
            continue 'descend;
        }
        break;
    }
    Some((
        Place {
            krate: module.krate,
            package: module.package,
            steps,
        },
        items,
    ))
}

/// Whether a `pub use` in the crate of `place` may re-export one of `names` beyond the crate.
fn may_reexport(layout: &Layout<'_>, place: &Place, names: &[&str]) -> bool {
    let cached = layout.reexported.borrow().get(&place.krate).cloned();
    let known = cached.unwrap_or_else(|| {
        let found = reexported_names(layout, place);
        layout
            .reexported
            .borrow_mut()
            .insert(place.krate.clone(), found.clone());
        found
    });
    known.is_none_or(|brought| names.iter().any(|name| brought.contains(*name)))
}

/// The names the `pub use` items of the crate of `place` bring, or `None` when it may re-export
/// anything: a glob, an item-level macro whose expansion is not seen, or a file of the
/// package's `src/` that this layout cannot place or that does not parse.
fn reexported_names(layout: &Layout<'_>, place: &Place) -> Option<BTreeSet<String>> {
    let state = layout.state;
    let source_dir = format!("{}src/", place.package);
    let binaries = format!("{source_dir}bin/");
    let files = state
        .graph()
        .nodes()
        .iter()
        .filter_map(|node| node.span.as_ref())
        .map(|span| span.file.replace('\\', "/"))
        .filter(|file| {
            std::path::Path::new(file)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
        })
        .collect::<BTreeSet<_>>();
    let mut brought = BTreeSet::new();
    for file in files {
        match file_module(layout, &file) {
            Some(module) if module.krate == place.krate => {}
            None if file.starts_with(&source_dir) && !file.starts_with(&binaries) => return None,
            _ => continue,
        }
        let parsed =
            read_source(state.root(), &file).and_then(|source| syn::parse_file(&source).ok())?;
        if !public_imports(&parsed.items, &mut brought) {
            return None;
        }
    }
    Some(brought)
}

/// Adds the names the `pub use` items among `items` bring; `false` when one may bring anything.
fn public_imports(items: &[syn::Item], brought: &mut BTreeSet<String>) -> bool {
    items.iter().all(|item| match item {
        syn::Item::Use(import) if matches!(import.vis, syn::Visibility::Public(_)) => {
            tree_names(&import.tree, None, brought)
        }
        syn::Item::Mod(module) => module
            .content
            .as_ref()
            .is_none_or(|(_, inner)| public_imports(inner, brought)),
        syn::Item::Macro(invocation) => {
            invocation.ident.is_some()
                || invocation.mac.path.segments.last().is_some_and(|segment| {
                    DECLARING_MACROS.contains(&segment.ident.to_string().as_str())
                })
        }
        syn::Item::Verbatim(_) => false,
        _ => true,
    })
}

/// Adds the names a `use` tree brings, `last` being the path segment before it; `false` for a
/// glob, which brings anything, or a `self` with no segment before it.
fn tree_names(
    tree: &syn::UseTree,
    last: Option<&syn::Ident>,
    brought: &mut BTreeSet<String>,
) -> bool {
    match tree {
        syn::UseTree::Path(path) => tree_names(&path.tree, Some(&path.ident), brought),
        syn::UseTree::Name(syn::UseName { ident })
        | syn::UseTree::Rename(syn::UseRename { ident, .. }) => {
            // `path::{self}` brings the module `path` names.
            let named = if ident == "self" { last } else { Some(ident) };
            named.is_some_and(|name| {
                brought.insert(name.to_string());
                true
            })
        }
        syn::UseTree::Glob(_) => false,
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .all(|item| tree_names(item, last, brought)),
    }
}

/// The module of a whole file, for an item appended at its end.
pub(super) fn file_place(layout: &Layout<'_>, file: &str) -> Option<Place> {
    let module = file_module(layout, file)?;
    let steps = file_steps(layout.state, &module)?;
    Some(Place {
        krate: module.krate,
        package: module.package,
        steps,
    })
}

fn file_steps(state: &RepositoryState, module: &FileModule) -> Option<Vec<Step>> {
    let mut steps = Vec::new();
    for depth in 1..module.path.len() {
        let parent = &module.path[..depth];
        steps.push(declared_module(state, module, parent, &module.path[depth])?);
    }
    Some(steps)
}

/// The `mod name;` declaration in `parent`'s file, or `None` when it is missing, inline, or
/// carries `#[path]`.
fn declared_module(
    state: &RepositoryState,
    module: &FileModule,
    parent: &[String],
    name: &str,
) -> Option<Step> {
    let file = module_file(state, module, parent)?;
    let source = read_source(state.root(), &file)?;
    let parsed = syn::parse_file(&source).ok()?;
    for item in &parsed.items {
        let syn::Item::Mod(declaration) = item else {
            continue;
        };
        if declaration.ident != name {
            continue;
        }
        if declaration.content.is_some()
            || declaration
                .attrs
                .iter()
                .any(|attribute| attribute.path().is_ident("path"))
        {
            return None;
        }
        return Some(Step {
            name: name.to_owned(),
            reach: reach(&declaration.vis, parent)?,
            public: matches!(declaration.vis, syn::Visibility::Public(_)),
            gated: gated(&declaration.attrs),
        });
    }
    None
}

fn module_file(state: &RepositoryState, module: &FileModule, path: &[String]) -> Option<String> {
    if path.len() <= 1 {
        return Some(module.root.clone());
    }
    let joined = path[1..].join("/");
    let base = format!("{}src/", module.package);
    [
        format!("{base}{joined}.rs"),
        format!("{base}{joined}/mod.rs"),
    ]
    .into_iter()
    .find(|candidate| exists(state, candidate))
}

fn gated(attributes: &[syn::Attribute]) -> bool {
    attributes
        .iter()
        .any(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"))
}

/// Who may see an item declared in module `parent` with `visibility`; `None` for a
/// `pub(in path)` this module does not resolve.
fn reach(visibility: &syn::Visibility, parent: &[String]) -> Option<Reach> {
    match visibility {
        syn::Visibility::Public(_) => Some(Reach::Crate),
        syn::Visibility::Inherited => Some(Reach::Within(parent.to_vec())),
        syn::Visibility::Restricted(restricted) => {
            let segments = restricted
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>();
            match segments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["crate"] => Some(Reach::Crate),
                ["self"] => Some(Reach::Within(parent.to_vec())),
                ["super"] if parent.len() > 1 => {
                    Some(Reach::Within(parent[..parent.len() - 1].to_vec()))
                }
                ["crate", ..] => Some(Reach::Within(segments.clone())),
                _ => None,
            }
        }
    }
}

/// What the names of one module mean: declared there, imported there, or neither.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Scope {
    path: Vec<String>,
    declared: BTreeSet<String>,
    imports: BTreeMap<String, String>,
    globs: BTreeSet<String>,
    /// The tokens of item-level macro invocations: any name in them may be declared there.
    macro_text: String,
    /// An item-level macro (`include!`, a crate's own macro) may declare any name here.
    opaque: bool,
    /// What may bring a trait into scope here — imports that may name one, `as _` imports,
    /// globs, declared traits, opaque macros — each with the name an import is known by, which
    /// a use as a bare type clears.
    traits: BTreeMap<String, Option<String>>,
    /// Names the module's items use as a bare type: `x: Value`, `-> Vec<Graph>`.
    types: BTreeSet<String>,
    /// Edition 2021 or later, where a trait never stands as a bare type.
    modern: bool,
    /// An import was taken for no trait from its name alone ([`Scope::reads_traits_by_name`]).
    judged_by_name: bool,
}

impl Scope {
    /// The scope of module `path` whose items are `items`.
    pub(super) fn of(path: Vec<String>, items: &[syn::Item]) -> Self {
        let mut scope = Self {
            path,
            ..Self::default()
        };
        let mut leaves = Vec::new();
        for item in items {
            scope.note(item, &mut leaves);
            item_types(item, &mut scope.types);
        }
        let first = leaves
            .iter()
            .filter_map(|leaf| {
                let alias = leaf.alias.clone()?;
                Some((alias, scope.normalize(&leaf.path, leaf.absolute, None)))
            })
            .collect::<BTreeMap<_, _>>();
        for leaf in &leaves {
            let target = scope.normalize(&leaf.path, leaf.absolute, Some(&first));
            if leaf.glob {
                scope.traits.insert(format!("use {target}::*"), None);
            } else if may_name_a_trait(leaf, &target) {
                scope
                    .traits
                    .insert(format!("use {target}"), leaf.alias.clone());
            } else {
                scope.judged_by_name |= guessed_no_trait(leaf, &target);
            }
            match &leaf.alias {
                _ if leaf.glob => {
                    scope.globs.insert(target);
                }
                Some(alias) => {
                    scope.imports.insert(alias.clone(), target);
                }
                None => {}
            }
        }
        if scope.opaque {
            let here = scope.path.join("::");
            scope.traits.insert(
                format!("whatever an item-level macro in {here} brings"),
                None,
            );
        }
        scope
    }

    /// The same scope, knowing whether its crate is edition 2021 or later.
    pub(super) const fn in_edition(mut self, modern: bool) -> Self {
        self.modern = modern;
        self
    }

    /// Whether an import here was taken for no trait from its name alone: a `lower_case` or
    /// `UPPER_CASE` name from outside the standard library is a module, a function or a
    /// constant by convention only. When neither of two modules has one, comparing what they
    /// bring into scope compares the traits exactly: each holds every import that may name one,
    /// every glob, every trait it declares, and every item-level macro.
    pub(super) const fn reads_traits_by_name(&self) -> bool {
        self.judged_by_name
    }

    /// What may bring a trait into scope here: an import its module uses as a bare type, in
    /// edition 2021 or later, names a type instead.
    fn possible_traits(&self) -> BTreeSet<&str> {
        self.traits
            .iter()
            .filter(|(_, name)| {
                !(self.modern && name.as_ref().is_some_and(|name| self.types.contains(name)))
            })
            .map(|(entry, _)| entry.as_str())
            .collect()
    }

    /// The first thing that may bring a trait into scope in one of the two modules but not the
    /// other, or `None` when both bring the same.
    fn trait_difference(&self, other: &Self) -> Option<String> {
        let (mine, theirs) = (self.possible_traits(), other.possible_traits());
        mine.symmetric_difference(&theirs)
            .next()
            .map(|entry| (*entry).to_owned())
    }

    fn note(&mut self, item: &syn::Item, leaves: &mut Vec<Leaf>) {
        let name = match item {
            syn::Item::Const(item) => Some(&item.ident),
            syn::Item::Enum(item) => Some(&item.ident),
            syn::Item::Fn(item) => Some(&item.sig.ident),
            syn::Item::Mod(item) => Some(&item.ident),
            syn::Item::Static(item) => Some(&item.ident),
            syn::Item::Struct(item) => Some(&item.ident),
            syn::Item::Trait(item) => {
                self.declare_trait(&item.ident);
                Some(&item.ident)
            }
            syn::Item::TraitAlias(item) => {
                self.declare_trait(&item.ident);
                Some(&item.ident)
            }
            syn::Item::Type(item) => Some(&item.ident),
            syn::Item::Union(item) => Some(&item.ident),
            syn::Item::Macro(item) => {
                if item.ident.is_none() {
                    self.macro_text.push_str(&item.mac.tokens.to_string());
                    self.macro_text.push(' ');
                    let declaring = item.mac.path.segments.last().is_some_and(|segment| {
                        DECLARING_MACROS.contains(&segment.ident.to_string().as_str())
                    });
                    self.opaque |= !declaring;
                }
                item.ident.as_ref()
            }
            syn::Item::ExternCrate(item) => {
                let alias = item
                    .rename
                    .as_ref()
                    .map_or(&item.ident, |(_, rename)| rename);
                leaves.push(Leaf {
                    alias: Some(alias.to_string()),
                    path: vec![item.ident.to_string()],
                    absolute: true,
                    glob: false,
                    extern_crate: true,
                });
                None
            }
            syn::Item::ForeignMod(block) => {
                for foreign in &block.items {
                    match foreign {
                        syn::ForeignItem::Fn(item) => {
                            self.declared.insert(item.sig.ident.to_string())
                        }
                        syn::ForeignItem::Static(item) => {
                            self.declared.insert(item.ident.to_string())
                        }
                        syn::ForeignItem::Type(item) => {
                            self.declared.insert(item.ident.to_string())
                        }
                        other => {
                            self.macro_text.push_str(&quote_tokens(other));
                            self.macro_text.push(' ');
                            self.opaque = true;
                            false
                        }
                    };
                }
                None
            }
            syn::Item::Use(item) => {
                use_leaves(
                    &item.tree,
                    &mut Vec::new(),
                    item.leading_colon.is_some(),
                    leaves,
                );
                None
            }
            syn::Item::Verbatim(tokens) => {
                self.macro_text.push_str(&tokens.to_string());
                self.macro_text.push(' ');
                self.opaque = true;
                None
            }
            _ => None,
        };
        if let Some(name) = name {
            self.declared.insert(name.to_string());
        }
    }

    fn declare_trait(&mut self, name: &syn::Ident) {
        let here = self.path.join("::");
        self.traits.insert(format!("trait {here}::{name}"), None);
    }

    fn normalize(
        &self,
        segments: &[String],
        absolute: bool,
        aliases: Option<&BTreeMap<String, String>>,
    ) -> String {
        if absolute {
            return format!("::{}", segments.join("::"));
        }
        let Some(first) = segments.first() else {
            return String::new();
        };
        match first.as_str() {
            "crate" => segments.join("::"),
            "self" => join(&self.path, &segments[1..]),
            "super" => {
                let mut base = self.path.clone();
                let mut rest = segments;
                while rest.first().map(String::as_str) == Some("super") {
                    if base.len() <= 1 {
                        return format!("an unresolved path {}", segments.join("::"));
                    }
                    base.pop();
                    rest = &rest[1..];
                }
                join(&base, rest)
            }
            name if self.declared.contains(name) => join(&self.path, segments),
            name => match aliases.and_then(|known| known.get(name)) {
                Some(target) => {
                    let mut text = target.clone();
                    for segment in &segments[1..] {
                        text.push_str("::");
                        text.push_str(segment);
                    }
                    text
                }
                None => format!("::{}", segments.join("::")),
            },
        }
    }

    /// Whether this module itself brings `name` into scope: declared, imported, or possibly
    /// declared by an item-level macro.
    pub(super) fn is_item(&self, name: &str) -> bool {
        self.declared.contains(name)
            || self.imports.contains_key(name)
            || self.opaque
            || contains_word(&self.macro_text, name)
    }

    /// What `name` resolves to in this module, as a comparable description.
    pub(super) fn meaning(&self, name: &str) -> String {
        if self.declared.contains(name) {
            return format!("{}::{name}", self.path.join("::"));
        }
        if let Some(path) = self.imports.get(name) {
            return path.clone();
        }
        if self.opaque {
            return format!(
                "an item an item-level macro (`include!` or one this plan cannot expand) may declare in {}",
                self.path.join("::")
            );
        }
        if contains_word(&self.macro_text, name) {
            return format!("an item a macro may declare in {}", self.path.join("::"));
        }
        if !self.globs.is_empty() {
            return format!(
                "whatever the glob import of {} brings",
                self.globs.iter().cloned().collect::<Vec<_>>().join(", ")
            );
        }
        "the prelude or an extern crate".to_owned()
    }

    /// The module path, `crate` first.
    pub(super) fn path(&self) -> &[String] {
        &self.path
    }
}

/// Collects the names an item uses as a bare type: in signatures, fields, `impl` self types,
/// aliases, constants, and typed `let`s at the top of function bodies. A generic parameter of
/// the item is not the module's name and is left out; inline modules are their own scope and
/// are skipped.
fn item_types(item: &syn::Item, names: &mut BTreeSet<String>) {
    let mut found = BTreeSet::new();
    let generics = match item {
        syn::Item::Fn(function) => {
            function_types(&function.sig, &function.block, &mut found);
            Some(&function.sig.generics)
        }
        syn::Item::Impl(block) => {
            type_names(&block.self_ty, &mut found);
            for inner in &block.items {
                match inner {
                    syn::ImplItem::Fn(function) => {
                        function_types(&function.sig, &function.block, &mut found);
                    }
                    syn::ImplItem::Const(constant) => type_names(&constant.ty, &mut found),
                    syn::ImplItem::Type(alias) => type_names(&alias.ty, &mut found),
                    _ => {}
                }
            }
            Some(&block.generics)
        }
        syn::Item::Struct(declaration) => {
            field_types(&declaration.fields, &mut found);
            Some(&declaration.generics)
        }
        syn::Item::Enum(declaration) => {
            for variant in &declaration.variants {
                field_types(&variant.fields, &mut found);
            }
            Some(&declaration.generics)
        }
        syn::Item::Type(alias) => {
            type_names(&alias.ty, &mut found);
            Some(&alias.generics)
        }
        syn::Item::Const(constant) => {
            type_names(&constant.ty, &mut found);
            None
        }
        syn::Item::Static(constant) => {
            type_names(&constant.ty, &mut found);
            None
        }
        _ => None,
    };
    if let Some(generics) = generics {
        forget_generics(generics, &mut found);
    }
    names.extend(found);
}

/// The types of a function's signature and its top-level typed `let`s, less its own generics.
fn function_types(signature: &syn::Signature, block: &syn::Block, names: &mut BTreeSet<String>) {
    let mut found = BTreeSet::new();
    for input in &signature.inputs {
        if let syn::FnArg::Typed(typed) = input {
            type_names(&typed.ty, &mut found);
        }
    }
    if let syn::ReturnType::Type(_, ty) = &signature.output {
        type_names(ty, &mut found);
    }
    block_types(block, &mut found);
    forget_generics(&signature.generics, &mut found);
    names.extend(found);
}

fn forget_generics(generics: &syn::Generics, names: &mut BTreeSet<String>) {
    for parameter in &generics.params {
        match parameter {
            syn::GenericParam::Type(item) => {
                names.remove(&item.ident.to_string());
            }
            syn::GenericParam::Const(item) => {
                names.remove(&item.ident.to_string());
            }
            syn::GenericParam::Lifetime(_) => {}
        }
    }
}

/// The types of a block's top-level typed `let`s, less any item the block declares itself;
/// nothing when the block imports names of its own.
fn block_types(block: &syn::Block, names: &mut BTreeSet<String>) {
    let mut found = BTreeSet::new();
    let mut local_items = Scope::default();
    let mut imports = Vec::new();
    for stmt in &block.stmts {
        match stmt {
            syn::Stmt::Local(local) => {
                if let syn::Pat::Type(typed) = &local.pat {
                    type_names(&typed.ty, &mut found);
                }
            }
            syn::Stmt::Item(item) => local_items.note(item, &mut imports),
            _ => {}
        }
    }
    if imports.is_empty() {
        found.retain(|name| !local_items.is_item(name));
        names.extend(found);
    }
}

fn field_types(fields: &syn::Fields, names: &mut BTreeSet<String>) {
    for field in fields {
        type_names(&field.ty, names);
    }
}

/// The single-segment paths a type spells as types, its generic arguments included. A trait
/// object (`dyn Trait`) or an `impl Trait` names traits, not types, and is skipped.
fn type_names(ty: &syn::Type, names: &mut BTreeSet<String>) {
    match ty {
        syn::Type::Path(path) if path.qself.is_none() => {
            if let [only] = path.path.segments.iter().collect::<Vec<_>>().as_slice() {
                names.insert(only.ident.to_string());
            }
            for segment in &path.path.segments {
                if let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments {
                    for argument in &arguments.args {
                        if let syn::GenericArgument::Type(inner) = argument {
                            type_names(inner, names);
                        }
                    }
                }
            }
        }
        syn::Type::Reference(inner) => type_names(&inner.elem, names),
        syn::Type::Slice(inner) => type_names(&inner.elem, names),
        syn::Type::Array(inner) => type_names(&inner.elem, names),
        syn::Type::Ptr(inner) => type_names(&inner.elem, names),
        syn::Type::Paren(inner) => type_names(&inner.elem, names),
        syn::Type::Group(inner) => type_names(&inner.elem, names),
        syn::Type::Tuple(tuple) => {
            for element in &tuple.elems {
                type_names(element, names);
            }
        }
        _ => {}
    }
}

/// Whether an import may bring a trait into scope: `as _`, or an `UpperCamelCase` name that is
/// not one of the standard library's well-known types. A lower-case name is a module, a
/// function or a macro; an upper-case one a constant.
fn may_name_a_trait(leaf: &Leaf, target: &str) -> bool {
    if leaf.alias.is_none() {
        return true;
    }
    let Some(name) = leaf.path.last() else {
        return false;
    };
    let camel =
        name.chars().next().is_some_and(char::is_uppercase) && name.chars().any(char::is_lowercase);
    let standard = ["::std::", "::core::", "::alloc::"]
        .iter()
        .any(|root| target.starts_with(root));
    camel && !(standard && STD_TYPES.contains(&name.as_str()))
}

/// Whether an import [`may_name_a_trait`] turned down was turned down by its name's case alone.
/// An `extern crate` names a crate, and the standard library has no trait whose name is not
/// `UpperCamelCase`, nor one among [`STD_TYPES`]: those are known, not guessed.
fn guessed_no_trait(leaf: &Leaf, target: &str) -> bool {
    let standard = ["::std::", "::core::", "::alloc::"]
        .iter()
        .any(|root| target.starts_with(root));
    !leaf.extern_crate && !standard
}

fn quote_tokens(item: &syn::ForeignItem) -> String {
    match item {
        syn::ForeignItem::Macro(item) => item.mac.tokens.to_string(),
        syn::ForeignItem::Verbatim(tokens) => tokens.to_string(),
        _ => String::new(),
    }
}

fn join(base: &[String], rest: &[String]) -> String {
    base.iter()
        .chain(rest.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("::")
}

/// One name a `use` item brings in.
struct Leaf {
    /// The name it is known by here; `None` for `as _` and globs.
    alias: Option<String>,
    path: Vec<String>,
    absolute: bool,
    glob: bool,
    /// From `extern crate`, which names a crate.
    extern_crate: bool,
}

fn use_leaves(tree: &syn::UseTree, prefix: &mut Vec<String>, absolute: bool, out: &mut Vec<Leaf>) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            use_leaves(&path.tree, prefix, absolute, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let (alias, path) = if name.ident == "self" {
                (prefix.last().cloned(), prefix.clone())
            } else {
                let mut path = prefix.clone();
                path.push(name.ident.to_string());
                (Some(name.ident.to_string()), path)
            };
            out.push(Leaf {
                alias,
                path,
                absolute,
                glob: false,
                extern_crate: false,
            });
        }
        syn::UseTree::Rename(rename) => {
            let mut path = prefix.clone();
            if rename.ident != "self" {
                path.push(rename.ident.to_string());
            }
            let alias = rename.rename.to_string();
            out.push(Leaf {
                alias: (alias != "_").then_some(alias),
                path,
                absolute,
                glob: false,
                extern_crate: false,
            });
        }
        syn::UseTree::Glob(_) => out.push(Leaf {
            alias: None,
            path: prefix.clone(),
            absolute,
            glob: true,
            extern_crate: false,
        }),
        syn::UseTree::Group(group) => {
            for item in &group.items {
                use_leaves(item, prefix, absolute, out);
            }
        }
    }
}

fn contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let mut from = 0_usize;
    while let Some(found) = text.get(from..).and_then(|rest| rest.find(word)) {
        let start = from + found;
        let end = start + word.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        let boundary =
            |character: Option<char>| character.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if boundary(before) && boundary(after) {
            return true;
        }
        from = end;
    }
    false
}

/// The words a text reads from its surroundings.
#[derive(Debug, Default, Clone)]
pub(super) struct Words {
    /// Identifiers in code that are not a field, a method, or a later path segment. Format
    /// string captures (`"{LIMIT}"`) count.
    pub free: BTreeSet<String>,
    /// Names the text binds itself: `let x`, `let mut x`, `fn x`, `for x`, and whatever the
    /// caller adds (parameters, generics).
    pub bound: BTreeSet<String>,
    /// Macros invoked as `name!`.
    pub macros: BTreeSet<String>,
    /// Macros invoked through a path, `log::info!`: the last segment.
    pub path_macros: BTreeSet<String>,
    /// Whether the text calls a method (`x.bump()`) or an associated function of a type
    /// (`Unit::new()`), which the traits in scope may resolve.
    pub methods: bool,
    /// Whether the text names its module relatively: `self::`, `super::`, or `Self`.
    pub relative: bool,
}

/// The free words of Rust `text`, read over its code: comments and string text are blank.
pub(super) fn words(path: &str, text: &str) -> Words {
    let code = crate::lexical::code_only(path, text)
        .chars()
        .collect::<Vec<_>>();
    let mut found = Words::default();
    let mut recent: [&str; 2] = ["", ""];
    let mut index = 0_usize;
    while index < code.len() {
        let character = code[index];
        if !(character.is_alphabetic() || character == '_') {
            if !character.is_whitespace() {
                recent = ["", ""];
            }
            index += 1;
            continue;
        }
        let start = index;
        while index < code.len() && (code[index].is_alphanumeric() || code[index] == '_') {
            index += 1;
        }
        let previous = start.checked_sub(1).map(|at| code[at]);
        if previous.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '#') {
            continue;
        }
        let word = code[start..index].iter().collect::<String>();
        let keyword = KEYWORDS.iter().find(|keyword| **keyword == word).copied();
        note_word(&mut found, &code, (start, index), &word, recent);
        recent = [recent[1], keyword.unwrap_or("")];
    }
    found
}

fn note_word(
    found: &mut Words,
    code: &[char],
    (start, end): (usize, usize),
    word: &str,
    recent: [&str; 2],
) {
    let before = significant_before(code, start);
    let after = significant_after(code, end);
    let call = after[0] == Some('(') || (after[0] == Some(':') && after[1] == Some(':'));
    if before[0] == Some('.') && before[1] != Some('.') {
        found.methods |= call;
        return;
    }
    if before[0] == Some(':') && before[1] == Some(':') {
        if after[0] == Some('!') && after[1] != Some('=') {
            found.path_macros.insert(word.to_owned());
        } else if after[0] == Some('(') {
            found.methods |= segment_before(code, start).is_none_or(|segment| {
                segment.starts_with(char::is_uppercase) || PRIMITIVES.contains(&segment.as_str())
            });
        }
        return;
    }
    let path_root = after[0] == Some(':') && after[1] == Some(':');
    match word {
        "self" | "super" => {
            found.relative |= path_root;
            return;
        }
        "Self" => {
            found.relative = true;
            return;
        }
        // `if !ready`, `return !done`: a keyword before `!` is not a macro call.
        _ if KEYWORDS.contains(&word) => return,
        _ => {}
    }
    if after[0] == Some('!') && after[1] != Some('=') {
        found.macros.insert(word.to_owned());
        return;
    }
    let binder = matches!(recent, [_, "let" | "fn" | "for"] | ["let", "mut"]);
    if binder {
        found.bound.insert(word.to_owned());
    } else {
        found.free.insert(word.to_owned());
    }
}

/// The path segment in front of the `::` that precedes `start`, or `None` when it is not a
/// plain identifier (`Vec::<u8>::new`, `<T as Trait>::f`).
fn segment_before(code: &[char], start: usize) -> Option<String> {
    let skip_space = |at: &mut usize| {
        while *at > 0 && code[*at - 1].is_whitespace() {
            *at -= 1;
        }
    };
    let mut at = start;
    skip_space(&mut at);
    at = at.checked_sub(2)?;
    if code.get(at..at + 2) != Some(&[':', ':'][..]) {
        return None;
    }
    skip_space(&mut at);
    let end = at;
    while at > 0 && (code[at - 1].is_alphanumeric() || code[at - 1] == '_') {
        at -= 1;
    }
    (at < end).then(|| code[at..end].iter().collect())
}

fn significant_before(code: &[char], start: usize) -> [Option<char>; 2] {
    let mut found = code[..start]
        .iter()
        .rev()
        .filter(|character| !character.is_whitespace());
    [found.next().copied(), found.next().copied()]
}

fn significant_after(code: &[char], end: usize) -> [Option<char>; 2] {
    let mut found = code[end..]
        .iter()
        .filter(|character| !character.is_whitespace());
    [found.next().copied(), found.next().copied()]
}

/// The first word of `words` that means one thing in `kept` and another in `other`, as a
/// reason; `own` (a function's own name) is skipped.
pub(super) fn disagreement(
    kept: &Scope,
    other: &Scope,
    words: &Words,
    own: &str,
) -> Option<String> {
    if let Some(name) = words
        .macros
        .iter()
        .chain(words.path_macros.iter())
        .find(|name| LOCATION_MACROS.contains(&name.as_str()))
    {
        return Some(format!(
            "macro `{name}!` expands to where each copy is compiled, so the copies differ"
        ));
    }
    if kept.path == other.path {
        return None;
    }
    if let Some(name) = words.path_macros.iter().next() {
        return Some(format!(
            "macro `{name}!` is invoked through a path and expands to code this plan cannot see, which may read its module (`module_path!`, `file!`)"
        ));
    }
    if words.methods
        && let Some(difference) = kept.trait_difference(other)
    {
        return Some(format!(
            "a method call may resolve through another trait: `{difference}` is in scope in only one of `{}` and `{}`",
            kept.path.join("::"),
            other.path.join("::")
        ));
    }
    if words.relative {
        return Some(
            "the text names its module relatively (`self::`, `super::` or `Self`), which differs between the modules"
                .to_owned(),
        );
    }
    for name in words.free.iter().chain(words.bound.iter()) {
        if name == own || PRIMITIVES.contains(&name.as_str()) {
            continue;
        }
        let (here, there) = (kept.meaning(name), other.meaning(name));
        if here == there
            || (words.bound.contains(name) && !kept.is_item(name) && !other.is_item(name))
        {
            continue;
        }
        return Some(format!(
            "`{name}` means {here} in `{}` but {there} in `{}`",
            kept.path.join("::"),
            other.path.join("::")
        ));
    }
    for name in &words.macros {
        let (here, there) = (kept.meaning(name), other.meaning(name));
        if here != there {
            return Some(format!(
                "macro `{name}!` means {here} in `{}` but {there} in `{}`",
                kept.path.join("::"),
                other.path.join("::")
            ));
        }
        if !STD_MACROS.contains(&name.as_str()) {
            let reason = if kept.is_item(name) {
                "expands to code this plan cannot see, which may read its module (`module_path!`, `file!`)"
            } else {
                "is found by textual scope, which differs between the modules"
            };
            return Some(format!("macro `{name}!` {reason}"));
        }
    }
    None
}

/// The parameter and generic names a function signature binds.
pub(super) fn signature_names(signature: &syn::Signature) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for input in &signature.inputs {
        if let syn::FnArg::Typed(typed) = input {
            pattern_names(&typed.pat, &mut names);
        }
    }
    for parameter in &signature.generics.params {
        match parameter {
            syn::GenericParam::Type(item) => {
                names.insert(item.ident.to_string());
            }
            syn::GenericParam::Const(item) => {
                names.insert(item.ident.to_string());
            }
            syn::GenericParam::Lifetime(_) => {}
        }
    }
    names
}

/// Every name a pattern binds.
pub(super) fn pattern_names(pattern: &syn::Pat, names: &mut BTreeSet<String>) {
    match pattern {
        syn::Pat::Ident(item) => {
            names.insert(item.ident.to_string());
            if let Some((_, inner)) = &item.subpat {
                pattern_names(inner, names);
            }
        }
        syn::Pat::Or(item) => {
            for case in &item.cases {
                pattern_names(case, names);
            }
        }
        syn::Pat::Type(item) => pattern_names(&item.pat, names),
        syn::Pat::Reference(item) => pattern_names(&item.pat, names),
        syn::Pat::Paren(item) => pattern_names(&item.pat, names),
        syn::Pat::Tuple(item) => {
            for element in &item.elems {
                pattern_names(element, names);
            }
        }
        syn::Pat::TupleStruct(item) => {
            for element in &item.elems {
                pattern_names(element, names);
            }
        }
        syn::Pat::Slice(item) => {
            for element in &item.elems {
                pattern_names(element, names);
            }
        }
        syn::Pat::Struct(item) => {
            for field in &item.fields {
                pattern_names(&field.pat, names);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{Scope, disagreement, words};

    fn scope(path: &str, source: &str) -> Scope {
        let parsed = syn::parse_file(source).expect("fixture parses");
        Scope::of(path.split("::").map(str::to_owned).collect(), &parsed.items)
    }

    #[test]
    fn only_an_import_turned_down_by_its_case_reads_traits_by_name() {
        let by_name = |source: &str| scope("crate::a", source).reads_traits_by_name();
        assert!(!by_name("fn f() {}\n"));
        assert!(!by_name(
            "use std::fmt;\nuse core::mem::swap;\nuse std::f64::consts::PI;\nuse std::collections::{HashMap, BTreeSet};\n"
        ));
        assert!(!by_name(
            "use crate::shapes::Shape;\nuse crate::prelude::*;\nuse crate::ext::Ext as _;\n"
        ));
        assert!(!by_name(
            "extern crate alloc;\nextern crate core as kernel;\n"
        ));
        assert!(by_name("use crate::util::helper;\n"));
        assert!(by_name("use super::LIMIT;\n"));
        assert!(by_name("use serde::de::{self, Visitor};\n"));
    }

    #[test]
    fn a_constant_declared_in_each_module_disagrees() {
        let text = "fn cap(x: u32) -> u32 {\n    x.min(LIMIT)\n}";
        let found = words("src/a.rs", text);
        assert!(found.free.contains("LIMIT"), "{found:?}");
        assert!(!found.free.contains("min"), "{found:?}");
        let alpha = scope("crate::alpha", "const LIMIT: u32 = 10;\n");
        let beta = scope("crate::beta", "const LIMIT: u32 = 99;\n");
        let reason = disagreement(&alpha, &beta, &found, "cap").expect("disagrees");
        assert!(reason.contains("LIMIT"), "{reason}");
    }

    #[test]
    fn the_same_import_in_both_modules_agrees() {
        let text = "fn cap(x: u32) -> u32 {\n    x.min(LIMIT)\n}";
        let found = words("src/a.rs", text);
        let alpha = scope("crate::fx::alpha", "use crate::fx::limits::LIMIT;\n");
        let beta = scope("crate::fx::beta", "use super::limits::LIMIT;\n");
        assert_eq!(disagreement(&alpha, &beta, &found, "cap"), None);
        let gamma = scope("crate::fx::gamma", "use crate::fx::alpha::LIMIT;\n");
        let declared = scope("crate::fx::alpha", "const LIMIT: u32 = 1;\n");
        assert_eq!(disagreement(&declared, &gamma, &found, "cap"), None);
    }

    #[test]
    fn a_format_capture_is_a_free_word_and_locals_are_bound() {
        let text = "fn say() -> String {\n    let plain = 1;\n    format!(\"{plain} {LIMIT}\")\n}";
        let found = words("src/a.rs", text);
        assert!(found.free.contains("LIMIT"), "{found:?}");
        assert!(found.bound.contains("plain"), "{found:?}");
        assert!(found.macros.contains("format"), "{found:?}");
    }

    #[test]
    fn relative_paths_and_textual_macros_disagree_across_modules() {
        let relative = words("src/a.rs", "fn f() -> u32 {\n    super::base()\n}");
        assert!(relative.relative);
        let custom = words("src/a.rs", "fn f() -> u32 {\n    my_macro!(1)\n}");
        let alpha = scope("crate::alpha", "");
        let beta = scope("crate::beta", "");
        assert!(disagreement(&alpha, &beta, &relative, "f").is_some());
        assert!(disagreement(&alpha, &beta, &custom, "f").is_some());
        let standard = words(
            "src/a.rs",
            "fn f(x: u32) -> u32 {\n    assert_eq!(x, 1);\n    x\n}",
        );
        assert_eq!(disagreement(&alpha, &beta, &standard, "f"), None);
    }

    #[test]
    fn a_keyword_before_a_negation_is_not_a_macro() {
        let found = words(
            "src/a.rs",
            "fn f(ready: bool) -> bool {\n    if !ready {\n        return !ready;\n    }\n    ready\n}",
        );
        assert!(found.macros.is_empty(), "{found:?}");
    }

    #[test]
    fn a_method_call_needs_the_same_traits_in_scope() {
        let call = words("src/a.rs", "fn grow(x: u32) -> u32 {\n    x.bump() + 1\n}");
        assert!(call.methods, "{call:?}");
        let plain = words("src/a.rs", "fn grow(x: u32) -> u32 {\n    x + 1\n}");
        assert!(!plain.methods, "{plain:?}");
        let double = scope("crate::alpha", "use crate::traits::Double;\n");
        let triple = scope("crate::beta", "use crate::traits::Triple as _;\n");
        let reason = disagreement(&double, &triple, &call, "grow").expect("disagrees");
        assert!(reason.contains("another trait"), "{reason}");
        assert_eq!(disagreement(&double, &triple, &plain, "grow"), None);
        let same = scope("crate::gamma", "use super::traits::Double;\n");
        assert_eq!(disagreement(&double, &same, &call, "grow"), None);
        let declared = scope(
            "crate::delta",
            "trait Double {\n    fn bump(self) -> u32;\n}\n",
        );
        let bare = scope("crate::epsilon", "");
        assert!(disagreement(&declared, &bare, &call, "grow").is_some());
    }

    #[test]
    fn an_import_used_as_a_bare_type_is_not_a_trait_in_a_modern_edition() {
        let call = words("src/a.rs", "fn grow(x: u32) -> u32 {\n    x.bump() + 1\n}");
        let typed =
            "use crate::shapes::Shape;\n\npub fn area(shape: &Shape) -> u32 {\n    shape.0\n}\n";
        let alpha = scope("crate::alpha", typed).in_edition(true);
        let beta = scope("crate::beta", "").in_edition(true);
        assert_eq!(disagreement(&alpha, &beta, &call, "grow"), None);
        let old = scope("crate::alpha", typed).in_edition(false);
        assert!(disagreement(&old, &beta, &call, "grow").is_some());
        let generic = "use crate::shapes::Shape;\n\npub fn area<Shape>(shape: Shape) -> Shape {\n    shape\n}\n";
        let shadowed = scope("crate::alpha", generic).in_edition(true);
        assert!(disagreement(&shadowed, &beta, &call, "grow").is_some());
        let standard = scope("crate::gamma", "use std::collections::HashMap;\n");
        assert_eq!(disagreement(&standard, &beta, &call, "grow"), None);
    }

    #[test]
    fn location_macros_and_unseen_macros_disagree() {
        let alpha = scope("crate::alpha", "");
        let beta = scope("crate::beta", "");
        for text in [
            "fn f() -> &'static str {\n    module_path!()\n}",
            "fn f() -> u32 {\n    line!()\n}",
            "fn f() -> &'static str {\n    include_str!(\"data.txt\")\n}",
        ] {
            let found = words("src/a.rs", text);
            assert!(disagreement(&alpha, &beta, &found, "f").is_some(), "{text}");
        }
        let path = words("src/a.rs", "fn f() {\n    log::info!(\"x\");\n}");
        assert!(path.path_macros.contains("info"), "{path:?}");
        assert!(disagreement(&alpha, &beta, &path, "f").is_some());
        let imported = words("src/a.rs", "fn f() {\n    info!(\"x\");\n}");
        let with_log = scope("crate::alpha", "use log::info;\n");
        let with_log_too = scope("crate::beta", "use log::info;\n");
        assert!(disagreement(&with_log, &with_log_too, &imported, "f").is_some());
    }

    #[test]
    fn an_item_level_include_may_declare_any_name() {
        let found = words("src/a.rs", "fn cap(x: u32) -> u32 {\n    x + LIMIT\n}");
        let alpha = scope("crate::alpha", "include!(\"alpha_consts.rs\");\n");
        let beta = scope("crate::beta", "include!(\"beta_consts.rs\");\n");
        let reason = disagreement(&alpha, &beta, &found, "cap").expect("disagrees");
        assert!(reason.contains("LIMIT"), "{reason}");
        let local = scope(
            "crate::gamma",
            "thread_local! {\n    static SEEN: u32 = 0;\n}\n",
        );
        let plain = scope("crate::delta", "");
        assert_eq!(disagreement(&local, &plain, &found, "cap"), None);
    }

    #[test]
    fn an_associated_function_of_a_type_counts_as_a_method_call() {
        let assoc = words("src/a.rs", "fn f() -> Unit {\n    Unit::new()\n}");
        assert!(assoc.methods, "{assoc:?}");
        let module = words("src/a.rs", "fn f() -> u32 {\n    crate::alpha::base()\n}");
        assert!(!module.methods, "{module:?}");
    }

    #[test]
    fn a_local_shadows_what_a_glob_could_bring() {
        let text = "fn f() -> u32 {\n    let width = 3;\n    width\n}";
        let found = words("src/a.rs", text);
        let alpha = scope("crate::alpha", "use crate::shapes::*;\n");
        let beta = scope("crate::beta", "");
        assert_eq!(disagreement(&alpha, &beta, &found, "f"), None);
        let typed = words("src/a.rs", "fn f() -> Width {\n    Width::default()\n}");
        assert!(disagreement(&alpha, &beta, &typed, "f").is_some());
    }
}
