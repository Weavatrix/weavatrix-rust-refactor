//! Relocating a file: every path that names it, or that it wrote, rewritten or reported.
//!
//! Two directions have to be handled and they are easy to confuse. The moved file's own paths
//! were written from its old directory and now resolve from the new one; every path elsewhere
//! that pointed at the old location has to point at the new one. Missing either leaves a
//! repository that looks refactored and does not build.
//!
//! `COMPLETE` means every reference was rewritten. A JavaScript or TypeScript file is read
//! token by token ([`sites`]): `import`/`export ... from`, `import()`, `require()`,
//! `require.resolve()`, `import.meta.resolve()`, `new URL(..., import.meta.url)`, test-runner
//! module paths (`vi.mock`, `jest.requireActual<T>`, ...) and `JSDoc` type imports, each with its
//! `?query` or `#hash` suffix kept, its extension style kept (`./core`, `./core.js` for
//! `core.ts`), and a directory import of a moved `index` file followed. Links in documents and
//! `@import`/`@use` in stylesheets (Sass partials included) are rewritten from the parser's
//! facts ([`documents`]).
//!
//! A path names the moved file only when a resolver would find the moved file for it before
//! anything else on disk ([`refs`]): `./Button` beside `Button.jsx` does not name
//! `Button.css`. A rewritten path is checked the same way against the tree as it will be after
//! the move. Anything that could name the file but cannot be rewritten exactly keeps the plan
//! `PARTIAL` and is listed in `uncertainReferences`: a path resolvers disagree on, a
//! non-relative specifier that ends in the file's name, a computed path, a string literal that
//! names the file outside an import position, an expression in the moved file that resolves
//! against its own location (`__dirname`, `import.meta.url`), a path in a shell script or another
//! language, a file that is not UTF-8 or too large to read, and the old path written as text
//! anywhere in the repository ([`text_refs`]): CI workflows, package scripts, Dockerfiles,
//! documentation.
//!
//! The destination is settled first ([`paths`]), and sources whose module system needs more than
//! a path change are refused ([`support`]).

mod documents;
mod ledger;
mod paths;
mod refs;
mod scripts;
mod sites;
mod support;
mod text_refs;

use super::move_imports::is_script;
use crate::evidence::read_source;
use crate::plan::{PlanBuilder, sha256_of};
use blazingly_json::{Value, json};
use ledger::{At, Ledger};
use refs::{Naming, Resolver};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use weavatrix_refactor_plan::portable_path_key;
use weavatrix_rust::{NodeKind, RepositoryState};

/// The largest file the reference scan reads, as [`read_source`] does.
const MAX_SCAN_BYTES: u64 = 4 * 1024 * 1024;

/// The largest file searched for the moved file's name when it is too large to scan.
const MAX_PROBE_BYTES: u64 = 16 * 1024 * 1024;

/// The move being planned.
struct Moved<'a> {
    root: &'a Path,
    from: &'a str,
    to: &'a str,
}

impl Moved<'_> {
    /// Whether a repository file is on disk now.
    fn exists(&self, path: &str) -> bool {
        self.root.join(path).is_file()
    }

    /// Whether a repository file will be on disk once the move is applied, the moved file
    /// itself aside.
    fn exists_after(&self, path: &str) -> bool {
        portable_path_key(path) != portable_path_key(self.from) && self.exists(path)
    }

    /// How `path`, written in `reader`, names the moved file now.
    fn names(&self, reader: &str, path: &str, rules: Resolver) -> Naming {
        let exists = |candidate: &str| self.exists(candidate);
        refs::names(&exists, reader, path, self.from, rules)
    }

    /// Whether `written`, read from `reader` after the move, names the moved file at its new
    /// path before anything else on disk.
    fn confirm(
        &self,
        reader: &str,
        written: &str,
        bare: bool,
        rules: Resolver,
    ) -> Result<(), String> {
        let Some(relative) = refs::relative(written, bare) else {
            return Err(format!(
                "the rewritten path {written} could not be checked, so it was not rewritten"
            ));
        };
        let exists = |candidate: &str| self.exists_after(candidate);
        match refs::names(&exists, reader, &relative.path, self.to, rules) {
            Naming::Yes(_) => Ok(()),
            Naming::Ambiguous(rivals) => Err(format!(
                "rewritten to {written} it would name the moved file or {}, depending on the \
                 resolver; it was not rewritten",
                rivals.join(" or ")
            )),
            Naming::No => Err(format!(
                "rewritten to {written} it would name another file, which a resolver finds \
                 before the moved file at its new path; it was not rewritten"
            )),
        }
    }
}

/// A path that may name the moved file, where it is written.
struct Site<'a> {
    at: At<'a>,
    range: (usize, usize),
    kind: &'a str,
    /// The path as written, its suffix excluded.
    path: &'a str,
    /// It was written without `./`.
    bare: bool,
    rules: Resolver,
    /// The file the path is read from once the move is applied.
    reader: &'a str,
}

