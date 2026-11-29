//! The old path written as text: CI workflows, package scripts, shell and `PowerShell` scripts,
//! Dockerfiles, Makefiles, documentation.
//!
//! None of these is an import, and a move that leaves `node scripts/pack.mjs` in a workflow
//! breaks the build as surely as a stale import does. Every text file of the repository is
//! searched for the moved file's repository-relative path (with `/` or `\`), and for the path
//! relative to the searching file where that differs (`../scripts/pack.mjs` from `docs/`). Each
//! hit is reported, never rewritten: in prose or a command line the same text can mean
//! something else, so the person reviewing the plan decides.
//!
//! A hit has to stand on its own: `other/scripts/pack.mjs` and `scripts/pack.mjs.bak` do not
//! name `scripts/pack.mjs`. A `./` in front, or a variable expansion (`${{ github.workspace }}/`,
//! `$ROOT/`, `%ROOT%\`), still does, and so does the script's own directory in front of a path
//! relative to it (`$PSScriptRoot\..\`, `$(dirname "$0")/../`, `%~dp0..\`).
//!
//! The files are the scanner's (which honour `.gitignore`) plus a walk of the tree that also
//! reaches what the scanner skips, such as `.github/`. The walk skips version-control and tool
//! state, dependency and build caches, and the plain names, root-anchored paths and `*.ext`
//! patterns of the root `.gitignore` (none of them when it has a `!` negation, so a file is
//! never hidden by a rule a negation could undo). UTF-16 text (what Windows `PowerShell` 5.1
//! writes by default) is decoded; other binary files are skipped. A text file too large to
//! search is reported, and the plan stays partial.

use crate::evidence::read_source;
use crate::specifier::between;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use weavatrix_rust::{NodeKind, RepositoryState};

/// Directory entries the walk visits before it stops and says so.
const MAX_ENTRIES: usize = 100_000;

/// The largest text file searched; a larger one is reported as unread.
const MAX_TEXT_BYTES: u64 = 16 * 1024 * 1024;

/// How many leading bytes decide whether a file is binary.
const BINARY_PROBE: usize = 8_000;

/// Names never walked, wherever they are, compared without case.
const SKIPPED: [&str; 24] = [
    ".git",
    ".hg",
    ".svn",
    ".weavatrix",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".gradle",
    ".cache",
    ".idea",
    ".vs",
    ".yarn",
    ".pnpm-store",
    ".terraform",
];

/// One occurrence of the old path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TextHit {
    pub(super) start: usize,
    pub(super) end: usize,
    /// The path as it is written there.
    pub(super) written: String,
}

/// The occurrences in one file, with the text they were found in.
#[derive(Debug)]
pub(super) struct Found {
    pub(super) file: String,
    pub(super) text: String,
    pub(super) hits: Vec<TextHit>,
}

/// What the search covered.
#[derive(Debug, Default)]
pub(super) struct Coverage {
    pub(super) files: usize,
    /// The walk stopped before seeing every file.
    pub(super) truncated: bool,
    /// Text files too large to search, or present and unreadable.
    pub(super) unread: Vec<String>,
}

/// Every occurrence of the old path `from`, as text, in every text file.
pub(super) fn search(state: &RepositoryState, from: &str) -> (Vec<Found>, Coverage) {
    let mut coverage = Coverage::default();
    let mut files = state
        .scan_report()
        .files
        .iter()
        .map(|file| file.relative.replace('\\', "/"))
        .chain(
            state
                .graph()
                .nodes()
                .iter()
                .filter(|node| node.kind == NodeKind::File)
                .map(|node| node.label.replace('\\', "/")),
        )
        .collect::<BTreeSet<_>>();
    files.extend(walk(state.root(), &mut coverage.truncated));
    let mut hits = Vec::new();
    for file in files {
        if file.is_empty() || reserved(&file) {
            continue;
        }
        let text = match read_text(state.root(), &file) {
            Text::Readable(text) => text,
            Text::Unread => {
                coverage.unread.push(file);
                continue;
            }
            Text::Skip => continue,
        };
        coverage.files += 1;
        let found = occurrences(&file, &text, from);
        if !found.is_empty() {
            hits.push(Found {
                file,
                text,
                hits: found,
            });
        }
    }
    (hits, coverage)
}

