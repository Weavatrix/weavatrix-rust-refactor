//! `macro_rules!` macros defined in other files, and the names their expansions resolve where
//! they are invoked.
//!
//! Hygiene covers local variables, not items: `gamma()` in a macro's transcriber resolves in the
//! scope that invokes the macro. A file that imports `gamma` only for a macro defined elsewhere
//! has no `gamma` of its own and still needs the import; removing it breaks the build with
//! E0425 in the macro's file.
//!
//! Every indexed Rust file other than the one being organized that spells `macro_rules` is lexed
//! once. Each definition's transcribers give the identifiers they spell unqualified (not after
//! `::`, `.` or `$`) and the macros they invoke, and what a macro can expand to is closed over
//! those invocations. A macro can be invoked under another name (`use crate::m as alias;`), so
//! every `name as alias` spelled in an indexed Rust file renames it too. The answer is an
//! over-approximation on purpose: a local `let` binding in a transcriber is counted like an
//! item, which can only keep an import, never remove one.

use crate::lexical::{code_only, on_fresh_thread};
use proc_macro2::{Spacing, TokenStream, TokenTree};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use weavatrix_rust::{NodeKind, RepositoryState};

/// The standard library's macros: an invocation of one of these is never a crate macro.
const STD_MACROS: [&str; 44] = [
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

/// One `macro_rules!` definition.
pub(super) struct Definition {
    pub(super) name: String,
    pub(super) file: String,
    /// Identifiers its transcribers spell unqualified.
    names: BTreeSet<String>,
    /// Macros its transcribers invoke, by the last segment of their path.
    invokes: BTreeSet<String>,
}

/// Every `macro_rules!` macro the repository defines outside one file.
pub(super) struct Macros {
    definitions: Vec<Definition>,
    /// Every name a macro can be invoked by, its own or an alias, with the definitions it may be.
    by_name: BTreeMap<String, BTreeSet<usize>>,
    /// The identifiers each definition's expansion spells unqualified, through the macros it
    /// invokes.
    reach: Vec<BTreeSet<String>>,
}

/// A macro invocation in the organized file whose expansion may need an import.
pub(super) struct Expansion<'a> {
    /// The definition that spells the name.
    pub(super) definition: &'a Definition,
    /// The name the file invokes it by.
    pub(super) invoked: String,
    /// The invoked name resolves to no definition and no standard macro: it may be this one
    /// under a name this scan does not see.
    pub(super) unresolved: bool,
}

impl Macros {
    /// Reads every indexed Rust file other than `path`.
    pub(super) fn read(state: &RepositoryState, path: &str) -> Self {
        let normalized = path.replace('\\', "/");
        let mut files = state
            .graph()
            .nodes()
            .iter()
            .filter(|node| node.kind == NodeKind::File)
            .map(|node| node.label.replace('\\', "/"))
            .filter(|label| super::has_extension(label, "rs") && *label != normalized)
            .collect::<Vec<_>>();
        files.sort_unstable();
        files.dedup();
        let mut definitions = Vec::new();
        let mut renames = Vec::new();
        for file in files {
            let Some(source) = crate::evidence::read_source(state.root(), &file) else {
                continue;
            };
            if source.contains(" as ") {
                renames.extend(renames_in(&file, &source));
            }
            if source.contains("macro_rules") {
                let text = source.clone();
                let found = on_fresh_thread(move || {
                    let mut found = Vec::new();
                    if let Ok(stream) = TokenStream::from_str(&text) {
                        collect(stream, &mut found);
                    }
                    found
                })
                .unwrap_or_default();
                definitions.extend(found.into_iter().map(|(name, names, invokes)| Definition {
                    name,
                    file: file.clone(),
                    names,
                    invokes,
                }));
            }
        }
        Self::closed(definitions, &renames)
    }

    fn closed(definitions: Vec<Definition>, renames: &[(String, String)]) -> Self {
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
        for _ in 0..=definitions.len() {
            let mut grew = false;
            for (index, definition) in definitions.iter().enumerate() {
                let invoked = definition
                    .invokes
                    .iter()
                    .filter_map(|name| by_name.get(name))
                    .flatten()
                    .filter(|other| **other != index)
                    .flat_map(|other| reach[*other].iter().cloned())
                    .collect::<Vec<_>>();
                let before = reach[index].len();
                reach[index].extend(invoked);
                grew |= reach[index].len() > before;
            }
            if !grew {
                break;
            }
        }
        Self {
            definitions,
            by_name,
            reach,
        }
    }

    /// The first invocation in `invocations` whose macro may expand to `name` unqualified.
    pub(super) fn expanding<'a>(
        &'a self,
        invocations: &[(usize, String)],
        name: &str,
    ) -> Option<Expansion<'a>> {
        let mut unresolved = None;
        for (_, invoked) in invocations {
            match self.by_name.get(invoked) {
                Some(indices) => {
                    if let Some(index) = indices
                        .iter()
                        .find(|index| self.reach[**index].contains(name))
                    {
                        return Some(Expansion {
                            definition: &self.definitions[*index],
                            invoked: invoked.clone(),
                            unresolved: false,
                        });
                    }
                }
                None if unresolved.is_none() && !STD_MACROS.contains(&invoked.as_str()) => {
                    unresolved = Some(invoked);
                }
                None => {}
            }
        }
        let invoked = unresolved?;
        let index = (0..self.definitions.len()).find(|index| self.reach[*index].contains(name))?;
        Some(Expansion {
            definition: &self.definitions[index],
            invoked: invoked.clone(),
            unresolved: true,
        })
    }
}

