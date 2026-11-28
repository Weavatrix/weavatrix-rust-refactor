//! Matches in files the graph does not index.
//!
//! The plan only ever edits indexed files. A manifest, a lock file, a text note or a source file
//! the indexer could not read still holds text the caller may mean to change — a version bump
//! that misses `Cargo.toml` or `.cargo/config.toml` is not "complete". Those files are searched
//! here and reported by name, never edited, so a plan that leaves them behind says `PARTIAL`.
//!
//! The walk skips version-control and tool state (`.git`, `.hg`, `.svn`, `.weavatrix`, at any
//! depth), build output (`target`, `node_modules`) and the caches and environments tools
//! regenerate (`.venv`, `.mypy_cache`, `.next`, ...). Other dot-directories and dotfiles are
//! searched. Of the root `.gitignore` it applies plain names, root-anchored paths and `*.ext`
//! patterns, except a rule a `!` negation could override: over-reporting a file keeps a plan
//! `PARTIAL`, hiding one would make it wrongly `COMPLETE`. A file with a NUL byte near its start
//! is binary and skipped; any other file is searched, as UTF-8 or, when it is not (a Latin-1
//! `.properties` file), with its other bytes replaced. A file too large to search is reported.

use super::sites::{in_scope, is_reserved};
use crate::evidence::read_source;
use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use weavatrix_rust::RepositoryState;

/// Directory entries the walk visits before it stops and says so.
const MAX_ENTRIES: usize = 100_000;

/// The largest file outside the index the walk searches; a larger text file is reported.
const MAX_OUTSIDE_BYTES: u64 = 32 * 1024 * 1024;

/// How many leading bytes decide whether a file is binary.
const BINARY_PROBE: usize = 8_000;

/// Names never walked, wherever they are, compared without case.
const SKIPPED_NAMES: [&str; 28] = [
    ".git",
    ".hg",
    ".svn",
    ".weavatrix",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    ".tox",
    ".nox",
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
    ".dart_tool",
    ".angular",
    ".docusaurus",
];

/// What lies outside the index.
#[derive(Debug, Default)]
pub(super) struct Outside {
    /// Files with at least one match, and how many.
    pub matched: Vec<(String, usize)>,
    /// Files that could not be searched: source files the scanner selected and could not read,
    /// and text files too large or unreadable.
    pub unreadable: Vec<String>,
    /// The walk stopped at [`MAX_ENTRIES`] before seeing every file.
    pub truncated: bool,
}

impl Outside {
    /// Nothing outside the index could hold a match.
    pub(super) fn is_clear(&self) -> bool {
        self.matched.is_empty() && self.unreadable.is_empty() && !self.truncated
    }
}

/// Searches every file in scope that `indexed` does not list.
pub(super) fn collect(
    state: &RepositoryState,
    regex: &Regex,
    prefix: Option<&str>,
    indexed: &[String],
) -> Outside {
    let indexed = indexed.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let mut outside = Outside::default();
    let mut seen = BTreeSet::new();
    for file in &state.scan_report().files {
        let path = file.relative.replace('\\', "/");
        if indexed.contains(path.as_str()) || is_reserved(&path) || !in_scope(&path, prefix) {
            continue;
        }
        match read_source(state.root(), &path) {
            Some(source) => record(&mut outside, regex, &path, &source),
            None => outside.unreadable.push(path.clone()),
        }
        seen.insert(path);
    }
    let mut walk = Walk {
        root: state.root(),
        ignore: RootIgnore::load(state.root()),
        prefix,
        entries: 0,
    };
    for path in walk.files(&mut outside.truncated) {
        if indexed.contains(path.as_str()) || seen.contains(&path) {
            continue;
        }
        match read_text(state.root(), &path) {
            Text::Readable(source) => record(&mut outside, regex, &path, &source),
            Text::Unsearched => outside.unreadable.push(path),
            Text::Binary | Text::Gone => {}
        }
    }
    outside.matched.sort();
    outside.unreadable.sort();
    outside
}

fn record(outside: &mut Outside, regex: &Regex, path: &str, source: &str) {
    let matches = regex
        .find_iter(source)
        .filter(|found| !found.is_empty())
        .count();
    if matches > 0 {
        outside.matched.push((path.to_owned(), matches));
    }
}

/// One file outside the index, as the search sees it.
enum Text {
    Readable(String),
    Binary,
    /// Too large to search, or present and unreadable.
    Unsearched,
    /// Gone since the walk listed it.
    Gone,
}

