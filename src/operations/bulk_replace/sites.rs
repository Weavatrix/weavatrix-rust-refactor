//! Every match of a pattern in the indexed files, and what each match sits in.
//!
//! The scan always runs to the end of every file in scope: the count it reports is the whole
//! count, whatever the listing cap. Only the *listing* is bounded, and it is a prefix of the
//! ordered matches, so "apply this batch, scan again" reaches the rest in the same order.
//!
//! What a match sits in comes from [`crate::lexical::context_ranges`]: Rust through
//! `proc_macro2` (so `b"\""` and `br"\"` end where the compiler says), other languages through
//! the tokenizer. Code inside an interpolation (`${x}`, `f"{x}"`, a Rust format capture) is
//! code. A Rust `"{x}"` outside any macro invocation is not a format string, so there it stays
//! string text.

use crate::evidence::read_source;
use crate::lexical::{Context, context_ranges};
use crate::plan::sha256_of;
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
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

/// What a match covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Site {
    /// Program text only.
    Code,
    /// Code inside an interpolation only.
    Interpolation,
    /// String text or comment only.
    Text(Context),
    /// Code and string text or comment together.
    Mixed,
}

impl Site {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "CODE",
            Self::Interpolation => "INTERPOLATION",
            Self::Text(context) => context.as_str(),
            Self::Mixed => "MIXED",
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

