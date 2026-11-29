//! Where a Rust file sits in its crate's module tree, and from where its module can be named.
//!
//! A move is only as good as the paths it writes. `use crate::a::b::helper` compiles only when
//! `b` is declared (`mod b;`) in `a`, and only from modules its declaration's visibility reaches;
//! a file nobody declares is not a module at all. Every path a move writes is checked against the
//! declarations actually in the parent files, and a chain that cannot be read — an inline module,
//! a `#[path]` attribute, a missing parent — is refused rather than guessed.

use super::rust_items::{self, Cfg, Item, Kind, RustFile, Vis};
use std::collections::BTreeMap;
use weavatrix_rust::RepositoryState;

/// How a module's parent declares it.
#[derive(Debug, Clone)]
pub(super) struct ModDecl {
    /// The module (below the crate root) within which this module can be named.
    pub(super) scope: Vec<String>,
    pub(super) public: bool,
    pub(super) cfg: bool,
}

/// A module, with the declaration of each segment of its path.
#[derive(Debug, Clone)]
pub(super) struct Module {
    pub(super) path: Vec<String>,
    pub(super) decls: Vec<ModDecl>,
}

impl Module {
    /// Whether code in module `user` can name this module.
    pub(super) fn reachable_from(&self, user: &[String]) -> bool {
        self.decls.iter().all(|decl| user.starts_with(&decl.scope))
    }

    /// Whether every segment is `pub mod`, so the module is part of the crate's public API.
    pub(super) fn public(&self) -> bool {
        self.decls.iter().all(|decl| decl.public)
    }

    /// `crate::a::b`, or `crate` for the root.
    pub(super) fn rust_path(&self) -> String {
        rust_path(&self.path)
    }

    /// The first segment (its path length) declared under `#[cfg]`, if any.
    pub(super) fn cfg_gated(&self) -> Option<usize> {
        self.decls
            .iter()
            .position(|decl| decl.cfg)
            .map(|index| index + 1)
    }
}

/// `crate` followed by `segments`.
pub(super) fn rust_path(segments: &[String]) -> String {
    if segments.is_empty() {
        "crate".to_owned()
    } else {
        format!("crate::{}", segments.join("::"))
    }
}

/// The files of one move, each read and parsed at most once.
pub(super) struct Files<'a> {
    state: &'a RepositoryState,
    texts: BTreeMap<String, Option<String>>,
    parsed: BTreeMap<String, Option<RustFile>>,
}

impl<'a> Files<'a> {
    pub(super) fn new(state: &'a RepositoryState) -> Self {
        Self {
            state,
            texts: BTreeMap::new(),
            parsed: BTreeMap::new(),
        }
    }

    /// The file's text, or `None` when it is missing, too large or not UTF-8.
    pub(super) fn text(&mut self, file: &str) -> Option<String> {
        self.texts
            .entry(file.to_owned())
            .or_insert_with(|| crate::evidence::read_source(self.state.root(), file))
            .clone()
    }

    /// The file's items, or `None` when it cannot be read or does not parse.
    pub(super) fn parsed(&mut self, file: &str) -> Option<RustFile> {
        if let Some(found) = self.parsed.get(file) {
            return found.clone();
        }
        let parsed = self.text(file).and_then(|text| rust_items::parse(&text));
        self.parsed.insert(file.to_owned(), parsed.clone());
        parsed
    }

    pub(super) fn is_file(&self, file: &str) -> bool {
        self.state.root().join(file).is_file()
    }
}