/// The occurrences of `from` in one file's `text`.
pub(super) fn occurrences(file: &str, text: &str, from: &str) -> Vec<TextHit> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for (pattern, dotted) in patterns(file, from) {
        let mut offset = 0;
        while let Some(at) = text.get(offset..).and_then(|rest| rest.find(&pattern)) {
            let start = offset + at;
            let end = start + pattern.len();
            offset = start + 1;
            if stands_alone(text, start, end, dotted) && seen.insert(start) {
                found.push(TextHit {
                    start,
                    end,
                    written: pattern.clone(),
                });
            }
        }
    }
    found.sort_by_key(|hit| hit.start);
    // A hit inside a longer one (the repository path inside `./scripts/x`) is the same site.
    let mut kept: Vec<TextHit> = Vec::new();
    for hit in found {
        if kept.last().is_some_and(|last| hit.start < last.end) {
            continue;
        }
        kept.push(hit);
    }
    kept
}

/// The ways `file` can write `from`: the repository path with either separator, and the path
/// relative to `file` when it differs. `true` marks a pattern that starts with `.`.
fn patterns(file: &str, from: &str) -> Vec<(String, bool)> {
    let mut patterns = vec![(from.to_owned(), false)];
    if from.contains('/') {
        patterns.push((from.replace('/', "\\"), false));
    }
    let relative = between(file, from);
    if relative != format!("./{from}") {
        patterns.push((relative.replace('/', "\\"), true));
        if let Some(rest) = relative.strip_prefix("./")
            && rest.contains('/')
        {
            patterns.push((rest.to_owned(), false));
        }
        patterns.push((relative, true));
    }
    let mut unique = BTreeSet::new();
    patterns.retain(|(pattern, _)| unique.insert(pattern.clone()));
    patterns
}

fn path_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-' | '.' | '/' | '\\')
}

/// Whether `text[start..end]` is a whole path rather than part of a longer one.
///
/// A path may follow a variable expansion that ends in a directory: `${{ x }}/path`,
/// `$(pwd)/path`, `%ROOT%\path`, `$ROOT/path`, and for a path relative to the script itself
/// `$PSScriptRoot\..\path`, `$(dirname "$0")/../path`, `${BASH_SOURCE%/*}/../path` and cmd's
/// `%~dp0..\path`. A plain `./` may precede the repository path.
fn stands_alone(text: &str, start: usize, end: usize, dotted: bool) -> bool {
    let after = text.get(end..).unwrap_or_default();
    let mut tail = after.chars();
    let ends = match tail.next() {
        None => true,
        Some('.') => tail.next().is_none_or(|next| !next.is_alphanumeric()),
        Some(next) => !next.is_alphanumeric() && !matches!(next, '_' | '-' | '/' | '\\'),
    };
    if !ends {
        return false;
    }
    let head = text.get(..start).unwrap_or_default();
    let Some(before) = head.chars().next_back() else {
        return true;
    };
    if !path_character(before) {
        return true;
    }
    if !matches!(before, '/' | '\\') {
        // cmd's `%~dp0` ends with its own separator.
        return head.ends_with("%~dp0");
    }
    let head = head.get(..head.len() - 1).unwrap_or_default();
    if !dotted && head.ends_with('.') {
        let rest = head.get(..head.len() - 1).unwrap_or_default();
        return rest.chars().next_back().is_none_or(|c| !path_character(c));
    }
    expansion_ends(head)
}

/// Whether `head` ends with a variable or command expansion: `}`, `)`, `%`, or `$NAME`
/// (`$env:NAME` included).
fn expansion_ends(head: &str) -> bool {
    match head.chars().next_back() {
        Some('}' | ')' | '%') => true,
        Some(_) => {
            let run = head
                .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_' || c == ':')
                .chars()
                .next_back();
            run == Some('$')
        }
        None => false,
    }
}

fn reserved(path: &str) -> bool {
    path.split('/').any(|segment| {
        SKIPPED
            .iter()
            .any(|skipped| skipped.eq_ignore_ascii_case(segment))
    })
}

