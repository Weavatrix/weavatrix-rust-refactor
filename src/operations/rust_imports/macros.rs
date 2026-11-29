//! The `macro_rules!` bodies a Rust file's macro invocations can expand to.
//!
//! A `macro_rules!` macro resolves the items its body names where it is invoked, so an import
//! whose name only a macro body writes is still used wherever that macro expands. Every
//! invocation is followed to its definitions anywhere in the repository: by the name it is
//! invoked under, by the original name of an import that renames it
//! (`use crate::macros::call_two as ct;`), and on through every macro those bodies invoke
//! (`outer!` expanding to `inner!`), until nothing new is reached. A bare name resolves through
//! the invoking file's imports, as rustc resolves a macro name an expansion writes.
//!
//! A standard prelude macro, one invoked through another crate's path (`serde_json::json!`), and
//! one imported from another crate (`use tracing::info;`, or a glob from one) are not read. Any
//! other macro with no `macro_rules!` definition found — a renamed re-export, a procedural macro
//! of the workspace, `#[macro_use] extern crate` — is unresolved: its expansion is unknown, and
//! the caller holds every binding it could reach.

use super::super::import_usage::has_extension;
use crate::lexical::{code_only, repository_occurrences};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{NodeKind, RepositoryState};

/// Prelude macros [`super::super::rust_scope::STD_MACROS`] does not list.
const PRELUDE_EXTRA: [&str; 3] = ["unimplemented", "unreachable", "is_x86_feature_detected"];

/// Words that can stand before a `!` without naming a macro: `if !(a)`, `return !(b)`.
const KEYWORDS: [&str; 24] = [
    "as", "async", "await", "box", "break", "const", "continue", "dyn", "else", "for", "if",
    "impl", "in", "let", "loop", "match", "move", "mut", "ref", "return", "static", "unsafe",
    "where", "while",
];

/// A macro invocation: `name!`, and the first segment of the path it is invoked through, if any
/// (`crate`, `$crate`, a crate name, `::` for a path with a leading `::`).
#[derive(Clone)]
struct Invocation {
    name: String,
    root: Option<String>,
}

/// One name a `use` item binds, as macro resolution reads it.
#[derive(Clone)]
pub(super) struct Imported {
    /// The name the scope sees.
    pub(super) local: String,
    /// The name it has where it is defined: the segment before `as`.
    pub(super) original: String,
    /// The first segment of its path: `crate`, `self`, `super`, a crate or module name, or `::`.
    pub(super) head: String,
    pub(super) glob: bool,
}

/// A file whose macro invocations may expand to its bindings.
pub(super) struct Caller {
    invocations: Vec<Invocation>,
    imports: Vec<Imported>,
}

impl Caller {
    pub(super) fn new(path: &str, source: &str, imports: &[Imported]) -> Self {
        Self {
            invocations: invocations(&code_only(path, source)),
            imports: imports.to_vec(),
        }
    }

    /// Whether it invokes anything but a standard prelude macro.
    pub(super) fn invokes_any(&self) -> bool {
        self.invocations
            .iter()
            .any(|invocation| invocation.root.is_some() || !prelude(&invocation.name))
    }
}

/// Every `macro_rules!` definition of the repository, read once per call.
pub(super) struct Definitions {
    bodies: BTreeMap<String, Vec<String>>,
    /// The names a path can reach a module of the repository by: every Rust file's stem and
    /// directory.
    modules: BTreeSet<String>,
    /// A Rust file that exists could not be read.
    unread: bool,
}

impl Definitions {
    pub(super) fn read(state: &RepositoryState) -> Self {
        let (found, mut unreadable) = repository_occurrences(state, "macro_rules");
        // A file the graph still lists but that is gone from disk holds no definition.
        unreadable.retain(|file| state.root().join(file).exists());
        let mut unread = unreadable.iter().any(|file| has_extension(file, "rs"));
        let mut codes = BTreeMap::<String, Option<String>>::new();
        let mut bodies = BTreeMap::<String, Vec<String>>::new();
        for occurrence in found {
            if !occurrence.occurrence.context.is_code() {
                continue;
            }
            let code = codes.entry(occurrence.file.clone()).or_insert_with(|| {
                crate::evidence::read_source(state.root(), &occurrence.file)
                    .map(|text| code_only(&occurrence.file, &text))
            });
            let Some(code) = code.as_deref() else {
                unread = true;
                continue;
            };
            if let Some((name, start, end)) = definition(code, occurrence.occurrence.end)
                && let Some(body) = code.get(start..end)
            {
                bodies.entry(name).or_default().push(body.to_owned());
            }
        }
        Self {
            bodies,
            modules: modules(state),
            unread,
        }
    }