fn read_text(root: &Path, path: &str) -> Text {
    let full = root.join(path);
    let Ok(metadata) = fs::metadata(&full) else {
        return Text::Gone;
    };
    if metadata.len() > MAX_OUTSIDE_BYTES {
        let mut head = [0_u8; BINARY_PROBE];
        let read = fs::File::open(&full).and_then(|mut file| file.read(&mut head));
        return match read {
            Ok(length) if is_binary(head.get(..length).unwrap_or_default()) => Text::Binary,
            _ => Text::Unsearched,
        };
    }
    let Ok(bytes) = fs::read(&full) else {
        return Text::Unsearched;
    };
    if is_binary(&bytes) {
        return Text::Binary;
    }
    Text::Readable(
        String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
    )
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_PROBE).any(|byte| *byte == 0)
}

fn skipped(name: &str) -> bool {
    SKIPPED_NAMES
        .iter()
        .any(|skipped| skipped.eq_ignore_ascii_case(name))
}

struct Walk<'a> {
    root: &'a Path,
    ignore: RootIgnore,
    prefix: Option<&'a str>,
    entries: usize,
}

impl Walk<'_> {
    /// Repository-relative paths of the files in scope, depth first.
    fn files(&mut self, truncated: &mut bool) -> Vec<String> {
        let mut files = Vec::new();
        let mut pending = vec![(self.root.to_path_buf(), String::new())];
        while let Some((directory, relative)) = pending.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                self.entries += 1;
                if self.entries > MAX_ENTRIES {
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
                if skipped(&name) || kind.is_symlink() || self.ignore.matches(&path, &name) {
                    continue;
                }
                if kind.is_dir() {
                    if self.descends(&path) {
                        pending.push((entry.path(), path));
                    }
                } else if kind.is_file() && in_scope(&path, self.prefix) {
                    files.push(path);
                }
            }
        }
        files
    }

    fn descends(&self, path: &str) -> bool {
        self.prefix.is_none_or(|prefix| {
            path.starts_with(prefix) || prefix.starts_with(&format!("{path}/"))
        })
    }
}

/// One `.gitignore` rule a walk can apply exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    /// A plain name, at any depth.
    Name(String),
    /// A path from the root.
    Anchored(String),
    /// `*.ext`, at any depth.
    Suffix(String),
}

impl Rule {
    /// The rule a line spells, or `None` for a glob this walk cannot apply exactly (the file
    /// is then searched).
    fn parse(line: &str) -> Option<Self> {
        let pattern = line.trim_start_matches("**/").trim_end_matches('/');
        if let Some(suffix) = pattern.strip_prefix('*')
            && suffix.starts_with('.')
            && !suffix.contains(['*', '?', '[', '/'])
        {
            return Some(Self::Suffix(suffix.to_owned()));
        }
        if pattern.is_empty() || pattern.contains(['*', '?', '[']) {
            return None;
        }
        Some(if let Some(anchored) = pattern.strip_prefix('/') {
            Self::Anchored(anchored.to_owned())
        } else if pattern.contains('/') {
            Self::Anchored(pattern.to_owned())
        } else {
            Self::Name(pattern.to_owned())
        })
    }

    fn excludes(&self, path: &str, name: &str) -> bool {
        match self {
            Self::Name(ignored) => ignored == name,
            Self::Suffix(suffix) => name.ends_with(suffix.as_str()),
            Self::Anchored(anchored) => {
                path == anchored
                    || path
                        .strip_prefix(anchored.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            }
        }
    }

    /// Whether the negation `!negation` (no glob) could re-include a path this rule excludes.
    /// Git cannot re-include a file whose parent directory is excluded, so only a rule that
    /// excludes the negated path itself is overridden.
    fn overridden_by(&self, negation: &str) -> bool {
        let floating = !negation.contains('/');
        let anchored = negation.trim_start_matches('/');
        let name = anchored.rsplit('/').next().unwrap_or(anchored);
        self.excludes(anchored, name)
            || (floating
                && matches!(self, Self::Anchored(path) if path.rsplit('/').next() == Some(name)))
    }
}

/// The part of the root `.gitignore` a walk can apply without a full matcher.
#[derive(Debug, Default)]
struct RootIgnore {
    rules: Vec<Rule>,
}

impl RootIgnore {
    fn load(root: &Path) -> Self {
        read_source(root, ".gitignore").map_or_else(Self::default, |text| Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        let mut rules = Vec::new();
        let mut negations = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(negation) = line.strip_prefix('!') {
                let negation = negation.trim_start_matches("**/").trim_end_matches('/');
                if !negation.is_empty() {
                    negations.push(negation.to_owned());
                }
            } else if let Some(rule) = Rule::parse(line) {
                rules.push(rule);
            }
        }
        // A glob negation could re-include almost anything: apply no rule at all.
        if negations
            .iter()
            .any(|negation| negation.contains(['*', '?', '[']))
        {
            return Self::default();
        }
        rules.retain(|rule| {
            !negations
                .iter()
                .any(|negation| rule.overridden_by(negation))
        });
        Self { rules }
    }

