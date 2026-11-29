//! The repository's `macro_rules!` macros, and the names their expansions resolve where they are
//! invoked.
//!
//! Hygiene covers local variables, not items: `gamma()` in a macro's transcriber resolves in the
//! scope that invokes the macro. A file that imports `gamma` only for a macro defined elsewhere
//! has no `gamma` of its own and still needs the import; removing it breaks the build with
//! E0425 in the macro's file.
//!
//! Every indexed Rust file that spells `macro_rules` is lexed once. Each definition's
//! transcribers give the identifiers they spell that resolve where the macro is invoked, and the
//! macros they invoke; what a macro can expand to is closed over those invocations. Such an
//! identifier is one spelled unqualified (not after `.` or `$`, nor after a `::` of a path rooted
//! elsewhere), the first segment after a leading `self::` or `super::` chain (`self::gamma()`,
//! `super::gamma()`), or an implicit capture in a string literal (`format!("{LIMIT}")`). Only
//! `$crate::`, `crate::` and `::`-rooted paths, and the later segments of any path, are
//! qualified; a matcher's tokens are matched, never resolved.
//!
//! An invocation is followed to its definitions by the name it is invoked under, by the name an
//! import of the invoking file renames (`use crate::macros::call_two as ct;`), and through every
//! `name as alias` spelled in an indexed Rust file (a re-export under another name). A bare
//! invocation inside the textual scope of a `macro_rules!` the invoking file defines is that
//! macro, whose names already count in the file.
//!
//! A macro of the standard library, or one another crate provides — invoked through another
//! crate's path (`serde_json::json!`), imported from one (`use tracing::info;`) or reachable
//! through another crate's glob — is not read. Unless the standard library provides it, it may
//! still be a repository macro re-exported under a name this scan does not see, so it keeps what
//! any repository macro expands to. Any other macro with no definition found — a procedural
//! macro of the workspace, `#[macro_use] extern crate`, a definition another macro generates — is
//! unknown: its expansion could name anything, and the caller holds every binding. So does a
//! macro whose expansion invokes an unknown one.
//!
//! Every answer is an over-approximation on purpose: a local `let` in a transcriber counts like
//! an item, and an invocation anywhere in a file counts for an import of any scope in it, which
//! can only keep an import, never remove one.

use crate::lexical::{code_only, on_fresh_thread, rust_string_fields};
use proc_macro2::{Spacing, TokenStream, TokenTree};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use weavatrix_rust::{NodeKind, RepositoryState};

/// The standard library's macros: one of these, reached through `std`, `core` or `alloc` or an
/// import from them, is never a crate macro.
const STD_MACROS: [&str; 45] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "assert_matches",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "debug_assert_matches",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "include",
    "include_bytes",
    "include_str",
    "is_x86_feature_detected",
    "line",
    "macro_rules",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "print",
    "println",
    "stringify",
    "thread_local",
    "todo",
    "try",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
    "addr_of",
    "addr_of_mut",
    "offset_of",
    "pin",
    "ready",
];

/// Prelude macros [`super::super::rust_scope::STD_MACROS`] does not list: a bare name a file
/// does not import is one of these, or the standard prelude's, without being read.
const PRELUDE_EXTRA: [&str; 4] = [
    "unimplemented",
    "unreachable",
    "is_x86_feature_detected",
    "macro_rules",
];

/// Rust's keywords, strict and reserved: `if !(a)` or `return !(x)` invokes no macro. `try`
/// (a macro in edition 2015) and `gen` (a keyword only since edition 2024) are left out.
const KEYWORDS: [&str; 49] = [
    "Self", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
    "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "type", "typeof", "unsafe",
    "unsized", "use", "virtual", "where", "while",
];

/// A macro invocation in a file's code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Invocation {
    /// Where the last segment of its path starts.
    pub(super) at: usize,
    /// The last segment of its path.
    pub(super) name: String,
    /// The first segment of the path it is invoked through (`crate`, `$crate`, a crate or module
    /// name, `::` for a path with a leading `::`); `None` for a bare name.
    root: Option<String>,
    /// The file defines a `macro_rules!` macro of this name, which this invocation may be: a
    /// path invocation, or a bare one outside that definition's textual scope.
    local: bool,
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