/// The crate directory prefix (`""` or `crates/x/`) and the module path of a file under `src/`.
///
/// `src/lib.rs` and `src/main.rs` are the root. `src/bin/`, `tests/`, `examples/` and
/// `build.rs` are crate roots of their own, which a move between modules does not cover.
pub(super) fn locate(file: &str) -> Option<(String, Vec<String>)> {
    let (prefix, rest) = if let Some(rest) = file.strip_prefix("src/") {
        ("", rest)
    } else {
        let index = file.find("/src/")?;
        (file.get(..=index)?, file.get(index + 5..)?)
    };
    if rest.starts_with("bin/") {
        return None;
    }
    let stem = rest.strip_suffix(".rs")?;
    if stem == "lib" || stem == "main" {
        return Some((prefix.to_owned(), Vec::new()));
    }
    let stem = stem.strip_suffix("/mod").unwrap_or(stem);
    let segments = stem.split('/').map(str::to_owned).collect::<Vec<_>>();
    segments
        .iter()
        .all(|segment| is_module_name(segment))
        .then(|| (prefix.to_owned(), segments))
}

/// Whether `name` can be a module name: an identifier that is not a keyword.
pub(super) fn is_module_name(name: &str) -> bool {
    let mut characters = name.chars();
    let starts = characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic());
    starts
        && name != "_"
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
        && !KEYWORDS.contains(&name)
}

/// Whether `word` is a Rust keyword (strict, reserved or weak-but-reserved in edition 2024).
pub(super) fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

const KEYWORDS: [&str; 52] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try", "gen",
];

/// The file a module lives in: `a/b.rs` or `a/b/mod.rs`, never both.
pub(super) fn module_file(
    files: &Files<'_>,
    prefix: &str,
    root: &str,
    path: &[String],
) -> Option<String> {
    if path.is_empty() {
        return Some(root.to_owned());
    }
    let joined = path.join("/");
    let flat = format!("{prefix}src/{joined}.rs");
    let nested = format!("{prefix}src/{joined}/mod.rs");
    match (files.is_file(&flat), files.is_file(&nested)) {
        (true, false) => Some(flat),
        (false, true) => Some(nested),
        _ => None,
    }
}

/// Where module `path` is written: the file, and the inline modules inside it that lead to the
/// module (`src/b.rs` and `[inner]` for `crate::b::inner` declared as `mod inner { .. }`).
pub(super) fn module_scope(
    files: &mut Files<'_>,
    prefix: &str,
    root: &str,
    path: &[String],
) -> Option<(String, Vec<String>)> {
    for depth in (0..=path.len()).rev() {
        let (outer, inline) = (path.get(..depth)?, path.get(depth..)?);
        let Some(file) = module_file(files, prefix, root, outer) else {
            continue;
        };
        if inline.is_empty() {
            return Some((file, Vec::new()));
        }
        return files
            .parsed(&file)?
            .has_inline(inline)
            .then(|| (file, inline.to_vec()));
    }
    None
}

/// The crate roots that exist for `prefix`, library first.
pub(super) fn roots(files: &Files<'_>, prefix: &str) -> Vec<String> {
    ["lib.rs", "main.rs"]
        .iter()
        .map(|root| format!("{prefix}src/{root}"))
        .filter(|root| files.is_file(root))
        .collect()
}

/// How each segment of `path` is declared, starting from `root`.
///
/// # Errors
///
/// Names the segment whose declaration could not be read.
pub(super) fn module(
    files: &mut Files<'_>,
    prefix: &str,
    root: &str,
    path: &[String],
) -> Result<Module, String> {
    let mut decls = Vec::with_capacity(path.len());
    for (index, segment) in path.iter().enumerate() {
        let parent = path.get(..index).unwrap_or_default();
        let declared = declaration(files, prefix, root, parent, segment)?;
        let scope = declared
            .vis
            .scope(parent)
            .ok_or_else(|| format!("the visibility of `mod {segment}` cannot be read"))?;
        decls.push(ModDecl {
            scope,
            public: declared.vis == Vis::Public,
            cfg: declared.cfg != Cfg::Always,
        });
    }
    Ok(Module {
        path: path.to_vec(),
        decls,
    })
}