enum Text {
    Readable(String),
    Unread,
    Skip,
}

fn read_text(root: &Path, path: &str) -> Text {
    let full = root.join(path);
    let Ok(metadata) = fs::metadata(&full) else {
        return Text::Skip;
    };
    if !metadata.is_file() {
        return Text::Skip;
    }
    if metadata.len() > MAX_TEXT_BYTES {
        return Text::Unread;
    }
    let Ok(bytes) = fs::read(&full) else {
        return Text::Unread;
    };
    if let Some(text) = utf16(&bytes) {
        return Text::Readable(text);
    }
    if bytes.iter().take(BINARY_PROBE).any(|byte| *byte == 0) {
        return Text::Skip;
    }
    Text::Readable(
        String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
    )
}

/// The text of a UTF-16 file: one with a byte-order mark, or one whose leading bytes are
/// mostly ASCII characters with a zero high byte (Windows `PowerShell` 5.1 writes it by
/// default). Anything else is `None`.
fn utf16(bytes: &[u8]) -> Option<String> {
    let (little, body) = match bytes {
        [0xFF, 0xFE, rest @ ..] => (true, rest),
        [0xFE, 0xFF, rest @ ..] => (false, rest),
        _ => {
            let probe = bytes.get(..BINARY_PROBE.min(bytes.len() & !1))?;
            let pairs = probe.len() / 2;
            if pairs < 2 {
                return None;
            }
            let zeros = |parity: usize| {
                probe
                    .iter()
                    .skip(parity)
                    .step_by(2)
                    .filter(|byte| **byte == 0)
                    .count()
            };
            let (even, odd) = (zeros(0), zeros(1));
            if odd * 10 >= pairs * 7 && even * 20 <= pairs {
                (true, bytes)
            } else if even * 10 >= pairs * 7 && odd * 20 <= pairs {
                (false, bytes)
            } else {
                return None;
            }
        }
    };
    let units = body
        .chunks_exact(2)
        .map(|pair| {
            let bytes = [pair[0], pair[1]];
            if little {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            }
        })
        .collect::<Vec<_>>();
    Some(String::from_utf16_lossy(&units))
}