    /// Whether a path rooted at `root` leaves the repository: a leading `::`, the standard
    /// library, or a name no module of the repository has.
    fn external(&self, root: &str) -> bool {
        match root {
            "crate" | "self" | "super" | "$crate" => false,
            "::" | "std" | "core" | "alloc" => true,
            other => !self.modules.contains(other),
        }
    }
}

/// What a caller's invocations can expand to.
#[derive(Default)]
pub(super) struct Expansion {
    bodies: Vec<String>,
    /// A macro reached has no definition found and is not another crate's.
    unresolved: bool,
    /// And a Rust file of the repository could not be read, where it may be defined.
    unread: bool,
}

impl Expansion {
    /// Whether a body reached writes `name` as a whole word.
    pub(super) fn names(&self, name: &str) -> bool {
        self.bodies.iter().any(|body| names_word(body, name))
    }

    pub(super) fn unresolved(&self) -> bool {
        self.unresolved
    }

    pub(super) fn unread(&self) -> bool {
        self.unread
    }

    pub(super) fn merge(&mut self, other: Self) {
        self.bodies.extend(other.bodies);
        self.unresolved |= other.unresolved;
        self.unread |= other.unread;
    }
}

/// Follows every invocation of `caller` to the bodies it can expand to, through aliases and
/// through the macros those bodies invoke.
pub(super) fn expand(definitions: &Definitions, caller: &Caller) -> Expansion {
    let external_glob = caller
        .imports
        .iter()
        .any(|import| import.glob && definitions.external(&import.head));
    let mut expansion = Expansion::default();
    let mut pending = caller.invocations.clone();
    let mut read = BTreeSet::new();
    while let Some(invocation) = pending.pop() {
        let Some(names) = candidates(definitions, caller, &invocation) else {
            continue;
        };
        let mut found = false;
        for name in names {
            let Some(bodies) = definitions.bodies.get(&name) else {
                continue;
            };
            found = true;
            if !read.insert(name) {
                continue;
            }
            for body in bodies {
                pending.extend(invocations(body));
                expansion.bodies.push(body.clone());
            }
        }
        // A bare name another crate's glob import may provide is that crate's macro.
        let glob_provided = invocation.root.is_none() && external_glob;
        if !(found || glob_provided) {
            expansion.unresolved = true;
        }
    }
    expansion.unread = expansion.unresolved && definitions.unread;
    expansion
}

/// The definition names an invocation can reach, or `None` when it needs no reading: a prelude
/// macro, or one another crate provides.
fn candidates(
    definitions: &Definitions,
    caller: &Caller,
    invocation: &Invocation,
) -> Option<Vec<String>> {
    if let Some(root) = &invocation.root {
        return (!definitions.external(root)).then(|| vec![invocation.name.clone()]);
    }
    let imports = caller
        .imports
        .iter()
        .filter(|import| !import.glob && import.local == invocation.name)
        .collect::<Vec<_>>();
    if imports
        .iter()
        .any(|import| definitions.external(&import.head))
    {
        return None;
    }
    if imports.is_empty() && prelude(&invocation.name) {
        return None;
    }
    let mut names = vec![invocation.name.clone()];
    names.extend(imports.iter().map(|import| import.original.clone()));
    Some(names)
}

fn prelude(name: &str) -> bool {
    super::super::rust_scope::STD_MACROS.contains(&name) || PRELUDE_EXTRA.contains(&name)
}

/// The names a path can reach a module of the repository by.
fn modules(state: &RepositoryState) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for node in state.graph().nodes() {
        if node.kind != NodeKind::File {
            continue;
        }
        let label = node.label.replace('\\', "/");
        if !has_extension(&label, "rs") {
            continue;
        }
        let mut parts = label.split('/').collect::<Vec<_>>();
        if let Some(file) = parts.pop() {
            names.insert(file.trim_end_matches(".rs").to_owned());
        }
        names.extend(parts.into_iter().map(ToOwned::to_owned));
    }
    names
}

