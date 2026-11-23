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
//! Every answer leans to "different": a name an item-level macro may declare, a macro found by
//! textual scope, or a `self::` / `super::` path counts as a disagreement between two modules.

use crate::evidence::read_source;
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use weavatrix_rust::RepositoryState;

/// Macros every module sees the same way: the standard library's.
const STD_MACROS: [&str; 33] = [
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

/// The crate and module of `file`, or `None` when the layout does not say.
pub(super) fn file_module(state: &RepositoryState, file: &str) -> Option<FileModule> {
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
            return target(state, &package, part, &parts[index + 1..]);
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

fn target(state: &RepositoryState, package: &str, kind: &str, rest: &[&str]) -> Option<FileModule> {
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
        ("src", modules) => library_module(state, package, modules),
        (_, [name]) => Some(crate_root(package, &format!("{kind}:{name}"), file(name))),
        (_, [name, "main"]) => Some(crate_root(
            package,
            &format!("{kind}:{name}"),
            file(&format!("{name}/main")),
        )),
        _ => None,
    }
}

fn library_module(state: &RepositoryState, package: &str, modules: &[&str]) -> Option<FileModule> {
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
    let mut module = crate_root(package, krate, root);
    module
        .path
        .extend(modules.iter().map(|segment| (*segment).to_owned()));
    Some(module)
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

/// One module on the way to an item: its name, who may see it, and whether a `cfg` gates it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    name: String,
    reach: Reach,
    gated: bool,
}

/// An item's module: its crate and every module declaration from the crate root down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    pub krate: String,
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
    state: &RepositoryState,
    file: &str,
    parsed: &'a syn::File,
    offset: usize,
) -> Option<(Place, &'a [syn::Item])> {
    let module = file_module(state, file)?;
    let mut steps = file_steps(state, &module)?;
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
            steps,
        },
        items,
    ))
}

/// The module of a whole file, for an item appended at its end.
pub(super) fn file_place(state: &RepositoryState, file: &str) -> Option<Place> {
    let module = file_module(state, file)?;
    let steps = file_steps(state, &module)?;
    Some(Place {
        krate: module.krate,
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
        scope
    }

    fn note(&mut self, item: &syn::Item, leaves: &mut Vec<Leaf>) {
        let name = match item {
            syn::Item::Const(item) => Some(&item.ident),
            syn::Item::Enum(item) => Some(&item.ident),
            syn::Item::Fn(item) => Some(&item.sig.ident),
            syn::Item::Mod(item) => Some(&item.ident),
            syn::Item::Static(item) => Some(&item.ident),
            syn::Item::Struct(item) => Some(&item.ident),
            syn::Item::Trait(item) => Some(&item.ident),
            syn::Item::TraitAlias(item) => Some(&item.ident),
            syn::Item::Type(item) => Some(&item.ident),
            syn::Item::Union(item) => Some(&item.ident),
            syn::Item::Macro(item) => {
                if item.ident.is_none() {
                    self.macro_text.push_str(&item.mac.tokens.to_string());
                    self.macro_text.push(' ');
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
                None
            }
            _ => None,
        };
        if let Some(name) = name {
            self.declared.insert(name.to_string());
        }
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
            });
        }
        syn::UseTree::Glob(_) => out.push(Leaf {
            alias: None,
            path: prefix.clone(),
            absolute,
            glob: true,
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
    if before[0] == Some('.') && before[1] != Some('.') {
        return;
    }
    if before[0] == Some(':') && before[1] == Some(':') {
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
    if kept.path == other.path {
        return None;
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
        if !kept.is_item(name) && !STD_MACROS.contains(&name.as_str()) {
            return Some(format!(
                "macro `{name}!` is found by textual scope, which differs between the modules"
            ));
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

fn pattern_names(pattern: &syn::Pat, names: &mut BTreeSet<String>) {
    match pattern {
        syn::Pat::Ident(item) => {
            names.insert(item.ident.to_string());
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