/// Repository-relative paths of the files under `root`, honouring [`SKIPPED`] and the simple
/// rules of the root `.gitignore`.
fn walk(root: &Path, truncated: &mut bool) -> Vec<String> {
    let ignore = Ignore::load(root);
    let mut files = Vec::new();
    let mut entries = 0_usize;
    let mut pending = vec![(root.to_path_buf(), String::new())];
    while let Some((directory, relative)) = pending.pop() {
        let Ok(listing) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in listing.flatten() {
            entries += 1;
            if entries > MAX_ENTRIES {
                *truncated = true;
                return files;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if reserved(&name) || kind.is_symlink() || ignore.excludes(&path, &name) {
                continue;
            }
            if kind.is_dir() {
                pending.push((entry.path(), path));
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    files
}

/// The rules of the root `.gitignore` a walk applies exactly: plain names, root-anchored paths
/// and `*.ext`. A file with any `!` negation applies none.
#[derive(Debug, Default)]
struct Ignore {
    names: Vec<String>,
    anchored: Vec<String>,
    suffixes: Vec<String>,
}

impl Ignore {
    fn load(root: &Path) -> Self {
        read_source(root, ".gitignore").map_or_else(Self::default, |text| Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        let mut ignore = Self::default();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('!') {
                return Self::default();
            }
            let pattern = line.trim_start_matches("**/").trim_end_matches('/');
            if let Some(suffix) = pattern.strip_prefix('*')
                && suffix.starts_with('.')
                && !suffix.contains(['*', '?', '[', '/'])
            {
                ignore.suffixes.push(suffix.to_owned());
            } else if pattern.is_empty() || pattern.contains(['*', '?', '[']) {
                // A glob this walk cannot apply exactly: the files are searched.
            } else if let Some(anchored) = pattern.strip_prefix('/') {
                ignore.anchored.push(anchored.to_owned());
            } else if pattern.contains('/') {
                ignore.anchored.push(pattern.to_owned());
            } else {
                ignore.names.push(pattern.to_owned());
            }
        }
        ignore
    }

    fn excludes(&self, path: &str, name: &str) -> bool {
        self.names.iter().any(|ignored| ignored == name)
            || self
                .suffixes
                .iter()
                .any(|suffix| name.ends_with(suffix.as_str()))
            || self.anchored.iter().any(|anchored| {
                path == anchored
                    || path
                        .strip_prefix(anchored.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Ignore, occurrences, utf16};

    fn written(file: &str, text: &str) -> Vec<String> {
        occurrences(file, text, "scripts/pack.mjs")
            .into_iter()
            .map(|hit| hit.written)
            .collect()
    }

    #[test]
    fn a_whole_path_is_a_hit_and_a_longer_one_is_not() {
        assert_eq!(
            written("ci.yml", "run: node scripts/pack.mjs\n"),
            ["scripts/pack.mjs"]
        );
        assert_eq!(
            written("ci.yml", "node ./scripts/pack.mjs"),
            ["scripts/pack.mjs"]
        );
        assert_eq!(
            written("ci.yml", "node ${{ github.workspace }}/scripts/pack.mjs"),
            ["scripts/pack.mjs"]
        );
        assert_eq!(
            written("a.ps1", "node .\\scripts\\pack.mjs"),
            ["scripts\\pack.mjs"]
        );
        assert_eq!(
            written("a.ps1", "node $ROOT/scripts/pack.mjs."),
            ["scripts/pack.mjs"]
        );
        assert_eq!(
            written("docs/a.md", "[x](../scripts/pack.mjs)"),
            ["../scripts/pack.mjs"]
        );
        assert!(written("a.txt", "other/scripts/pack.mjs").is_empty());
        assert!(written("a.txt", "scripts/pack.mjs.bak").is_empty());
        assert!(written("a.txt", "scripts/pack.mjsx").is_empty());
        assert!(written("docs/a.md", "../../scripts/pack.mjs").is_empty());
    }

    #[test]
    fn a_path_relative_to_the_script_directory_is_a_hit() {
        assert_eq!(
            written(
                "tools/release.ps1",
                "node \"$PSScriptRoot\\..\\scripts\\pack.mjs\""
            ),
            ["..\\scripts\\pack.mjs"]
        );
        assert_eq!(
            written(
                "tools/release.sh",
                "node \"$(dirname \"$0\")/../scripts/pack.mjs\""
            ),
            ["../scripts/pack.mjs"]
        );
        assert_eq!(
            written(
                "tools/release.sh",
                "node \"${BASH_SOURCE%/*}/../scripts/pack.mjs\""
            ),
            ["../scripts/pack.mjs"]
        );
        assert_eq!(
            written("tools/release.cmd", "node %~dp0..\\scripts\\pack.mjs"),
            ["..\\scripts\\pack.mjs"]
        );
        assert!(written("tools/a.sh", "node docs/../scripts/pack.mjs").is_empty());
    }

    #[test]
    fn utf16_text_is_decoded_and_binary_is_not() {
        let mut marked = vec![0xFF, 0xFE];
        let mut bare = Vec::new();
        for unit in "node scripts\\pack.mjs\r\n".encode_utf16() {
            marked.extend_from_slice(&unit.to_le_bytes());
            bare.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            utf16(&marked).as_deref(),
            Some("node scripts\\pack.mjs\r\n")
        );
        assert_eq!(utf16(&bare).as_deref(), Some("node scripts\\pack.mjs\r\n"));
        assert_eq!(utf16(&[0x89, b'P', b'N', b'G', 0, 0, 0, 13, 1, 2]), None);
        assert_eq!(utf16(b"plain text"), None);
    }

    #[test]
    fn a_negation_turns_every_ignore_rule_off() {
        let ignore = Ignore::parse("/dist\n*.log\nscratch/\nsrc/*.tmp\n");
        assert!(ignore.excludes("dist", "dist"));
        assert!(ignore.excludes("a/run.log", "run.log"));
        assert!(ignore.excludes("x/scratch", "scratch"));
        assert!(!ignore.excludes("src/a.tmp", "a.tmp"));
        assert!(!Ignore::parse("/dist\n!keep\n").excludes("dist", "dist"));
    }
}
