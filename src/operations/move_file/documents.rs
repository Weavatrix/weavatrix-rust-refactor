//! Documents, stylesheets, components and everything else the parser reads paths from.
//!
//! Links in documents and pages name exactly one file. Stylesheets resolve as their language
//! does: Sass finds the partial `_variables.scss` for `@use 'variables'`, Less appends `.less`.
//! Components (`.vue`, `.svelte`, `.mdx`) import like scripts. A path in any other kind of file
//! is reported, not rewritten.

use super::ledger::{At, Ledger};
use super::refs::{self, Naming, Resolver};
use super::{Moved, Site, follow, names_moved_file};
use crate::specifier::resolve;

/// What a non-script file's parsed paths may have done to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Policy {
    /// Rewrite them. `bare` paths (`docs/a.md`, `img.png`) are file-relative, as in a link.
    Rewrite { bare: bool },
    /// Report them: a shell script resolves against the working directory, and other languages'
    /// path facts are not a module system this tool models.
    Report,
}

fn policy(path: &str) -> Policy {
    let extension = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "rst" | "adoc" | "asciidoc" | "asc"
        | "html" | "htm" | "xhtml" | "css" | "scss" | "sass" | "less" => {
            Policy::Rewrite { bare: true }
        }
        "mdx" | "vue" | "svelte" => Policy::Rewrite { bare: false },
        _ => Policy::Report,
    }
}

/// Locates `specifier` inside the statement the parser reported, as a whole path: `./x.md`
/// inside `../x.md` is not it.
fn locate(source: &str, span: (usize, usize), specifier: &str) -> Option<(usize, usize)> {
    let statement = source.get(span.0..span.1)?;
    let joined = |character: Option<char>| {
        character.is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '/' | '\\' | '_' | '-'))
    };
    let mut offset = 0;
    while let Some(found) = statement.get(offset..)?.find(specifier) {
        let start = offset + found;
        let end = start + specifier.len();
        let before = statement
            .get(..start)
            .and_then(|head| head.chars().next_back());
        let after = statement.get(end..).and_then(|tail| tail.chars().next());
        if !joined(before)
            && !after.is_some_and(|c| c.is_alphanumeric() || matches!(c, '/' | '\\' | '_' | '-'))
        {
            return Some((span.0 + start, span.0 + end));
        }
        offset = start + 1;
    }
    None
}

/// Another non-script file's parsed paths that named the moved file.
pub(super) fn importer(ledger: &mut Ledger, at: At<'_>, moved: &Moved<'_>) {
    let Some(facts) = weavatrix_parse::extract_path(at.file, at.source) else {
        return;
    };
    let policy = policy(at.file);
    let rules = Resolver::of_file(at.file);
    let bare = matches!(policy, Policy::Rewrite { bare: true });
    for import in &facts.imports {
        let (path, _) = refs::split_suffix(&import.specifier);
        let located = locate(at.source, (import.span.start, import.span.end), path);
        let Some(relative) = refs::relative(path, bare) else {
            if names_moved_file(path, moved.from) {
                ledger.note(
                    at,
                    located,
                    "import",
                    path,
                    "this path is not relative to its file, so it was not rewritten",
                );
            }
            continue;
        };
        let naming = moved.names(at.file, &relative.path, rules);
        if matches!(naming, Naming::No) {
            if rules == Resolver::Sass && load_path(at.file, &relative.path, moved) {
                ledger.note(
                    at,
                    located,
                    "import",
                    path,
                    "no file beside this stylesheet answers the import, and its name is the moved \
                     partial's; it is probably found through a Sass load path and was not \
                     rewritten",
                );
            }
            continue;
        }
        match (policy, located) {
            (Policy::Rewrite { .. }, Some(range)) => {
                let site = Site {
                    at,
                    range,
                    kind: "import",
                    path,
                    bare: relative.bare,
                    rules,
                    reader: at.file,
                };
                follow(ledger, &site, naming, moved);
            }
            (Policy::Rewrite { .. }, None) => ledger.note(
                at,
                None,
                "import",
                path,
                "the path could not be located inside its statement, so it was not rewritten",
            ),
            (Policy::Report, _) => ledger.note(
                at,
                located,
                "import",
                path,
                "a path in this kind of file names the moved file; move_file rewrites only \
                 JavaScript, TypeScript, document and stylesheet paths, so it was not rewritten",
            ),
        }
    }
}

