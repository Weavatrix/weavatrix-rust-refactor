//! Matches in files the graph does not index.
//!
//! The plan only ever edits indexed files. A manifest, a lock file, a text note or a source file
//! the indexer could not read still holds text the caller may mean to change — a version bump
//! that misses `Cargo.toml` is not "complete". Those files are searched here and reported by
//! name, never edited, so a plan that leaves them behind says `PARTIAL`.
//!
//! The walk skips dot-directories (`.git`, `.weavatrix`, editor and tool state), `target`,
//! `node_modules` and `__pycache__`, and the plain names, root-anchored paths and `*.ext`
//! patterns of the root `.gitignore`. A file that is not UTF-8 or is over the read limit is
//! taken to be binary, unless the scanner selected it as a source file — then it is a source
//! nobody could read, and reported as such.

use super::sites::{in_scope, is_reserved};
use crate::evidence::read_source;
use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use weavatrix_rust::RepositoryState;

/// Directory entries the walk visits before it stops and says so.
const MAX_ENTRIES: usize = 100_000;

/// Directory names never walked, wherever they are.
const SKIPPED_DIRECTORIES: [&str; 3] = ["target", "node_modules", "__pycache__"];

/// What lies outside the index.
#[derive(Debug, Default)]
pub(super) struct Outside {
    /// Files with at least one match, and how many.
    pub matched: Vec<(String, usize)>,
    /// Source files the scanner selected that are not indexed and could not be read.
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
        if let Some(source) = read_source(state.root(), &path) {
            record(&mut outside, regex, &path, &source);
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
                if name.starts_with('.') || kind.is_symlink() || self.ignore.matches(&path, &name) {
                    continue;
                }
                if kind.is_dir() {
                    if self.descends(&path, &name) {
                        pending.push((entry.path(), path));
                    }
                } else if kind.is_file() && in_scope(&path, self.prefix) {
                    files.push(path);
                }
            }
        }
        files
    }

    fn descends(&self, path: &str, name: &str) -> bool {
        !SKIPPED_DIRECTORIES.contains(&name)
            && self.prefix.is_none_or(|prefix| {
                path.starts_with(prefix) || prefix.starts_with(&format!("{path}/"))
            })
    }
}

/// The part of the root `.gitignore` a walk can apply without a full matcher.
#[derive(Debug, Default)]
struct RootIgnore {
    names: Vec<String>,
    anchored: Vec<String>,
    suffixes: Vec<String>,
}

impl RootIgnore {
    fn load(root: &Path) -> Self {
        let mut ignore = Self::default();
        let Some(text) = read_source(root, ".gitignore") else {
            return ignore;
        };
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with(['#', '!']) {
                continue;
            }
            let pattern = line.trim_start_matches("**/").trim_end_matches('/');
            if let Some(suffix) = pattern.strip_prefix('*')
                && suffix.starts_with('.')
                && !suffix.contains(['*', '?', '[', '/'])
            {
                ignore.suffixes.push(suffix.to_owned());
            } else if pattern.is_empty() || pattern.contains(['*', '?', '[']) {
                // A glob this walk cannot apply exactly; the file is searched.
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

    fn matches(&self, path: &str, name: &str) -> bool {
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
    use super::{RootIgnore, walk_files};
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
            ],
        );
        let files = walk_files(&root, None);
        assert_eq!(
            files,
            vec!["Cargo.toml".to_owned(), "notes/a.txt".to_owned()]
        );
        assert_eq!(
            walk_files(&root, Some("notes/")),
            vec!["notes/a.txt".to_owned()]
        );
        remove_fixture_path(&root);
    }

    #[test]
    fn an_unsupported_glob_is_not_applied() {
        let ignore = RootIgnore {
            names: vec!["build".to_owned()],
            anchored: vec!["docs/gen".to_owned()],
            suffixes: vec![".log".to_owned()],
        };
        assert!(ignore.matches("a/build", "build"));
        assert!(ignore.matches("docs/gen/x.md", "x.md"));
        assert!(!ignore.matches("docs/general.md", "general.md"));
        assert!(ignore.matches("x/y.log", "y.log"));
    }
}