/// The `mod segment;` item in the file of module `parent`.
fn declaration(
    files: &mut Files<'_>,
    prefix: &str,
    root: &str,
    parent: &[String],
    segment: &str,
) -> Result<Item, String> {
    let parent_file = module_file(files, prefix, root, parent).ok_or_else(|| {
        format!(
            "the file of module {} cannot be identified",
            rust_path(parent)
        )
    })?;
    let parsed = files
        .parsed(&parent_file)
        .ok_or_else(|| format!("{parent_file} cannot be read or does not parse"))?;
    let declared = parsed
        .items
        .into_iter()
        .find(|item| item.kind == Kind::Mod && item.name.as_deref() == Some(segment))
        .ok_or_else(|| format!("{parent_file} declares no `mod {segment};`"))?;
    if declared.inline {
        return Err(format!(
            "`mod {segment}` in {parent_file} is an inline module, not a file"
        ));
    }
    if declared.path_attr {
        return Err(format!(
            "`mod {segment}` in {parent_file} has a #[path] attribute"
        ));
    }
    Ok(declared)
}

/// The top-level item named `name` in module `path`, when its file reads and parses.
pub(super) fn item_in(
    files: &mut Files<'_>,
    prefix: &str,
    root: &str,
    path: &[String],
    name: &str,
) -> Option<Item> {
    let file = module_file(files, prefix, root, path)?;
    files.parsed(&file)?.items.into_iter().find(|item| {
        item.name.as_deref() == Some(name) && !matches!(item.kind, Kind::Use | Kind::Impl)
    })
}

/// The absolute module path a `use` path names, from module `module`.
///
/// `crate::`, `self::` and `super::` resolve directly. A path that starts with a plain name is
/// relative only when `local` says that name is declared in `module`; otherwise it names an
/// external crate and `None` is returned.
pub(super) fn absolute(
    module: &[String],
    path: &[String],
    local: &dyn Fn(&str) -> bool,
) -> Option<Vec<String>> {
    let mut resolved = module.to_vec();
    let mut parts = path.iter().peekable();
    match parts.peek().map(|first| first.as_str()) {
        Some("crate") => {
            resolved.clear();
            parts.next();
        }
        Some("self") => {
            parts.next();
        }
        Some("super") => {
            while parts.peek().is_some_and(|part| *part == "super") {
                resolved.pop()?;
                parts.next();
            }
        }
        Some(first) if local(first) => {}
        Some(_) => return None,
        None => {}
    }
    resolved.extend(parts.cloned());
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::{absolute, is_module_name, locate};

    fn strings(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn files_under_src_map_to_module_paths() {
        assert_eq!(locate("src/lib.rs"), Some((String::new(), Vec::new())));
        assert_eq!(
            locate("src/operations/apply.rs"),
            Some((String::new(), strings(&["operations", "apply"])))
        );
        assert_eq!(
            locate("src/operations/mod.rs"),
            Some((String::new(), strings(&["operations"])))
        );
        assert_eq!(
            locate("crates/x/src/a.rs"),
            Some(("crates/x/".to_owned(), strings(&["a"])))
        );
        assert_eq!(locate("src/bin/tool.rs"), None);
        assert_eq!(locate("tests/move_symbol.rs"), None);
        assert_eq!(locate("src/my-file.rs"), None);
    }

    #[test]
    fn keywords_are_not_module_names() {
        assert!(is_module_name("positions"));
        assert!(!is_module_name("type"));
        assert!(!is_module_name("9lives"));
    }

    #[test]
    fn use_paths_resolve_relative_to_their_module() {
        let module = strings(&["a", "b"]);
        let none = |_: &str| false;
        assert_eq!(
            absolute(&module, &strings(&["crate", "x"]), &none),
            Some(strings(&["x"]))
        );
        assert_eq!(
            absolute(&module, &strings(&["super", "y"]), &none),
            Some(strings(&["a", "y"]))
        );
        assert_eq!(absolute(&module, &strings(&["std", "fmt"]), &none), None);
        assert_eq!(
            absolute(&module, &strings(&["child", "z"]), &|name| name == "child"),
            Some(strings(&["a", "b", "child", "z"]))
        );
    }
}