/// Whether a Sass import that nothing beside the importer answers has the moved partial's name,
/// so a load path may resolve it to the moved file.
fn load_path(importer: &str, path: &str, moved: &Moved<'_>) -> bool {
    let exists = |candidate: &str| moved.exists(candidate);
    refs::sass_name(path).is_some_and(|name| refs::sass_name(moved.from) == Some(name))
        && refs::resolves_nowhere(&exists, importer, path, Resolver::Sass)
}

/// The moved file's own parsed paths, rebased, and a note when it holds paths nobody parsed.
pub(super) fn own(ledger: &mut Ledger, source: &str, moved: &Moved<'_>) {
    let at = At {
        file: moved.from,
        source,
    };
    let policy = policy(moved.from);
    let rules = Resolver::of_file(moved.from);
    let bare = matches!(policy, Policy::Rewrite { bare: true });
    let mut parsed = Vec::new();
    for import in weavatrix_parse::extract_path(moved.from, source)
        .map(|facts| facts.imports)
        .unwrap_or_default()
    {
        parsed.push((import.span.start, import.span.end));
        let (path, _) = refs::split_suffix(&import.specifier);
        let Some(relative) = refs::relative(path, bare) else {
            continue;
        };
        let Some(resolved) = resolve(moved.from, &relative.path) else {
            continue;
        };
        let located = locate(source, (import.span.start, import.span.end), path);
        let naming = moved.names(moved.from, &relative.path, rules);
        match (policy, located, naming) {
            (Policy::Rewrite { .. }, Some(range), Naming::No) => {
                let updated = refs::rebase(moved.to, &resolved, &relative.path, relative.bare);
                ledger.edit(at, range.0, range.1, updated);
            }
            (Policy::Rewrite { .. }, Some(range), naming) => {
                let site = Site {
                    at,
                    range,
                    kind: "import",
                    path,
                    bare: relative.bare,
                    rules,
                    reader: moved.to,
                };
                follow(ledger, &site, naming, moved);
            }
            (_, _, Naming::No)
                if refs::rebase(moved.to, &resolved, &relative.path, relative.bare) == path => {}
            (_, located, _) => ledger.note(
                at,
                located,
                "import",
                path,
                "this path is written from the moved file's old directory and was not rebased",
            ),
        }
    }
    if unparsed_paths(moved.from, source, &parsed) {
        ledger.note(
            at,
            None,
            "own",
            "",
            "the moved file is not JavaScript or TypeScript, and it holds relative paths beyond \
             the links and imports that were parsed; they were not checked and may need \
             rebasing",
        );
    }
}

/// Whether `source`, outside the `parsed` spans, still holds something that looks like a
/// relative path: `./`, `../`, or for a document, page or stylesheet a link, `src`, `href`,
/// `url(` or `@import` whose target is not a URL or an anchor.
fn unparsed_paths(path: &str, source: &str, parsed: &[(usize, usize)]) -> bool {
    let rest = source
        .char_indices()
        .filter(|(offset, _)| {
            !parsed
                .iter()
                .any(|(start, end)| (*start..*end).contains(offset))
        })
        .map(|(_, character)| character)
        .collect::<String>();
    if rest.contains("./") {
        return true;
    }
    if !matches!(policy(path), Policy::Rewrite { .. }) {
        return false;
    }
    [
        "](",
        "src=",
        "href=",
        "url(",
        "@import",
        "include::",
        "image::",
    ]
    .iter()
    .any(|marker| {
        rest.match_indices(marker).any(|(offset, _)| {
            let target = rest
                .get(offset + marker.len()..)
                .unwrap_or_default()
                .trim_start_matches(['"', '\'', ' ', '(']);
            ![
                "http:", "https:", "//", "#", "mailto:", "data:", "tel:", "{", "$",
            ]
            .iter()
            .any(|external| target.starts_with(external))
                && !target.is_empty()
        })
    })
}