    fn matches(&self, path: &str, name: &str) -> bool {
        self.rules.iter().any(|rule| rule.excludes(path, name))
    }
}

/// The files a walk of `root` would search, sorted, for tests that have no graph.
#[cfg(test)]
fn walk_files(root: &Path, prefix: Option<&str>) -> Vec<String> {
    let mut walk = Walk {
        root,
        ignore: RootIgnore::load(root),
        prefix,
        entries: 0,
    };
    let mut truncated = false;
    let mut files = walk.files(&mut truncated);
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::{RootIgnore, Text, read_text, walk_files};
    use crate::test_support::{fixture_repository, remove_fixture_path};

    #[test]
    fn the_walk_skips_tool_state_build_output_and_simple_gitignore_entries() {
        let root = fixture_repository(
            "bulk-outside-walk",
            &[
                (".gitignore", "/dist\n*.log\nscratch/\n# comment\n"),
                ("Cargo.toml", "x"),
                ("notes/a.txt", "x"),
                ("notes/run.log", "x"),
                ("dist/bundle.js", "x"),
                ("scratch/tmp.txt", "x"),
                ("target/debug/out.txt", "x"),
                (".weavatrix/worktree/undo.json", "x"),
                ("child/.weavatrix/worktree/undo.json", "x"),
                ("child/.git/HEAD", "x"),
                (".venv/lib/site.py", "x"),
                (".cargo/config.toml", "x"),
                (".github/workflows/ci.yml", "x"),
                (".env.example", "x"),
            ],
        );
        let files = walk_files(&root, None);
        assert_eq!(
            files,
            [
                ".cargo/config.toml",
                ".env.example",
                ".github/workflows/ci.yml",
                ".gitignore",
                "Cargo.toml",
                "notes/a.txt",
            ]
            .map(str::to_owned)
            .to_vec()
        );
        assert_eq!(
            walk_files(&root, Some("notes/")),
            vec!["notes/a.txt".to_owned()]
        );
        remove_fixture_path(&root);
    }

    #[test]
    fn an_unsupported_glob_is_not_applied() {
        let ignore = RootIgnore::parse("build\ndocs/gen\n*.log\nsrc/*.tmp\n");
        assert!(ignore.matches("a/build", "build"));
        assert!(ignore.matches("docs/gen/x.md", "x.md"));
        assert!(!ignore.matches("docs/general.md", "general.md"));
        assert!(ignore.matches("x/y.log", "y.log"));
        assert!(!ignore.matches("src/a.tmp", "a.tmp"));
    }

    #[test]
    fn a_rule_a_negation_could_override_is_not_applied() {
        let ignore =
            RootIgnore::parse("*.txt\nlogs\nconfig/local.toml\n!requirements.txt\n!local.toml\n");
        assert!(!ignore.matches("requirements.txt", "requirements.txt"));
        assert!(
            !ignore.matches("scratch.txt", "scratch.txt"),
            "the whole *.txt rule goes"
        );
        assert!(!ignore.matches("config/local.toml", "local.toml"));
        assert!(
            ignore.matches("logs", "logs"),
            "a rule no negation touches stays"
        );
        let glob = RootIgnore::parse("*.txt\nlogs\n!keep-*\n");
        assert!(
            !glob.matches("logs", "logs"),
            "a glob negation turns every rule off"
        );
    }

    #[test]
    fn a_latin1_file_is_text_and_a_nul_byte_makes_a_file_binary() {
        let root = fixture_repository("bulk-outside-read", &[("a.txt", "x")]);
        std::fs::write(root.join("latin.properties"), b"probe.title=Caf\xe9\n").expect("latin");
        std::fs::write(root.join("image.bin"), b"\x89PNG\x00\x00probe.title").expect("binary");
        assert!(matches!(
            read_text(&root, "latin.properties"),
            Text::Readable(text) if text.starts_with("probe.title=Caf")
        ));
        assert!(matches!(read_text(&root, "image.bin"), Text::Binary));
        assert!(matches!(read_text(&root, "missing.txt"), Text::Gone));
        remove_fixture_path(&root);
    }
}
