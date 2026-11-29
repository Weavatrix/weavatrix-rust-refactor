//! Relocating a file: every path that names it, or that it wrote, rewritten or reported.
//!
//! Two directions have to be handled and they are easy to confuse. The moved file's own paths
//! were written from its old directory and now resolve from the new one; every path elsewhere
//! that pointed at the old location has to point at the new one. Missing either leaves a
//! repository that looks refactored and does not build.
//!
//! `COMPLETE` means every reference was rewritten. A JavaScript or TypeScript file is read
//! token by token ([`sites`]): `import`/`export ... from`, `import()`, `require()`,
//! `require.resolve()`, `import.meta.resolve()`, `new URL(..., import.meta.url)` and test-runner
//! module paths (`vi.mock`, `jest.requireActual`, ...), each with its `?query` or `#hash` suffix
//! kept, its extension style kept (`./core`, `./core.js` for `core.ts`), and a directory import of
//! a moved `index` file followed. Links in documents and `@import`s in stylesheets are rewritten
//! from the parser's facts. Anything that could name the file but cannot be rewritten exactly
//! keeps the plan `PARTIAL` and is listed in `uncertainReferences`: a non-relative specifier
//! that ends in the file's name, a computed path, a string literal that names the file outside
//! an import position, an expression in the moved file that resolves against its own location
//! (`__dirname`, `import.meta.url`), a path in a shell script or another language, and the old
//! path written as text anywhere in the repository ([`text_refs`]): CI workflows, package
//! scripts, Dockerfiles, documentation.
//!
//! The destination is settled first ([`paths`]), and sources whose module system needs more than
//! a path change are refused ([`support`]).

mod paths;
mod refs;
mod sites;
mod support;
mod text_refs;

use super::move_imports::is_script;
use crate::coordinates::utf16_offset;
use crate::evidence::read_source;
use crate::plan::{PlanBuilder, sha256_of};
use crate::specifier::resolve;
use blazingly_json::{Value, json};
use sites::{Kind, Literal};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use weavatrix_rust::{NodeKind, RepositoryState};

/// The move being planned.
struct Moved<'a> {
    root: &'a Path,
    from: &'a str,
    to: &'a str,
}

/// One path that has to change, located in its file.
struct Rewrite {
    file: String,
    start: usize,
    end: usize,
    line: u32,
    start_char: u32,
    end_char: u32,
    before: String,
    after: String,
}

/// One reference that could not be rewritten, and where it is.
struct Finding {
    file: String,
    range: Option<(usize, usize)>,
    entry: Value,
}

/// A file being read: its path and text.
#[derive(Clone, Copy)]
struct At<'a> {
    file: &'a str,
    source: &'a str,
}

/// Everything found so far.
#[derive(Default)]
struct Ledger {
    rewrites: Vec<Rewrite>,
    findings: Vec<Finding>,
    hashes: BTreeMap<String, String>,
}

impl Ledger {
    /// Replaces `source[start..end]` of `at.file` with `after`.
    fn edit(&mut self, at: At<'_>, start: usize, end: usize, after: String) {
        let before = at.source.get(start..end).unwrap_or_default().to_owned();
        if before == after
            || self
                .rewrites
                .iter()
                .any(|rewrite| rewrite.file == at.file && rewrite.start == start)
        {
            return;
        }
        let Some((line, start_char, end_char)) = positioned(at.source, (start, end)) else {
            self.note(
                at,
                Some((start, end)),
                "edit",
                &before,
                "the path could not be positioned for an edit, so it was not rewritten",
            );
            return;
        };
        self.hashes
            .entry(at.file.to_owned())
            .or_insert_with(|| sha256_of(at.source));
        self.rewrites.push(Rewrite {
            file: at.file.to_owned(),
            start,
            end,
            line,
            start_char,
            end_char,
            before,
            after,
        });
    }

    /// Records a reference that stays as written, unless a rewrite or an earlier finding
    /// already covers it.
    fn note(
        &mut self,
        at: At<'_>,
        range: Option<(usize, usize)>,
        kind: &str,
        written: &str,
        reason: &str,
    ) {
        if let Some((start, end)) = range
            && self.covers(at.file, start, end)
        {
            return;
        }
        let mut entry = json!({
            "file": at.file,
            "kind": kind,
            "specifier": written,
            "reason": reason,
        });
        if let Some((start, _)) = range {
            entry["line"] = json!(line_of(at.source, start));
            entry["excerpt"] = json!(excerpt(at.source, start));
        }
        self.findings.push(Finding {
            file: at.file.to_owned(),
            range,
            entry,
        });
    }