/// Every macro invocation in a Rust file's code: the last path segment before a `!` that a
/// delimiter follows, and where it starts. `macro_rules! name {` is a definition, not one, and
/// a macro the file defines itself is left out: its transcriber is in the file, and its names
/// already count there.
pub(super) fn invocations(path: &str, source: &str) -> Vec<(usize, String)> {
    let code = code_only(path, source);
    let bytes = code.as_bytes();
    let word = |character: char| character.is_alphanumeric() || character == '_';
    let local = code
        .match_indices("macro_rules!")
        .filter_map(|(at, keyword)| {
            let rest = code[at + keyword.len()..].trim_start();
            let rest = rest.strip_prefix("r#").unwrap_or(rest);
            let end = rest.find(|character: char| !word(character))?;
            (end > 0).then(|| rest[..end].to_owned())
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
        if name.is_empty()
            || name.starts_with(|character: char| character.is_ascii_digit())
            || local.iter().any(|defined| defined == name)
        {
            continue;
        }
        let at = if raw { start - 2 } else { start };
        found.push((at, name.to_owned()));
    }
    found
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

type Found = (String, BTreeSet<String>, BTreeSet<String>);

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
fn transcribers(body: TokenStream, names: &mut BTreeSet<String>, invokes: &mut BTreeSet<String>) {
    let trees = body.into_iter().collect::<Vec<_>>();
    for (index, tree) in trees.iter().enumerate() {
        let arrow = matches!(tree, TokenTree::Punct(punct) if punct.as_char() == '=')
            && matches!(trees.get(index + 1), Some(TokenTree::Punct(punct)) if punct.as_char() == '>');
        if arrow && let Some(TokenTree::Group(transcriber)) = trees.get(index + 2) {
            spelled(transcriber.stream(), names, invokes);
        }
    }
}

/// The identifiers a transcriber spells unqualified and the macros it invokes, at any depth.
fn spelled(stream: TokenStream, names: &mut BTreeSet<String>, invokes: &mut BTreeSet<String>) {
    let trees = stream.into_iter().collect::<Vec<_>>();
    for (index, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Group(group) => spelled(group.stream(), names, invokes),
            TokenTree::Ident(ident) => {
                let name = unraw(&ident.to_string());
                let before =
                    |back: usize| match index.checked_sub(back).and_then(|at| trees.get(at)) {
                        Some(TokenTree::Punct(punct)) => Some((punct.as_char(), punct.spacing())),
                        _ => None,
                    };
                let metavariable = before(1).is_some_and(|(character, _)| character == '$');
                let qualified = before(1).is_some_and(|(character, _)| character == ':')
                    && before(2) == Some((':', Spacing::Joint));
                let member = before(1).is_some_and(|(character, _)| character == '.');
                let bang = matches!(trees.get(index + 1), Some(TokenTree::Punct(punct)) if punct.as_char() == '!');
                if bang && !metavariable {
                    invokes.insert(name.clone());
                }
                if !(metavariable || qualified || member) {
                    names.insert(name);
                }
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
    }
}

fn unraw(text: &str) -> String {
    text.strip_prefix("r#").unwrap_or(text).to_owned()
}

#[cfg(test)]
mod tests {
    use super::{Macros, collect, invocations, renames_in};
    use proc_macro2::TokenStream;
    use std::str::FromStr;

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
        Macros::closed(definitions, &renames)
    }

    #[test]
    fn transcribers_spell_unqualified_names_and_matchers_do_not() {
        let macros = read(&[(
            "src/m.rs",
            "macro_rules! a { (beta) => { gamma() + $crate::x::delta() + s.epsilon + $v }; }\n\
             mod inner { macro_rules! b { () => { $crate::a!(beta) } } }\n",
        )]);
        let named = |invoked: &str, name: &str| {
            macros
                .expanding(&[(0, invoked.to_owned())], name)
                .map(|found| found.definition.name.clone())
        };
        assert_eq!(named("a", "gamma"), Some("a".to_owned()));
        assert_eq!(named("b", "gamma"), Some("b".to_owned()), "through `a!`");
        for name in ["beta", "delta", "epsilon", "v"] {
            assert_eq!(named("a", name), None, "{name}");
        }
        assert_eq!(named("println", "gamma"), None, "a standard macro");
        let unknown = macros
            .expanding(&[(0, "elsewhere".to_owned())], "gamma")
            .expect("an unresolved macro may be one of them");
        assert!(unknown.unresolved);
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
        .map(|(_, name)| name)
        .collect::<Vec<_>>();
        assert_eq!(found, vec!["m", "call"]);
    }
}