/// One `macro_rules!` definition.
pub(super) struct Definition {
    pub(super) name: String,
    pub(super) file: String,
    /// Identifiers its transcribers spell unqualified.
    names: BTreeSet<String>,
    /// Macros its transcribers invoke: the last segment of each path, with the path's first
    /// segment when it has more than one.
    invokes: BTreeSet<(String, Option<String>)>,
}

/// Every `macro_rules!` macro the repository defines.
pub(super) struct Macros {
    definitions: Vec<Definition>,
    /// Every name a macro can be invoked by, its own or an alias, with the definitions it may be.
    by_name: BTreeMap<String, BTreeSet<usize>>,
    /// The identifiers each definition's expansion spells unqualified, through the macros it
    /// invokes.
    reach: Vec<BTreeSet<String>>,
    /// The invocations each definition's expansion makes, through the macros it invokes, that
    /// no definition answers to.
    loose: Vec<BTreeSet<(String, Option<String>)>>,
    /// The names a path can reach a module of the repository by: every Rust file's stem and
    /// directory.
    modules: BTreeSet<String>,
    /// A Rust file that exists could not be read, or one that spells `macro_rules` could not be
    /// lexed: a definition there is unknown.
    unread: bool,
}

/// Why a binding is kept for a macro invocation.
pub(super) enum Hold<'a> {
    /// A definition the invocation may be expands to the name.
    Expands {
        definition: &'a Definition,
        /// The name the file invokes it by.
        invoked: String,
        /// `false` when the invocation is another crate's macro, which this definition is only
        /// if it is re-exported under a name this scan does not see.
        resolved: bool,
    },
    /// The invocation, or a macro its expansion invokes, is unknown: not the standard
    /// library's, not another crate's, and with no definition found. It holds every binding.
    Unknown {
        invoked: String,
        /// The macro with no definition: `invoked` itself, or one its expansion invokes.
        missing: String,
        /// And a Rust file of the repository could not be read, where it may be defined.
        unread: bool,
    },
}

/// What an invocation no definition answers to is.
#[derive(PartialEq, Eq)]
enum Unfound {
    /// The standard library's, or the invoking file's own macro: nothing to read.
    Known,
    /// Another crate's: not read, but it may re-export a repository macro.
    OtherCrate,
    /// Neither: its expansion is unknown.
    Unknown,
}

impl Macros {
    /// Reads every indexed Rust file.
    pub(super) fn read(state: &RepositoryState) -> Self {
        let mut files = state
            .graph()
            .nodes()
            .iter()
            .filter(|node| node.kind == NodeKind::File)
            .map(|node| node.label.replace('\\', "/"))
            .filter(|label| super::has_extension(label, "rs"))
            .collect::<Vec<_>>();
        files.sort_unstable();
        files.dedup();
        let mut definitions = Vec::new();
        let mut renames = Vec::new();
        let mut unread = false;
        for file in &files {
            let Some(source) = crate::evidence::read_source(state.root(), file) else {
                // A file the graph still lists but that is gone from disk holds no definition.
                unread |= state.root().join(file).exists();
                continue;
            };
            if source.contains(" as ") {
                renames.extend(renames_in(file, &source));
            }
            if source.contains("macro_rules") {
                let found = on_fresh_thread(move || {
                    let stream = TokenStream::from_str(&source).ok()?;
                    let mut found = Vec::new();
                    collect(stream, &mut found);
                    Some(found)
                })
                .flatten();
                let Some(found) = found else {
                    unread = true;
                    continue;
                };
                definitions.extend(found.into_iter().map(|(name, names, invokes)| Definition {
                    name,
                    file: file.clone(),
                    names,
                    invokes,
                }));
            }
        }
        let mut macros = Self::closed(definitions, &renames, modules(&files));
        macros.unread = unread;
        macros
    }