    fn covers(&self, file: &str, start: usize, end: usize) -> bool {
        let overlaps =
            |from: usize, to: usize| from < end.max(start + 1) && start < to.max(from + 1);
        self.rewrites
            .iter()
            .any(|rewrite| rewrite.file == file && overlaps(rewrite.start, rewrite.end))
            || self.findings.iter().any(|finding| {
                finding.file == file && finding.range.is_some_and(|(from, to)| overlaps(from, to))
            })
    }
}

/// Turns a byte range into the plan's line and UTF-16 columns.
fn positioned(source: &str, range: (usize, usize)) -> Option<(u32, u32, u32)> {
    let before = source.get(..range.0)?;
    let line = u32::try_from(before.matches('\n').count() + 1).ok()?;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let start_column = u32::try_from(range.0 - line_start + 1).ok()?;
    let end_column = u32::try_from(range.1 - line_start + 1).ok()?;
    let start_char = utf16_offset(source, line, start_column).ok()?;
    let end_char = utf16_offset(source, line, end_column).ok()?;
    Some((line, start_char, end_char))
}

fn line_of(source: &str, offset: usize) -> u32 {
    let before = source.get(..offset).unwrap_or(source);
    u32::try_from(before.matches('\n').count() + 1).unwrap_or(u32::MAX)
}

/// The trimmed line holding `offset`, at most 160 characters.
fn excerpt(source: &str, offset: usize) -> String {
    let start = source
        .get(..offset)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |index| index + 1);
    let line = source
        .get(start..)
        .and_then(|rest| rest.lines().next())
        .unwrap_or_default()
        .trim();
    line.chars().take(160).collect()
}

/// Every file whose references are read: the graph's files and the scanner's, in a language
/// with an import model.
fn candidate_files(state: &RepositoryState) -> Vec<String> {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .chain(
            state
                .scan_report()
                .files
                .iter()
                .map(|file| file.relative.replace('\\', "/")),
        )
        .filter(|path| !path.is_empty() && (is_script(path) || has_language(path)))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn has_language(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            weavatrix_parse::Language::from_extension(extension).is_some()
        })
}

/// Whether a non-relative specifier's last segment is the moved file's name.
///
/// `core`, `@/core`, and `@scope/core` name `src/core.js`. `react` does not, and flagging it
/// would make every real move partial.
fn names_moved_file(specifier: &str, from: &str) -> bool {
    let stem = path_stem(from);
    if stem.is_empty() {
        return false;
    }
    let last = specifier.rsplit(['/', '\\']).next().unwrap_or("");
    if last.is_empty() {
        return false;
    }
    if last == stem {
        return true;
    }
    let Some((name, extension)) = last.rsplit_once('.') else {
        return false;
    };
    !extension.is_empty()
        && extension
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
        && name == stem
}