/// The macros `code` (comments and strings blanked) invokes as `name!(`, `name![` or `name!{`,
/// with the root of the path each is invoked through. `macro_rules` itself, a keyword before a
/// `!` (`if !(a)`) and a `macro_rules!` metavariable (`$m!()`) are none of them.
fn invocations(code: &str) -> Vec<Invocation> {
    let bytes = code.as_bytes();
    let identifier = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut found = Vec::new();
    let mut at = 0_usize;
    while at < bytes.len() {
        if !identifier(bytes[at]) || (at > 0 && identifier(bytes[at - 1])) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && identifier(bytes[at]) {
            at += 1;
        }
        let word = code.get(start..at).unwrap_or_default();
        let after = code.get(at..).unwrap_or_default().trim_start();
        let Some(rest) = after.strip_prefix('!') else {
            continue;
        };
        let invoked = rest.trim_start().starts_with(['(', '[', '{'])
            && word != "macro_rules"
            && !KEYWORDS.contains(&word)
            && !word.starts_with(|character: char| character.is_ascii_digit())
            && !(start > 0 && bytes[start - 1] == b'$');
        if invoked {
            found.push(Invocation {
                name: word.to_owned(),
                root: path_root(code, start),
            });
        }
    }
    found
}

/// The first segment of the path that ends at `start` with `::`, or `None` for a bare name.
fn path_root(code: &str, start: usize) -> Option<String> {
    let part =
        |character: char| character.is_alphanumeric() || character == '_' || character == '$';
    let mut head = code.get(..start)?;
    let mut root = None;
    loop {
        let Some(before) = head.trim_end().strip_suffix("::") else {
            return root;
        };
        let trimmed = before.trim_end();
        let segment_start = trimmed
            .char_indices()
            .rev()
            .take_while(|(_, character)| part(*character))
            .last()
            .map_or(trimmed.len(), |(index, _)| index);
        let segment = &trimmed[segment_start..];
        if segment.is_empty() {
            return Some("::".to_owned());
        }
        root = Some(segment.to_owned());
        head = &trimmed[..segment_start];
    }
}

/// The name and body byte range of the `macro_rules!` definition whose keyword ends at `after`
/// in `code` (comments and strings blanked): `macro_rules! name { ... }`, with `(...)` or `[...]`
/// as well.
fn definition(code: &str, after: usize) -> Option<(String, usize, usize)> {
    let rest = code.get(after..)?.trim_start();
    let rest = rest.strip_prefix('!')?.trim_start();
    let name_len = rest
        .find(|character: char| !(character.is_alphanumeric() || character == '_'))
        .unwrap_or(rest.len());
    let name = rest.get(..name_len).filter(|name| !name.is_empty())?;
    let body = rest.get(name_len..)?.trim_start();
    let open = code.len() - body.len();
    let mut depth = 0_u32;
    for (offset, character) in body.char_indices() {
        match character {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some((name.to_owned(), open, open + offset + 1));
                }
            }
            _ if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// Whether `name` occurs in `text` as a whole word.
fn names_word(text: &str, name: &str) -> bool {
    let identifier = |character: char| character.is_alphanumeric() || character == '_';
    text.match_indices(name).any(|(at, _)| {
        let before = text.get(..at).and_then(|head| head.chars().next_back());
        let after = text
            .get(at + name.len()..)
            .and_then(|tail| tail.chars().next());
        !before.is_some_and(identifier) && !after.is_some_and(identifier)
    })
}

#[cfg(test)]
mod tests {
    use super::{invocations, path_root};

    fn named(code: &str) -> Vec<(String, Option<String>)> {
        invocations(code)
            .into_iter()
            .map(|invocation| (invocation.name, invocation.root))
            .collect()
    }

    #[test]
    fn invocations_carry_the_root_of_their_path() {
        let code = "fn f() { a!(); crate::b!(); $crate::m::c![]; ::x::d!{} if !(y) {} $m!(); macro_rules! e {} }";
        assert_eq!(
            named(code),
            vec![
                ("a".to_owned(), None),
                ("b".to_owned(), Some("crate".to_owned())),
                ("c".to_owned(), Some("$crate".to_owned())),
                ("d".to_owned(), Some("::".to_owned())),
            ]
        );
    }

    #[test]
    fn a_bang_that_is_no_invocation_is_skipped() {
        assert!(named("let a = b != c; impl !Send for X {} fn g() -> ! { loop {} }").is_empty());
        assert_eq!(path_root("a :: b", 5), Some("a".to_owned()));
        assert_eq!(path_root("x", 0), None);
    }
}