    fn closed(
        definitions: Vec<Definition>,
        renames: &[(String, String)],
        modules: BTreeSet<String>,
    ) -> Self {
        let mut by_name: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for (index, definition) in definitions.iter().enumerate() {
            by_name
                .entry(definition.name.clone())
                .or_default()
                .insert(index);
        }
        // An alias of an alias is an alias: repeat until no rename adds a definition.
        for _ in 0..=renames.len() {
            let mut grew = false;
            for (original, alias) in renames {
                let Some(known) = by_name.get(original).cloned() else {
                    continue;
                };
                let entry = by_name.entry(alias.clone()).or_default();
                let before = entry.len();
                entry.extend(known);
                grew |= entry.len() > before;
            }
            if !grew {
                break;
            }
        }
        let mut reach = definitions
            .iter()
            .map(|definition| definition.names.clone())
            .collect::<Vec<_>>();
        let mut loose = definitions
            .iter()
            .map(|definition| {
                definition
                    .invokes
                    .iter()
                    .filter(|(name, _)| !by_name.contains_key(name))
                    .cloned()
                    .collect::<BTreeSet<_>>()
            })
            .collect::<Vec<_>>();
        for _ in 0..=definitions.len() {
            let mut grew = false;
            for (index, definition) in definitions.iter().enumerate() {
                let invoked = definition
                    .invokes
                    .iter()
                    .filter_map(|(name, _)| by_name.get(name))
                    .flatten()
                    .filter(|other| **other != index)
                    .copied()
                    .collect::<BTreeSet<_>>();
                let names = invoked
                    .iter()
                    .flat_map(|other| reach[*other].iter().cloned())
                    .collect::<Vec<_>>();
                let missing = invoked
                    .iter()
                    .flat_map(|other| loose[*other].iter().cloned())
                    .collect::<Vec<_>>();
                let before = (reach[index].len(), loose[index].len());
                reach[index].extend(names);
                loose[index].extend(missing);
                grew |= (reach[index].len(), loose[index].len()) != before;
            }
            if !grew {
                break;
            }
        }
        Self {
            definitions,
            by_name,
            reach,
            loose,
            modules,
            unread: false,
        }
    }