/// The file name without its last extension: `src/core.js` is `core`.
fn path_stem(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

// ---------------------------------------------------------------------------------------------
// JavaScript and TypeScript
// ---------------------------------------------------------------------------------------------

/// The moved file's own paths, rebased onto its new directory.
fn own_script(ledger: &mut Ledger, source: &str, moved: &Moved<'_>) {
    let at = At {
        file: moved.from,
        source,
    };
    let sites = sites::scan(moved.from, source);
    for literal in &sites.literals {
        own_literal(ledger, at, literal, moved);
    }
    for computed in &sites.computed {
        ledger.note(
            at,
            Some((computed.start, computed.end)),
            computed.kind.as_str(),
            &excerpt(source, computed.start),
            "the path is computed and resolves against the moved file's directory, which \
             changes; it was not rewritten",
        );
    }
    for location in &sites.locations {
        ledger.note(
            at,
            Some((location.start, location.end)),
            "location",
            location.text,
            "this resolves against the moved file's own location, which the move changes; a \
             path built from it was not rebased",
        );
    }
}

fn own_literal(ledger: &mut Ledger, at: At<'_>, literal: &Literal, moved: &Moved<'_>) {
    let (path, _) = refs::split_suffix(&literal.value);
    let range = (literal.start, literal.start + path.len());
    let whole = (literal.start, literal.start + literal.value.len());
    if literal.kind == Kind::Text {
        let names_existing = literal.fixed
            && refs::is_dotted(path)
            && resolve(moved.from, path).is_some_and(|resolved| moved.root.join(resolved).exists());
        if names_existing {
            ledger.note(
                at,
                Some(range),
                literal.kind.as_str(),
                path,
                "a relative path string in the moved file names an existing path from its old \
                 directory; if it is resolved against the file's location it needs rebasing, \
                 and it was not rewritten",
            );
        }
        return;
    }
    if !literal.fixed {
        if literal.kind == Kind::Url || refs::is_dotted(refs::fixed_prefix(&literal.value)) {
            ledger.note(
                at,
                Some(whole),
                literal.kind.as_str(),
                &literal.value,
                "a computed path in the moved file resolves from its new directory; it was not \
                 rewritten",
            );
        }
        return;
    }
    let Some(relative) = refs::relative(path, refs::bare_is_relative(literal.kind)) else {
        return;
    };
    let Some(resolved) = resolve(moved.from, &relative.path) else {
        ledger.note(
            at,
            Some(range),
            literal.kind.as_str(),
            path,
            "the path climbs out of the repository from the moved file's old directory; it was \
             not rewritten",
        );
        return;
    };
    let updated = match refs::hit(
        moved.from,
        &relative.path,
        moved.from,
        literal.kind.module(),
    ) {
        Some(hit) => refs::retarget(moved.to, path, hit, moved.to, relative.bare),
        None => refs::rebase(moved.to, &resolved, &relative.path, relative.bare),
    };
    ledger.edit(at, range.0, range.1, updated);
}

/// Another script file's paths that named the moved file, retargeted.
fn importer_script(ledger: &mut Ledger, at: At<'_>, moved: &Moved<'_>) {
    for literal in &sites::scan(at.file, at.source).literals {
        importer_literal(ledger, at, literal, moved);
    }
}

fn importer_literal(ledger: &mut Ledger, at: At<'_>, literal: &Literal, moved: &Moved<'_>) {
    let (path, _) = refs::split_suffix(&literal.value);
    let range = (literal.start, literal.start + path.len());
    if !literal.fixed {
        if literal.kind != Kind::Text
            && refs::prefix_reaches(at.file, refs::fixed_prefix(&literal.value), moved.from)
        {
            ledger.note(
                at,
                Some((literal.start, literal.start + literal.value.len())),
                literal.kind.as_str(),
                &literal.value,
                "a computed path whose fixed part leads into the moved file's directory; it may \
                 name the moved file and was not rewritten",
            );
        }
        return;
    }
    let Some(relative) = refs::relative(path, refs::bare_is_relative(literal.kind)) else {
        if literal.kind.module() && names_moved_file(path, moved.from) {
            ledger.note(
                at,
                Some(range),
                literal.kind.as_str(),
                path,
                "this specifier is not a relative path, so it was not rewritten",
            );
        }
        return;
    };
    let module = literal.kind.module() || literal.kind == Kind::Text;
    let Some(hit) = refs::hit(at.file, &relative.path, moved.from, module) else {
        return;
    };
    if literal.kind == Kind::Text {
        if hit != refs::Hit::Index {
            ledger.note(
                at,
                Some(range),
                literal.kind.as_str(),
                path,
                "a string literal names the moved file outside any import, require, mock or URL \
                 position; it was not rewritten",
            );
        }
        return;
    }
    let updated = refs::retarget(at.file, path, hit, moved.to, relative.bare);
    ledger.edit(at, range.0, range.1, updated);
}

// ---------------------------------------------------------------------------------------------
// Documents, stylesheets and everything else the parser reads
// ---------------------------------------------------------------------------------------------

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
fn importer_other(ledger: &mut Ledger, at: At<'_>, moved: &Moved<'_>) {
    let Some(facts) = weavatrix_parse::extract_path(at.file, at.source) else {
        return;
    };
    let policy = policy(at.file);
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
        let Some(hit) = refs::hit(at.file, &relative.path, moved.from, true) else {
            continue;
        };
        let updated = refs::retarget(at.file, path, hit, moved.to, relative.bare);
        match (policy, located) {
            (Policy::Rewrite { .. }, Some((start, end))) => ledger.edit(at, start, end, updated),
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

/// The moved file's own parsed paths, rebased, and a note when it holds paths nobody parsed.
fn own_other(ledger: &mut Ledger, source: &str, moved: &Moved<'_>) {
    let at = At {
        file: moved.from,
        source,
    };
    let policy = policy(moved.from);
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
        let updated = match refs::hit(moved.from, &relative.path, moved.from, true) {
            Some(hit) => refs::retarget(moved.to, path, hit, moved.to, relative.bare),
            None => refs::rebase(moved.to, &resolved, &relative.path, relative.bare),
        };
        if updated == path {
            continue;
        }
        let located = locate(source, (import.span.start, import.span.end), path);
        match (policy, located) {
            (Policy::Rewrite { .. }, Some((start, end))) => ledger.edit(at, start, end, updated),
            _ => ledger.note(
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

// ---------------------------------------------------------------------------------------------
// The plan
// ---------------------------------------------------------------------------------------------

/// The old path written as text anywhere in the repository.
fn text_references(
    state: &RepositoryState,
    ledger: &mut Ledger,
    from: &str,
) -> text_refs::Coverage {
    let (found, coverage) = text_refs::search(state, from);
    for file in &found {
        let at = At {
            file: &file.file,
            source: &file.text,
        };
        for hit in &file.hits {
            ledger.note(
                at,
                Some((hit.start, hit.end)),
                "text",
                &hit.written,
                "the old path is written here as text; move_file does not rewrite text, so \
                 update it by hand if it names the moved file",
            );
        }
    }
    coverage
}

pub(super) fn move_file(state: &RepositoryState, arguments: &Value) -> Value {
    let from = arguments.get("from").and_then(Value::as_str);
    let to = arguments.get("to").and_then(Value::as_str);
    let (Some(from), Some(to)) = (from, to) else {
        return super::invalid_args("move_file", &["from", "to"]);
    };
    let root = state.root();
    let ends = match paths::settle(root, from, to) {
        Ok(ends) => ends,
        Err(refusal) => return refusal,
    };
    if ends.from == ends.to {
        return json!({
            "status": "NO_CHANGE",
            "reason": format!("{} is already at that path", ends.from),
        });
    }
    let Some(source) = read_source(root, &ends.from) else {
        return json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{}: the file is missing, too large, or not valid UTF-8", ends.from),
        });
    };
    if let Some(refusal) = support::refusal(&ends.from, &ends.to) {
        return refusal;
    }
    if let Err(refusal) = paths::check(root, &ends.from, &ends.to) {
        return refusal;
    }
    let moved = Moved {
        root,
        from: &ends.from,
        to: &ends.to,
    };
    let mut ledger = Ledger::default();
    if is_script(moved.from) {
        own_script(&mut ledger, &source, &moved);
    } else {
        own_other(&mut ledger, &source, &moved);
    }
    for file in candidate_files(state) {
        if file == moved.from {
            continue;
        }
        let Some(text) = read_source(root, &file) else {
            continue;
        };
        let at = At {
            file: &file,
            source: &text,
        };
        if is_script(&file) {
            importer_script(&mut ledger, at, &moved);
        } else {
            importer_other(&mut ledger, at, &moved);
        }
    }
    let coverage = text_references(state, &mut ledger, moved.from);
    answer(ledger, &ends, &source, &coverage)
}

fn answer(
    ledger: Ledger,
    ends: &paths::Ends,
    source: &str,
    coverage: &text_refs::Coverage,
) -> Value {
    let Ledger {
        mut rewrites,
        findings,
        hashes,
    } = ledger;
    rewrites.sort_by(|left, right| (&left.file, left.start).cmp(&(&right.file, right.start)));
    let mut builder = PlanBuilder::new("move_file");
    for change in &rewrites {
        let Some(hash) = hashes.get(&change.file) else {
            continue;
        };
        builder = builder.file(&change.file, hash).edit(
            change.line,
            change.start_char,
            change.line,
            change.end_char,
            change.before.clone(),
            change.after.clone(),
            "EXTRACTED",
        );
    }
    builder = builder.rename(&ends.from, &ends.to, &sha256_of(source));
    let importers = rewrites
        .iter()
        .filter(|change| change.file != ends.from)
        .map(|change| change.file.as_str())
        .collect::<BTreeSet<_>>();
    let mut uncertain = findings
        .into_iter()
        .map(|finding| finding.entry)
        .collect::<Vec<_>>();
    if coverage.truncated {
        uncertain.push(json!({
            "kind": "text",
            "reason": "the text search stopped before it had seen every file; the rest were not \
                       searched for the old path",
        }));
    }
    for file in &coverage.unread {
        uncertain.push(json!({
            "file": file,
            "kind": "text",
            "reason": "too large or unreadable to search for the old path",
        }));
    }
    json!({
        "status": "PLANNED",
        "completeness": if uncertain.is_empty() { "COMPLETE" } else { "PARTIAL" },
        "move": {"from": ends.from, "to": ends.to},
        "specifierEdits": rewrites.len(),
        "importers": importers,
        "plan": builder.build(),
        "uncertainReferences": uncertain,
        "textSearch": {"files": coverage.files, "truncated": coverage.truncated},
        "warnings": ends.notes,
        "next": "review uncertainReferences (each is a reference left as written), then apply \
                 with apply_edit_plan (preview -> confirm). The plan renames the file and \
                 rewrites its paths in the same transaction.",
    })
}