/// Rewrites a path that names the moved file, or reports it when the rewrite cannot be proven.
fn follow(ledger: &mut Ledger, site: &Site<'_>, naming: Naming, moved: &Moved<'_>) {
    match naming {
        Naming::No => {}
        Naming::Ambiguous(rivals) => ledger.note(
            site.at,
            Some(site.range),
            site.kind,
            site.path,
            &format!(
                "this path names the moved file or {}, depending on the resolver and its \
                 configuration (TypeScript, Node, a bundler's extension order); it was not \
                 rewritten",
                rivals.join(" or ")
            ),
        ),
        Naming::Yes(hit) => {
            let updated = refs::retarget(site.reader, site.path, hit, moved.to, site.bare);
            match moved.confirm(site.reader, &updated, site.bare, site.rules) {
                Ok(()) => ledger.edit(site.at, site.range.0, site.range.1, updated),
                Err(reason) => {
                    ledger.note(site.at, Some(site.range), site.kind, site.path, &reason);
                }
            }
        }
    }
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

/// Text every path that names the moved file contains: its name up to the first dot (without a
/// Sass partial's `_`), and for an `index` file its directory's name.
fn needles(from: &str) -> Vec<String> {
    let name = from.rsplit('/').next().unwrap_or(from);
    let base = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_start_matches('_');
    let mut found = vec![if base.is_empty() { name } else { base }.to_owned()];
    if base == "index"
        && let Some(directory) = refs::parent(from).rsplit('/').next()
        && !directory.is_empty()
    {
        found.push(directory.to_owned());
    }
    found
}

/// A candidate file as the reference scan reads it.
enum Source {
    Text(String),
    /// Not valid UTF-8, decoded lossily: its offsets cannot be edited.
    Lossy(String),
    /// Larger than the scan reads; `true` when it mentions the moved file's name.
    TooLarge(bool),
    /// Missing or unreadable; the text search reports an unreadable file.
    Gone,
}

fn read_candidate(root: &Path, file: &str, needles: &[String]) -> Source {
    let path = root.join(file);
    let Ok(metadata) = fs::metadata(&path) else {
        return Source::Gone;
    };
    if !metadata.is_file() {
        return Source::Gone;
    }
    if metadata.len() > MAX_SCAN_BYTES {
        // Past the probe limit the text search reports the file as unread.
        let mentions = metadata.len() <= MAX_PROBE_BYTES
            && fs::read(&path).is_ok_and(|bytes| {
                let text = String::from_utf8_lossy(&bytes);
                needles.iter().any(|needle| text.contains(needle.as_str()))
            });
        return Source::TooLarge(mentions);
    }
    let Ok(bytes) = fs::read(&path) else {
        return Source::Gone;
    };
    match String::from_utf8(bytes) {
        Ok(text) => Source::Text(text),
        Err(error) => Source::Lossy(String::from_utf8_lossy(error.as_bytes()).into_owned()),
    }
}

fn scan_importer(ledger: &mut Ledger, at: At<'_>, moved: &Moved<'_>) {
    if is_script(at.file) {
        scripts::importer(ledger, at, moved);
    } else {
        documents::importer(ledger, at, moved);
    }
}

/// Every other file's paths that named the moved file.
fn importers(state: &RepositoryState, ledger: &mut Ledger, moved: &Moved<'_>) {
    let needles = needles(moved.from);
    for file in candidate_files(state) {
        if file == moved.from {
            continue;
        }
        match read_candidate(moved.root, &file, &needles) {
            Source::Text(text) => scan_importer(
                ledger,
                At {
                    file: &file,
                    source: &text,
                },
                moved,
            ),
            Source::Lossy(text) => {
                let at = At {
                    file: &file,
                    source: &text,
                };
                let mut scan = Ledger::default();
                scan_importer(&mut scan, at, moved);
                ledger.absorb_unwritable(
                    at,
                    scan,
                    "the file is not valid UTF-8, so this path to the moved file was not \
                     rewritten; convert the file to UTF-8 and plan again, or edit it by hand",
                );
            }
            Source::TooLarge(true) => ledger.note(
                At {
                    file: &file,
                    source: "",
                },
                None,
                "unread",
                "",
                "the file is too large to read for references and mentions the moved file's \
                 name; a path in it was not checked",
            ),
            Source::TooLarge(false) | Source::Gone => {}
        }
    }
}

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
    let Some(source) = read_source(root, &ends.from) else {
        return json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{}: the file is missing, too large, or not valid UTF-8", ends.from),
        });
    };
    if ends.from == ends.to {
        return json!({
            "status": "NO_CHANGE",
            "reason": format!("{} is already at that path", ends.from),
        });
    }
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
        scripts::own(&mut ledger, &source, &moved);
    } else {
        documents::own(&mut ledger, &source, &moved);
    }
    importers(state, &mut ledger, &moved);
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