    /// Why a file whose invocations are `invocations` and whose imports are `imports` keeps a
    /// binding named `name`, if a macro it invokes may expand to it.
    ///
    /// A definition reached that spells the name comes first; then an unknown macro, which
    /// holds every name; then another crate's macro, which may be any repository macro that
    /// spells it.
    pub(super) fn holding(
        &self,
        invocations: &[Invocation],
        imports: &[Imported],
        name: &str,
    ) -> Option<Hold<'_>> {
        let mut unknown = None;
        let mut other_crate = None;
        for invocation in invocations {
            let candidates = self.candidates(invocation, imports);
            if candidates.is_empty() {
                let root = invocation.root.as_deref();
                match self.unfound(&invocation.name, root, invocation.local, imports) {
                    Unfound::Known => {}
                    Unfound::OtherCrate => other_crate = other_crate.or(Some(invocation)),
                    Unfound::Unknown => {
                        unknown = unknown.or_else(|| Some((invocation, invocation.name.clone())));
                    }
                }
                continue;
            }
            if let Some(index) = candidates
                .iter()
                .find(|index| self.reach[**index].contains(name))
            {
                return Some(Hold::Expands {
                    definition: &self.definitions[*index],
                    invoked: invocation.name.clone(),
                    resolved: true,
                });
            }
            if unknown.is_none() {
                unknown = candidates
                    .iter()
                    .flat_map(|index| self.loose[*index].iter())
                    .find(|(missing, root)| {
                        self.unfound(missing, root.as_deref(), false, imports) == Unfound::Unknown
                    })
                    .map(|(missing, _)| (invocation, missing.clone()));
            }
        }
        if let Some((invocation, missing)) = unknown {
            return Some(Hold::Unknown {
                invoked: invocation.name.clone(),
                missing,
                unread: self.unread,
            });
        }
        let invocation = other_crate?;
        let index = (0..self.definitions.len()).find(|index| self.reach[*index].contains(name))?;
        Some(Hold::Expands {
            definition: &self.definitions[index],
            invoked: invocation.name.clone(),
            resolved: false,
        })
    }

    /// The definitions an invocation may be: by the name it is invoked under (aliases
    /// included), and for a bare name by the name each import that binds it renames.
    fn candidates(&self, invocation: &Invocation, imports: &[Imported]) -> BTreeSet<usize> {
        let mut found = self
            .by_name
            .get(&invocation.name)
            .cloned()
            .unwrap_or_default();
        if invocation.root.is_none() {
            for import in imports
                .iter()
                .filter(|import| !import.glob && import.local == invocation.name)
            {
                if let Some(more) = self.by_name.get(&import.original) {
                    found.extend(more);
                }
            }
        }
        found
    }

    /// What an invocation no definition answers to is, given the invoking file's imports.
    fn unfound(
        &self,
        name: &str,
        root: Option<&str>,
        local: bool,
        imports: &[Imported],
    ) -> Unfound {
        let standard = STD_MACROS.contains(&name);
        let provided = |external: bool| match (external, standard) {
            (false, _) => Unfound::Unknown,
            (true, true) => Unfound::Known,
            (true, false) => Unfound::OtherCrate,
        };
        if local {
            return Unfound::Known;
        }
        if let Some(root) = root {
            return provided(self.external(root));
        }
        let imported = imports
            .iter()
            .filter(|import| !import.glob && import.local == name)
            .collect::<Vec<_>>();
        if !imported.is_empty() {
            return provided(imported.iter().any(|import| self.external(&import.head)));
        }
        if prelude(name) {
            Unfound::Known
        } else if imports
            .iter()
            .any(|import| import.glob && self.external(&import.head))
        {
            // A bare name another crate's glob import may provide is that crate's macro.
            Unfound::OtherCrate
        } else {
            Unfound::Unknown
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

fn prelude(name: &str) -> bool {
    super::super::rust_scope::STD_MACROS.contains(&name) || PRELUDE_EXTRA.contains(&name)
}

/// The names a path can reach a module of the repository by, from its Rust files.
fn modules(files: &[String]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for label in files {
        let mut parts = label.split('/').collect::<Vec<_>>();
        if let Some(file) = parts.pop() {
            names.insert(file.trim_end_matches(".rs").to_owned());
        }
        names.extend(parts.into_iter().map(ToOwned::to_owned));
    }
    names
}

/// Every macro invocation in a Rust file's code: the last path segment before a `!` that a
/// delimiter follows, where it starts, and the first segment of its path. `macro_rules! name {`
/// is a definition, not one; neither is a keyword before a negation (`if !(a)`) nor a
/// `macro_rules!` metavariable (`$m!()`), which names whatever macro the caller passes.
///
/// A bare invocation inside the textual scope of a `macro_rules!` the file defines (from the
/// definition to the end of the block it is defined in) is that macro: its transcriber is in
/// the file, its names already count there, and it is left out. Any other invocation of a name
/// the file defines is kept, marked `local`: a path (`crate::macros::m!()`) never resolves to a
/// textual-scope macro, and a bare name past the scope may be another macro.
pub(super) fn invocations(path: &str, source: &str) -> Vec<Invocation> {
    let code = code_only(path, source);
    let bytes = code.as_bytes();
    let word = |character: char| character.is_alphanumeric() || character == '_';
    let local = code
        .match_indices("macro_rules!")
        .filter(|(at, _)| !code[..*at].ends_with(word))
        .filter_map(|(at, keyword)| {
            let rest = code[at + keyword.len()..].trim_start();
            let rest = rest.strip_prefix("r#").unwrap_or(rest);
            let end = rest.find(|character: char| !word(character))?;
            (end > 0).then(|| (at, block_end(&code, at), rest[..end].to_owned()))
        })
        .collect::<Vec<_>>();
    let mut found = Vec::new();
    for (bang, _) in code.match_indices('!') {
        let after = code[bang + 1..].trim_start();
        if !after.starts_with(['(', '[', '{']) {
            continue;
        }
        let head = code[..bang].trim_end();
        let start = head
            .char_indices()
            .rev()
            .take_while(|(_, character)| word(*character))
            .last()
            .map_or(head.len(), |(index, _)| index);
        let name = &head[start..];
        let raw = start >= 2 && bytes.get(start - 2..start) == Some(b"r#");
        let metavariable = start >= 1 && bytes.get(start - 1) == Some(&b'$');
        if name.is_empty()
            || metavariable
            || name.starts_with(|character: char| character.is_ascii_digit())
            || (!raw && KEYWORDS.contains(&name))
        {
            continue;
        }
        let at = if raw { start - 2 } else { start };
        let root = path_root(&code, at);
        let mut defined = local.iter().filter(|(_, _, defined)| defined == name);
        if root.is_none()
            && defined
                .clone()
                .any(|(definition, end, _)| *definition < at && at < *end)
        {
            continue;
        }
        found.push(Invocation {
            at,
            name: name.to_owned(),
            root,
            local: defined.next().is_some(),
        });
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

/// The end of the block that holds offset `at` of `code`: the first `}` after it that closes
/// no `{` after it, or the end of the file.
fn block_end(code: &str, at: usize) -> usize {
    let mut depth = 0_usize;
    for (offset, byte) in code.as_bytes()[at..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' if depth == 0 => return at + offset,
            b'}' => depth -= 1,
            _ => {}
        }
    }
    code.len()
}

/// `name as alias` pairs spelled in a file's code, the alias followed by `;`, `,` or `}` as in
/// a `use` item.
fn renames_in(path: &str, source: &str) -> Vec<(String, String)> {
    let code = code_only(path, source);
    let word = |character: char| character.is_alphanumeric() || character == '_';
    let mut renames = Vec::new();
    for (at, _) in code.match_indices(" as ") {
        let head = code[..at].trim_end();
        let original_start = head
            .char_indices()
            .rev()
            .take_while(|(_, character)| word(*character))
            .last()
            .map_or(head.len(), |(index, _)| index);
        let tail = code[at + " as ".len()..].trim_start();
        let alias_end = tail
            .find(|character: char| !word(character))
            .unwrap_or(tail.len());
        let (original, alias) = (&head[original_start..], &tail[..alias_end]);
        let closes = tail[alias_end..].trim_start().starts_with([';', ',', '}']);
        if !original.is_empty() && !alias.is_empty() && closes {
            renames.push((original.to_owned(), alias.to_owned()));
        }
    }
    renames
}

type Found = (String, BTreeSet<String>, BTreeSet<(String, Option<String>)>);

/// Every `macro_rules! name { ... }` in a token stream, at any depth: its name, the identifiers
/// its transcribers spell unqualified and the macros they invoke.
fn collect(stream: TokenStream, found: &mut Vec<Found>) {
    let trees = stream.into_iter().collect::<Vec<_>>();
    let mut index = 0;
    while index < trees.len() {
        if let (
            Some(TokenTree::Ident(keyword)),
            Some(TokenTree::Punct(bang)),
            Some(TokenTree::Ident(name)),
            Some(TokenTree::Group(body)),
        ) = (
            trees.get(index),
            trees.get(index + 1),
            trees.get(index + 2),
            trees.get(index + 3),
        ) && *keyword == "macro_rules"
            && bang.as_char() == '!'
        {
            let mut names = BTreeSet::new();
            let mut invokes = BTreeSet::new();
            transcribers(body.stream(), &mut names, &mut invokes);
            found.push((unraw(&name.to_string()), names, invokes));
            index += 4;
            continue;
        }
        if let Some(TokenTree::Group(group)) = trees.get(index) {
            collect(group.stream(), found);
        }
        index += 1;
    }
}

/// The rules of a definition body: `(matcher) => { transcriber }`, separated by `;`. Only the
/// transcribers expand; a matcher's tokens are matched, never resolved.
fn transcribers(
    body: TokenStream,
    names: &mut BTreeSet<String>,
    invokes: &mut BTreeSet<(String, Option<String>)>,
) {
    let trees = body.into_iter().collect::<Vec<_>>();
    for (index, tree) in trees.iter().enumerate() {
        let arrow = matches!(tree, TokenTree::Punct(punct) if punct.as_char() == '=')
            && matches!(trees.get(index + 1), Some(TokenTree::Punct(punct)) if punct.as_char() == '>');
        if arrow && let Some(TokenTree::Group(transcriber)) = trees.get(index + 2) {
            spelled(transcriber.stream(), names, invokes);
        }
    }
}

/// The identifiers a transcriber spells that resolve where it is invoked, and the macros it
/// invokes, at any depth. A `macro_rules!` a transcriber writes defines a macro, and invokes
/// none.
fn spelled(
    stream: TokenStream,
    names: &mut BTreeSet<String>,
    invokes: &mut BTreeSet<(String, Option<String>)>,
) {
    let trees = stream.into_iter().collect::<Vec<_>>();
    for (index, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Group(group) => spelled(group.stream(), names, invokes),
            TokenTree::Ident(ident) => {
                let name = unraw(&ident.to_string());
                let metavariable = punct_at(&trees, index, 1).is_some_and(|(at, _)| at == '$');
                let member = punct_at(&trees, index, 1).is_some_and(|(at, _)| at == '.');
                let qualified = after_path_separator(&trees, index) && !relative(&trees, index);
                let bang = matches!(trees.get(index + 1), Some(TokenTree::Punct(punct)) if punct.as_char() == '!');
                if bang && !metavariable && name != "macro_rules" {
                    invokes.insert((name.clone(), invoked_root(&trees, index)));
                }
                if !(metavariable || qualified || member) {
                    names.insert(name);
                }
            }
            TokenTree::Literal(literal) => {
                // `format!("{LIMIT}")`: an implicit capture resolves at the call site too.
                let text = literal.to_string();
                for (start, end) in rust_string_fields(&text, 0) {
                    if let Some(capture) = text.get(start..end) {
                        names.insert(unraw(capture));
                    }
                }
            }
            TokenTree::Punct(_) => {}
        }
    }
}

/// The first segment of the path that ends with the identifier at `index` (`$crate`, `crate`,
/// `::` for a leading `::`, a crate or module name), or `None` for a bare name.
fn invoked_root(trees: &[TokenTree], index: usize) -> Option<String> {
    let mut at = index;
    let mut root = None;
    while after_path_separator(trees, at) {
        let Some(TokenTree::Ident(segment)) = at.checked_sub(3).and_then(|head| trees.get(head))
        else {
            return Some("::".to_owned());
        };
        at -= 3;
        let dollar = punct_at(trees, at, 1).is_some_and(|(before, _)| before == '$');
        root = Some(if dollar {
            format!("${segment}")
        } else {
            unraw(&segment.to_string())
        });
    }
    root
}

/// The punctuation `back` trees before `index`, with its spacing.
fn punct_at(trees: &[TokenTree], index: usize, back: usize) -> Option<(char, Spacing)> {
    match index.checked_sub(back).and_then(|at| trees.get(at)) {
        Some(TokenTree::Punct(punct)) => Some((punct.as_char(), punct.spacing())),
        _ => None,
    }
}

/// Whether a `::` comes right before the tree at `index`.
fn after_path_separator(trees: &[TokenTree], index: usize) -> bool {
    punct_at(trees, index, 1).is_some_and(|(at, _)| at == ':')
        && punct_at(trees, index, 2) == Some((':', Spacing::Joint))
}

/// Whether the identifier at `index`, after a `::`, is the first segment past a leading chain
/// of `self::` and `super::`: such a path starts in the module that invokes the macro, so it
/// names what an import there binds.
///
/// A segment that is a macro variable (`$m::gamma`) counts as such a chain too: the caller may
/// pass `self` or `super` as `$m` (`call_in!(self)`), and the path then starts in the invoking
/// module. Only `$crate` is known to start elsewhere. Holding the name is the over-approximation
/// this module keeps to; dropping it removes an import the expansion needs.
fn relative(trees: &[TokenTree], index: usize) -> bool {
    let mut at = index;
    loop {
        let Some(head) = at.checked_sub(3) else {
            return false;
        };
        let Some(TokenTree::Ident(segment)) = trees.get(head) else {
            return false;
        };
        if *segment != "self" && *segment != "super" {
            return *segment != "crate"
                && punct_at(trees, head, 1).is_some_and(|(before, _)| before == '$');
        }
        if !after_path_separator(trees, head) {
            return punct_at(trees, head, 1).is_none_or(|(before, _)| before != '$');
        }
        at = head;
    }
}

fn unraw(text: &str) -> String {
    text.strip_prefix("r#").unwrap_or(text).to_owned()
}

#[cfg(test)]
mod tests {
    use super::{Hold, Invocation, Macros, collect, invocations, path_root, renames_in};
    use proc_macro2::TokenStream;
    use std::collections::BTreeSet;
    use std::str::FromStr;

    fn invoked(name: &str) -> Invocation {
        Invocation {
            at: 0,
            name: name.to_owned(),
            root: None,
            local: false,
        }
    }

    fn read(files: &[(&str, &str)]) -> Macros {
        let mut definitions = Vec::new();
        let mut renames = Vec::new();
        for (file, source) in files {
            renames.extend(renames_in(file, source));
            let mut found = Vec::new();
            collect(TokenStream::from_str(source).expect("lexes"), &mut found);
            definitions.extend(
                found
                    .into_iter()
                    .map(|(name, names, invokes)| super::Definition {
                        name,
                        file: (*file).to_owned(),
                        names,
                        invokes,
                    }),
            );
        }
        Macros::closed(definitions, &renames, BTreeSet::new())
    }

    /// The definition a resolved invocation of `by` expands to `name` through.
    fn expands(macros: &Macros, by: &str, name: &str) -> Option<String> {
        match macros.holding(&[invoked(by)], &[], name)? {
            Hold::Expands {
                definition,
                resolved: true,
                ..
            } => Some(definition.name.clone()),
            _ => None,
        }
    }

    #[test]
    fn transcribers_spell_unqualified_names_and_matchers_do_not() {
        let macros = read(&[(
            "src/m.rs",
            "macro_rules! a { (beta) => { gamma() + $crate::x::delta() + s.epsilon + $v }; }\n\
             mod inner { macro_rules! b { () => { $crate::a!(beta) } } }\n",
        )]);
        assert_eq!(expands(&macros, "a", "gamma"), Some("a".to_owned()));
        assert_eq!(
            expands(&macros, "b", "gamma"),
            Some("b".to_owned()),
            "through `a!`"
        );
        for name in ["beta", "delta", "epsilon", "v"] {
            assert_eq!(expands(&macros, "a", name), None, "{name}");
        }
        assert!(
            macros
                .holding(&[invoked("println")], &[], "gamma")
                .is_none(),
            "a standard macro"
        );
        let unknown = macros
            .holding(&[invoked("elsewhere")], &[], "gamma")
            .expect("an unresolved macro may be one of them");
        assert!(matches!(unknown, Hold::Unknown { .. }));
        let own = Invocation {
            local: true,
            ..invoked("elsewhere")
        };
        assert!(
            macros.holding(&[own], &[], "gamma").is_none(),
            "the file's own macro"
        );
    }

    #[test]
    fn relative_paths_and_format_captures_resolve_at_the_call_site() {
        let macros = read(&[(
            "src/m.rs",
            "macro_rules! a { () => { self::gamma() + super::super::delta() + crate::zeta() } }\n\
             macro_rules! b { () => { ::eta::x() + $crate::theta() + Self::iota() + kappa::lambda } }\n\
             macro_rules! c { ($v:expr) => { format!(\"{LIMIT} {{NOT}} {:>width$}\", $v) } }\n",
        )]);
        let named = |by: &str, name: &str| expands(&macros, by, name).is_some();
        assert!(named("a", "gamma"), "self::");
        assert!(named("a", "delta"), "super::super::");
        assert!(named("b", "kappa"), "a path's first segment");
        assert!(named("c", "LIMIT"), "a format capture");
        assert!(named("c", "width"), "a format count");
        for (by, name) in [
            ("a", "zeta"),
            ("b", "eta"),
            ("b", "x"),
            ("b", "theta"),
            ("b", "iota"),
            ("b", "lambda"),
            ("c", "NOT"),
        ] {
            assert!(!named(by, name), "{by}: {name}");
        }
    }

    #[test]
    fn a_path_rooted_at_a_macro_variable_may_start_at_the_call_site() {
        let macros = read(&[(
            "src/m.rs",
            "macro_rules! a { ($m:ident) => { $m::gamma() + $m::inner::delta() } }\n\
             macro_rules! b { ($m:tt) => { self::$m::epsilon() + $crate::zeta() } }\n",
        )]);
        let named = |by: &str, name: &str| expands(&macros, by, name).is_some();
        assert!(named("a", "gamma"), "`$m` may be `self` or `super`");
        assert!(named("a", "inner"), "the first segment past `$m::`");
        assert!(named("b", "epsilon"), "`self::$m::` may be `self::super::`");
        for (by, name) in [("a", "m"), ("a", "delta"), ("b", "zeta")] {
            assert!(!named(by, name), "{by}: {name}");
        }
    }

    #[test]
    fn a_macro_whose_expansion_invokes_an_unknown_macro_holds_every_name() {
        let macros = read(&[(
            "src/m.rs",
            "macro_rules! outer { () => { crate::generated!() + ::other::known!() } }\n\
             macro_rules! plain { () => { ::other::known!() } }\n",
        )]);
        assert!(matches!(
            macros.holding(&[invoked("outer")], &[], "anything"),
            Some(Hold::Unknown { missing, .. }) if missing == "generated"
        ));
        assert!(
            macros
                .holding(&[invoked("plain")], &[], "anything")
                .is_none(),
            "another crate's macro is not read"
        );
    }

    #[test]
    fn keywords_and_the_textual_scope_of_local_macros_invoke_nothing_foreign() {
        let source = "mod inner {\n    macro_rules! m { () => { 1 } }\n    fn f() -> u32 { m!() }\n}\n\
                      fn g(a: bool) -> bool { if !(a) { return !(a); } while !{ a } {} m!(); true }\n\
                      fn h() -> u32 { crate::macros::m!() + r#if!() }\n";
        let found = invocations("src/a.rs", source)
            .into_iter()
            .map(|invocation| (invocation.name, invocation.local))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            vec![
                ("m".to_owned(), true),
                ("m".to_owned(), true),
                ("if".to_owned(), false)
            ],
            "the bare `m!()` in `inner` is the local macro; the one past its block and the path \
             may be another"
        );
    }

    #[test]
    fn renames_and_invocations_are_read_from_code() {
        assert_eq!(
            renames_in(
                "src/a.rs",
                "pub use crate::m as call;\nuse x::{y as z, w};\nlet n = k as u32 + 1;\n"
            ),
            vec![
                ("m".to_owned(), "call".to_owned()),
                ("y".to_owned(), "z".to_owned())
            ]
        );
        let found = invocations(
            "src/a.rs",
            "fn f() { crate::m!(); call! [1]; if a != b {} // n!()\n let s = \"o!()\"; }\nmacro_rules! d { () => {} }\n",
        )
        .into_iter()
        .map(|invocation| invocation.name)
        .collect::<Vec<_>>();
        assert_eq!(found, vec!["m", "call"]);
    }

    fn named(code: &str) -> Vec<(String, Option<String>)> {
        invocations("src/a.rs", code)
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