    fn note_uncertain(&mut self, file: &str, line: u32, before: &str, reason: &'static str) {
        self.uncertain_count += 1;
        if self.uncertain.len() < UNCERTAIN_KEPT {
            self.uncertain.push(Uncertain {
                file: file.to_owned(),
                line,
                before: before.to_owned(),
                reason,
            });
        }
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

/// Tool state the applier refuses to touch: `.git` and `.weavatrix`.
pub(super) fn is_reserved(path: &str) -> bool {
    path.split('/').next().is_some_and(|root| {
        root.eq_ignore_ascii_case(".git") || root.eq_ignore_ascii_case(".weavatrix")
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
            match site {
                Site::Text(_) => {
                    found.skipped_trivia += 1;
                    continue;
                }
                Site::Mixed => {
                    found.note_uncertain(file, lines.line_of(whole.start()), whole.as_str(), MIXED);
                    continue;
                }
                Site::Code | Site::Interpolation => {}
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

/// What every byte of one file is: the shared lexical classification, with Rust interpolation
/// outside any macro invocation turned back into string text.
struct Classifier {
    ranges: Vec<(usize, usize, Context)>,
}

impl Classifier {
    fn new(path: &str, source: &str) -> Self {
        let mut ranges = context_ranges(path, source);
        let rust = Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"));
        if rust {
            let macros = macro_arguments(&blanked(source, &ranges));
            for range in &mut ranges {
                let in_macro = macros
                    .iter()
                    .any(|(open, close)| *open < range.0 && range.1 <= *close);
                if range.2 == Context::Interpolation && !in_macro {
                    range.2 = Context::StringText;
                }
            }
        }
        Self { ranges }
    }

    /// What the match `start..end` covers. Whitespace between two classified ranges is neither
    /// code nor text.
    fn site(&self, source: &str, start: usize, end: usize) -> Site {
        let bytes = source.as_bytes();
        let mut index = self.ranges.partition_point(|range| range.1 <= start);
        let mut cursor = start;
        let (mut code, mut interpolation, mut trivia) = (false, false, None);
        while cursor < end {
            let next = self.ranges.get(index).filter(|range| range.0 < end);
            let gap_end = next.map_or(end, |range| range.0.max(cursor));
            if bytes
                .get(cursor..gap_end)
                .is_some_and(|gap| gap.iter().any(|byte| !byte.is_ascii_whitespace()))
            {
                code = true;
            }
            let Some(&(_, range_end, context)) = next else {
                break;
            };
            if context == Context::Interpolation {
                interpolation = true;
            } else {
                trivia.get_or_insert(context);
            }
            cursor = range_end.max(cursor);
            index += 1;
        }
        match trivia {
            None if interpolation && !code => Site::Interpolation,
            None => Site::Code,
            Some(context) if !code && !interpolation => Site::Text(context),
            Some(_) => Site::Mixed,
        }
    }
}

/// `source` with string text and comments blanked, so bracket matching sees only code.
fn blanked(source: &str, ranges: &[(usize, usize, Context)]) -> Vec<u8> {
    let mut code = source.as_bytes().to_vec();
    for &(start, end, context) in ranges {
        if context != Context::Interpolation
            && let Some(span) = code.get_mut(start..end)
        {
            span.fill(b' ');
        }
    }
    code
}

/// Words that can stand before `!(` without naming a macro: `if !(a && b)`.
const NOT_MACROS: [&str; 16] = [
    "if", "while", "match", "return", "in", "break", "yield", "as", "else", "let", "mut", "move",
    "box", "await", "loop", "for",
];

/// The argument groups of every `name!(...)`, `name![...]` and `name!{...}` in blanked Rust
/// code, brackets included.
fn macro_arguments(code: &[u8]) -> Vec<(usize, usize)> {
    let mut groups = Vec::new();
    for (bang, _) in code.iter().enumerate().filter(|(_, byte)| **byte == b'!') {
        let name_end = code[..bang].trim_ascii_end().len();
        let name_start = code[..name_end]
            .iter()
            .rposition(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
            .map_or(0, |position| position + 1);
        let name = &code[name_start..name_end];
        let open = bang + 1 + (code[bang + 1..].len() - code[bang + 1..].trim_ascii_start().len());
        let opens_group = code
            .get(open)
            .is_some_and(|byte| matches!(byte, b'(' | b'[' | b'{'));
        let names_macro = name.first().is_some_and(|first| !first.is_ascii_digit())
            && !NOT_MACROS.iter().any(|keyword| keyword.as_bytes() == name);
        if opens_group && names_macro {
            groups.push((open, closing(code, open).unwrap_or(code.len())));
        }
    }
    groups
}

/// The offset of the bracket closing the one at `open`.
fn closing(code: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (offset, byte) in code.get(open..)?.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{Classifier, Lines, Site, macro_arguments};
    use crate::lexical::Context;

    fn site_of(path: &str, source: &str, needle: &str, nth: usize) -> Site {
        let start = source
            .match_indices(needle)
            .nth(nth)
            .map(|(index, _)| index)
            .expect("needle");
        Classifier::new(path, source).site(source, start, start + needle.len())
    }

    #[test]
    fn an_unknown_extension_skips_comments_strings_and_hash_lines() {
        let source = "mark\n// mark\nconst s = \"mark\"\n# mark\nmid # mark\n";
        assert_eq!(site_of("notes.kt", source, "mark", 0), Site::Code);
        assert_eq!(
            site_of("notes.kt", source, "mark", 1),
            Site::Text(Context::Comment)
        );
        assert_eq!(
            site_of("notes.kt", source, "mark", 2),
            Site::Text(Context::StringText)
        );
        assert_eq!(
            site_of("notes.kt", source, "mark", 3),
            Site::Text(Context::Comment)
        );
        assert_eq!(
            site_of("notes.kt", source, "mark", 4),
            Site::Code,
            "a hash that is not the first non-whitespace on the line stays code"
        );
    }

    #[test]
    fn rust_whitespace_between_tokens_is_code_and_comments_are_not() {
        let source = "fn scan(\n    state: u32, // keep\n) {}\n";
        assert_eq!(site_of("a.rs", source, "scan(\n    state", 0), Site::Code);
        assert_eq!(
            site_of("a.rs", source, "keep", 0),
            Site::Text(Context::Comment)
        );
        assert_eq!(site_of("a.rs", source, "u32, // keep", 0), Site::Mixed);
    }

    #[test]
    fn a_rust_capture_is_code_only_inside_a_macro_invocation() {
        let source = "fn f(w: u32) -> String {\n    let d = \"{w}\";\n    if !(w > 1) { return format!(\"{w}{d}\"); }\n    d.to_owned()\n}\n";
        assert_eq!(
            site_of("a.rs", source, "w", 1),
            Site::Text(Context::StringText),
            "a plain string is not a format string"
        );
        assert_eq!(
            site_of("a.rs", source, "w", 2),
            Site::Code,
            "`if !(...)` is a negation"
        );
        assert_eq!(site_of("a.rs", source, "w}{d", 0), Site::Mixed);
        let in_format = source.find("{w}{d}").expect("format") + 1;
        assert_eq!(
            Classifier::new("a.rs", source).site(source, in_format, in_format + 1),
            Site::Interpolation
        );
    }

    #[test]
    fn if_not_is_not_a_macro_but_a_spaced_invocation_is() {
        let groups = macro_arguments(b"if !(a) { x } m ! [b] n!{c}");
        assert_eq!(groups.len(), 2, "{groups:?}");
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
