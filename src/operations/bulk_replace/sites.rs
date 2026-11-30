//! Every match of a pattern in the indexed files, and what each match sits in.
//!
//! The scan always runs to the end of every file in scope: the count it reports is the whole
//! count, whatever the listing cap. Only the *listing* is bounded, and it is a prefix of the
//! ordered matches, so "apply this batch, scan again" reaches the rest in the same order.
//!
//! What a match sits in comes from [`super::classify`]: Rust through `proc_macro2` (so `b"\""`
//! and `br"\"` end where the compiler says), other languages through the tokenizer. Code inside
//! an interpolation (`${x}`, `f"{x}"`, a Rust format capture) is code. A Rust `"{x}"` that is
//! not a format string is string text, and one that may or may not be is reported, not planned.

use super::classify::{Classifier, Site};
use crate::evidence::read_source;
use crate::plan::sha256_of;
use regex::Regex;
use std::collections::BTreeMap;
use weavatrix_rust::{NodeKind, RepositoryState};

/// The most occurrences one answer lists, and so one plan carries.
const MAX_LISTED: usize = 5_000;

/// How many matches the scan keeps by site when it can only report them, not plan them.
const UNCERTAIN_KEPT: usize = 200;

/// Bounds on one listing, so a plan of the whole listing is one the applier accepts.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    pub occurrences: usize,
    pub files: usize,
    pub per_file: usize,
}

impl Limits {
    /// The listing cap, within what `weavatrix-worktree` accepts in one transaction.
    pub(super) fn applier() -> Self {
        let worktree = weavatrix_worktree::WorktreeLimits::default();
        Self {
            occurrences: MAX_LISTED,
            files: worktree.max_files,
            per_file: worktree.max_edits_per_file,
        }
    }
}

/// One listed match, ready to become an edit.
pub(super) struct Occurrence {
    pub id: String,
    pub file: String,
    pub line: u32,
    pub start_char: u32,
    pub end_line: u32,
    pub end_char: u32,
    pub before: String,
    pub after: String,
    pub excerpt: String,
    pub site: Site,
}

/// A match the scan saw and will not plan, with why.
pub(super) struct Uncertain {
    pub file: String,
    pub line: u32,
    pub before: String,
    /// What the match sits in, as [`Site::as_str`] names it: `MIXED`, `MAYBE_INTERPOLATION`,
    /// `UNLEXED`, `DOC_TEST`, or the context of a match no edit position can express.
    pub context: &'static str,
    pub reason: &'static str,
}

/// What the caller asked to find.
pub(super) struct Request<'a> {
    pub regex: &'a Regex,
    pub replacement: &'a str,
    pub prefix: Option<&'a str>,
    pub include_trivia: bool,
    pub limits: Limits,
}

/// Everything one scan found.
#[derive(Default)]
pub(super) struct Found {
    /// The listed matches, in file then position order.
    pub occurrences: Vec<Occurrence>,
    /// Every match the request selects, listed or not.
    pub total: usize,
    /// Matches past the listing, by file.
    pub unlisted: BTreeMap<String, usize>,
    /// Matches wholly inside strings or comments, left out because `include_trivia` is off.
    pub skipped_trivia: usize,
    /// Matches seen and not planned, the first [`UNCERTAIN_KEPT`] of them.
    pub uncertain: Vec<Uncertain>,
    pub uncertain_count: usize,
    /// Indexed files in scope that could not be read.
    pub unreadable: Vec<String>,
    /// Indexed files under `.git` or `.weavatrix`: tool state, never scanned.
    pub reserved: usize,
    /// Indexed files in scope, reserved ones excepted.
    pub in_scope: usize,
    pub scanned: usize,
    pub zero_width: usize,
    /// The hash of each file with a listed match, as it was read for the scan.
    pub hashes: BTreeMap<String, String>,
    listing_closed: bool,
    listed_files: usize,
}

impl Found {
    /// Whether the listing stopped before the last match.
    pub(super) fn capped(&self) -> bool {
        self.total > self.occurrences.len()
    }

    fn note_uncertain(
        &mut self,
        file: &str,
        line: u32,
        before: &str,
        site: Site,
        reason: &'static str,
    ) {
        self.uncertain_count += 1;
        if self.uncertain.len() < UNCERTAIN_KEPT {
            self.uncertain.push(Uncertain {
                file: file.to_owned(),
                line,
                before: before.to_owned(),
                context: site.as_str(),
                reason,
            });
        }
    }

    /// The file the listing stopped inside, when it has listed and unlisted matches both.
    fn cut_file(&self) -> Option<&str> {
        let last = self.occurrences.last()?;
        self.unlisted
            .contains_key(&last.file)
            .then_some(last.file.as_str())
    }

    /// Ends the listing at the last whole file: the listed matches of the file it stopped
    /// inside go back to unlisted, so every listed file is listed whole and every unlisted
    /// file holds only matches no batch touched. `false` when that file is the only one
    /// listed, and the listing is left as it was.
    pub(super) fn close_at_file_boundary(&mut self) -> bool {
        let Some(cut) = self.cut_file().map(str::to_owned) else {
            return true;
        };
        let keep = self
            .occurrences
            .iter()
            .position(|occurrence| occurrence.file == cut)
            .unwrap_or(self.occurrences.len());
        if keep == 0 {
            return false;
        }
        let moved = self.occurrences.len() - keep;
        self.occurrences.truncate(keep);
        *self.unlisted.entry(cut.clone()).or_default() += moved;
        self.hashes.remove(&cut);
        true
    }

    /// Whether the next match of `file` still fits the listing. Once one does not, none after
    /// it is listed: the listing stays a prefix of the ordered matches.
    fn admit(&mut self, in_file: usize, limits: Limits) -> bool {
        if self.listing_closed {
            return false;
        }
        let first_in_file = in_file == 0;
        let fits = self.occurrences.len() < limits.occurrences
            && in_file < limits.per_file
            && (!first_in_file || self.listed_files < limits.files);
        if !fits {
            self.listing_closed = true;
            return false;
        }
        if first_in_file {
            self.listed_files += 1;
        }
        true
    }
}

/// Every file the graph indexed, with forward slashes, sorted so ids are stable between calls.
pub(super) fn indexed_files(state: &RepositoryState) -> Vec<String> {
    let mut files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|path| !path.is_empty())
        .collect::<Vec<_>>();
    files.sort_unstable();
    files.dedup();
    files
}

/// Whether `path` is under `prefix`, or no prefix narrows the scan.
pub(super) fn in_scope(path: &str, prefix: Option<&str>) -> bool {
    prefix.is_none_or(|prefix| path.starts_with(prefix))
}

/// Tool state the applier refuses to touch: anything under a `.git` or `.weavatrix` directory,
/// at the root or in a child repository.
pub(super) fn is_reserved(path: &str) -> bool {
    path.split('/').any(|segment| {
        segment.eq_ignore_ascii_case(".git") || segment.eq_ignore_ascii_case(".weavatrix")
    })
}

/// Scans every indexed file in scope to the end.
pub(super) fn collect(state: &RepositoryState, files: &[String], request: &Request) -> Found {
    let mut found = Found::default();
    for file in files {
        if !in_scope(file, request.prefix) {
            continue;
        }
        if is_reserved(file) {
            found.reserved += 1;
            continue;
        }
        found.in_scope += 1;
        let Some(source) = read_source(state.root(), file) else {
            found.unreadable.push(file.clone());
            continue;
        };
        found.scanned += 1;
        if request.regex.is_match(&source) {
            scan_file(&mut found, request, file, &source);
        }
    }
    found
}

const MIXED: &str = "the match covers code and also a string or comment; include_trivia=true \
                     lists it for an explicit choice";
const UNPLACEABLE: &str = "the match starts or ends between a carriage return and its line feed, \
                           which an edit position cannot express";
const MAYBE_CAPTURE: &str = "the match is a `{name}` field of a Rust string handed to a macro or \
                             attribute that may or may not format it; include_trivia=true lists \
                             it for an explicit choice";
const UNLEXED: &str = "where strings and comments are is unproven here: the Rust file does not \
                       lex (an unbalanced delimiter?), the script holds JSX before this match \
                       that the scan cannot read with certainty, it holds more stray quotes \
                       than one scan re-reads, or the HTML, Vue or Svelte file holds markup or a \
                       script before this match that the scan cannot tell code from text in \
                       (an unclosed tag, quote or {{ }}, a template or script in another \
                       language); include_trivia=true lists every match for an explicit choice";

const DOC_TEST: &str = "the match is in a doc test (a Rust code block in a doc comment, which \
                        `cargo test --doc` compiles, or a Python doctest example, which doctest \
                        runs) where the scan cannot tell code from text: the example's expected \
                        output, a block in a /** */ comment, a block that does not lex, or a \
                        match across the comment markers. Left unedited it can fail the doc \
                        tests; include_trivia=true lists it for an explicit choice";

const FORMAT_FIELD: &str = "the match is the name in a `{name}` field of a Python string that \
                            .format(...) or .format_map(...) fills: it names the keyword \
                            argument or mapping key that fills it, which this replace may rename \
                            in the call or may not see at all (**options); a field left behind \
                            raises KeyError. include_trivia=true lists it for an explicit choice";

fn scan_file(found: &mut Found, request: &Request, file: &str, source: &str) {
    let classifier = Classifier::new(file, source);
    let lines = Lines::new(source);
    let mut in_file = 0_usize;
    for capture in request.regex.captures_iter(source) {
        let Some(whole) = capture.get(0) else {
            continue;
        };
        if whole.is_empty() {
            found.zero_width += 1;
            continue;
        }
        let site = classifier.site(source, whole.start(), whole.end());
        if !request.include_trivia {
            let doubt = match site {
                Site::Text(_) => {
                    found.skipped_trivia += 1;
                    continue;
                }
                Site::Mixed => Some(MIXED),
                Site::MaybeCapture => Some(MAYBE_CAPTURE),
                Site::Unlexed => Some(UNLEXED),
                Site::DocTestUnproven => Some(DOC_TEST),
                Site::FormatField => Some(FORMAT_FIELD),
                Site::Code | Site::Interpolation | Site::DocTest => None,
            };
            if let Some(reason) = doubt {
                found.note_uncertain(
                    file,
                    lines.line_of(whole.start()),
                    whole.as_str(),
                    site,
                    reason,
                );
                continue;
            }
        }
        let (Some((line, start_char)), Some((end_line, end_char))) = (
            lines.position(source, whole.start()),
            lines.position(source, whole.end()),
        ) else {
            found.note_uncertain(
                file,
                lines.line_of(whole.start()),
                whole.as_str(),
                site,
                UNPLACEABLE,
            );
            continue;
        };
        found.total += 1;
        if !found.admit(in_file, request.limits) {
            *found.unlisted.entry(file.to_owned()).or_default() += 1;
            continue;
        }
        if in_file == 0 {
            found.hashes.insert(file.to_owned(), sha256_of(source));
        }
        in_file += 1;
        let mut after = String::new();
        capture.expand(request.replacement, &mut after);
        found.occurrences.push(Occurrence {
            id: format!("{file}@{line}:{start_char}"),
            file: file.to_owned(),
            line,
            start_char,
            end_line,
            end_char,
            before: whole.as_str().to_owned(),
            after,
            excerpt: lines.excerpt(source, whole.start(), whole.end()),
            site,
        });
    }
}

/// Line starts of one file, for plan coordinates and excerpts.
struct Lines {
    starts: Vec<usize>,
}

impl Lines {
    fn new(source: &str) -> Self {
        Self {
            starts: std::iter::once(0)
                .chain(source.match_indices('\n').map(|(index, _)| index + 1))
                .collect(),
        }
    }

    fn index_of(&self, offset: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= offset)
            .saturating_sub(1)
    }

    fn line_of(&self, offset: usize) -> u32 {
        u32::try_from(self.index_of(offset) + 1).unwrap_or(u32::MAX)
    }

    /// The byte range of the line holding `offset`, its line feed and carriage return excluded.
    fn bounds(&self, source: &str, offset: usize) -> (usize, usize) {
        let index = self.index_of(offset);
        let start = self.starts.get(index).copied().unwrap_or_default();
        let end = self
            .starts
            .get(index + 1)
            .map_or(source.len(), |next| next - 1);
        let line = source.as_bytes().get(start..end).unwrap_or_default();
        (
            start,
            start + line.strip_suffix(b"\r").unwrap_or(line).len(),
        )
    }

    /// The 1-based line and 0-based UTF-16 character of a byte offset, or `None` when the
    /// offset falls between a carriage return and its line feed.
    fn position(&self, source: &str, offset: usize) -> Option<(u32, u32)> {
        let (start, visible_end) = self.bounds(source, offset);
        if offset > visible_end {
            return None;
        }
        let units = source.get(start..offset)?.encode_utf16().count();
        Some((self.line_of(offset), u32::try_from(units).ok()?))
    }

    /// A short window of the first line of a match, for a caller choosing between occurrences.
    fn excerpt(&self, source: &str, start: usize, end: usize) -> String {
        let (line_start, line_end) = self.bounds(source, start);
        let Some(line) = source.get(line_start..line_end) else {
            return String::new();
        };
        let from_match = start - line_start;
        let to_match = end.min(line_end).max(start) - line_start;
        let from = line[..from_match]
            .char_indices()
            .rev()
            .nth(29)
            .map_or(0, |(index, _)| index);
        let to = line[to_match..]
            .char_indices()
            .nth(30)
            .map_or(line.len(), |(index, _)| to_match + index);
        line.get(from..to).unwrap_or(line).trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{Lines, is_reserved};

    #[test]
    fn tool_state_is_reserved_at_any_depth() {
        assert!(is_reserved(".weavatrix/worktree/undo-1.json"));
        assert!(is_reserved("child/.weavatrix/worktree/undo-1.json"));
        assert!(is_reserved("vendor/dep/.git/HEAD"));
        assert!(is_reserved("A/.Git/config"));
        assert!(!is_reserved("src/weavatrix/lib.rs"));
        assert!(!is_reserved("docs/.github/x.md"));
    }

    #[test]
    fn positions_are_utf16_and_refuse_the_inside_of_a_crlf() {
        let source = "é x\r\ny\n";
        let lines = Lines::new(source);
        assert_eq!(
            lines.position(source, source.find('x').expect("x")),
            Some((1, 2))
        );
        assert_eq!(lines.position(source, source.find('\n').expect("lf")), None);
        assert_eq!(
            lines.position(source, source.find('y').expect("y")),
            Some((2, 0))
        );
    }
}
