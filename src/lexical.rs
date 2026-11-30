//! Whole-word occurrences of a name, classified by what surrounds them.
//!
//! The graph records the references its extractors understood. Everything else — a function
//! passed as a value, a handler named in a route table, a call inside a template literal, a
//! re-export, a framework binding in an HTML attribute — is a missing edge, and a refactor that
//! trusts the graph alone edits or deletes as if that use did not exist. This module is the
//! safety net: it finds every whole-word occurrence of a name in a file and says whether it sits
//! in code, in code embedded in a string, in string text, or in a comment.
//!
//! # What an occurrence proves
//!
//! An occurrence is evidence that the *name* appears, never proof that the site refers to the
//! *symbol*: two declarations can share a name, and a word in a string can be anything. A tool
//! may edit only sites the graph or a parser proved. A [`Context::Code`] or
//! [`Context::Interpolation`] occurrence the graph did not explain is an unproven reference: it
//! keeps completeness `PARTIAL`, or turns a "nothing uses this" verdict into `UNPROVEN`.
//! `StringText` and `Comment` occurrences are reported as uncertain text, not as uses.
//!
//! # How a context is decided
//!
//! * Word boundaries use the language's identifier characters (`Language::syntax()`), so in
//!   JavaScript `x` does not occur in `$x`, and in CSS `a` does not occur in `a-b`.
//! * Known languages are classified over the `weavatrix-parse` tokenizer: identifiers and other
//!   code are `Code`, comments are `Comment`, literals are `StringText` — except the code inside
//!   an interpolation, which is `Interpolation`: JS/TS template `${...}` (nested braces and
//!   templates included), Python `f`/`rf`/`fr`/`t` strings `{expr}` (not `{{`), Rust
//!   format-like strings `{name}` / `{name:...}` / `{:width$}`, C# `$"...{x}..."`, Swift
//!   `"\(x)"`, shell and Terraform `"${x}"` / `"$x"`, and framework binding attributes in HTML,
//!   Vue and Svelte (`:prop="x"`, `@click="f()"`, `v-if="x"`, `onclick="f()"`,
//!   `[prop]="x"`).
//! * Rust is lexed with `proc_macro2` (the tokenizer mis-scans `b"\""` and `br#"..."#`); when
//!   that lexer refuses the file — an unbalanced delimiter, say — the tokenizer is the fallback.
//!   The lexing runs on a short-lived thread so its thread-local source map never outlives it.
//! * JSX in `.jsx`, `.tsx` and JavaScript files is read by JSX's rules (the `jsx` reader): text
//!   children and quoted attribute values are `StringText` (a `//`, `/*` or quote in them opens
//!   nothing), tag and attribute names and `{...}` expression containers are `Code`, and
//!   comments exist only inside containers. JSX the reader cannot read with certainty is `Code`
//!   from its `<` to the end of the file — reported by [`reading`] as `unread_from` — never a
//!   comment or string.
//! * Markdown, reStructuredText and `AsciiDoc` are documentation: every occurrence is a
//!   `Comment`.
//! * An extension the tokenizer does not know uses the shared trivia scanner: quoted text is
//!   `StringText`, comments are `Comment`, the rest `Code`; Kotlin, Dart, Groovy, Scala, PHP
//!   and Ruby strings additionally report `$x` / `${x}` / `{$x}` / `#{x}` as `Interpolation`.

use std::path::Path;
use std::str::FromStr;
use weavatrix_parse::{Language, Token, TokenKind, Tokenizer, tokenize};
use weavatrix_rust::{NodeKind, RepositoryState};

use crate::operations::text_scan::{TriviaKind, trivia};

/// Where an occurrence sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Context {
    /// Program text the compiler or interpreter reads as code.
    Code,
    /// Program text embedded in a string literal: `${x}`, `f"{x}"`, `"{x}"` in a Rust format
    /// string, `$"{x}"`, a framework binding attribute. Code, as far as references go.
    Interpolation,
    /// Inside a string, character or regular-expression literal, outside any interpolation.
    StringText,
    /// Inside a comment, or documentation prose.
    Comment,
}

impl Context {
    /// Whether the occurrence is program text — `Code` or `Interpolation` — and so a possible
    /// reference the graph has to explain.
    #[must_use]
    pub const fn is_code(self) -> bool {
        matches!(self, Self::Code | Self::Interpolation)
    }

    /// A stable upper-case name for reports: `CODE`, `INTERPOLATION`, `STRING`, `COMMENT`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "CODE",
            Self::Interpolation => "INTERPOLATION",
            Self::StringText => "STRING",
            Self::Comment => "COMMENT",
        }
    }
}

/// One whole-word occurrence of a name in one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Occurrence {
    /// First byte of the name.
    pub start: usize,
    /// One past its last byte; `source[start..end]` is the name.
    pub end: usize,
    /// 1-based line of `start`.
    pub line: u32,
    pub context: Context,
}

/// An occurrence and the repository-relative file it is in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoOccurrence {
    /// Repository-relative path with forward slashes, as the graph's `File` node labels it.
    pub file: String,
    pub occurrence: Occurrence,
}

/// Every whole-word occurrence of `name` in `source`, in source order, classified.
///
/// `path` selects the language by extension; only its extension is read. An empty `name`
/// occurs nowhere. A string prefix (`f` in `f"..."`, `b` in `b"..."`, `u8` in `u8"..."`) is
/// not an occurrence of a symbol named like it.
#[must_use]
pub fn occurrences(path: &str, source: &str, name: &str) -> Vec<Occurrence> {
    if name.is_empty() || !source.contains(name) {
        return Vec::new();
    }
    if matches!(language_of(path), Some(Language::Rust)) {
        if let Some(found) = on_fresh_thread(|| scan(path, source, name, true)) {
            return found;
        }
        return scan(path, source, name, false);
    }
    scan(path, source, name, false)
}

/// Every occurrence of `name` in every file the graph indexed, and the files it could not read.
///
/// The files are the graph's `File` nodes (their label is the repository-relative path), read
/// with [`crate::evidence::read_source`]. A file that is missing, too large or not UTF-8 is
/// returned in the second list rather than skipped: a caller that wanted to prove "no other
/// use" cannot claim it over a file nobody read, and should answer `UNPROVEN` naming it.
#[must_use]
pub fn repository_occurrences(
    state: &RepositoryState,
    name: &str,
) -> (Vec<RepoOccurrence>, Vec<String>) {
    let mut files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .collect::<Vec<_>>();
    files.sort();
    files.dedup();
    if name.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let root = state.root();
    on_fresh_thread(|| scan_files(root, &files, name, true))
        .unwrap_or_else(|| scan_files(root, &files, name, false))
}

/// `source` with every comment and every string literal's text blanked to spaces, newlines
/// kept, so a substring search over it sees only program text.
///
/// Interpolated code (`${x}`, `f"{x}"`, `"{x}"` in a Rust format string) stays: it is code.
/// Offsets and line numbers are unchanged, so a hit maps straight back to the source.
#[must_use]
pub fn code_only(path: &str, source: &str) -> String {
    let regions = classify(path, source);
    let mut out = String::with_capacity(source.len());
    for (offset, character) in source.char_indices() {
        let blank = matches!(
            region_at(&regions, offset),
            Some(Kind::Text | Kind::Markup | Kind::Comment)
        );
        if blank && character != '\n' && character != '\r' {
            out.extend(std::iter::repeat_n(' ', character.len_utf8()));
        } else {
            out.push(character);
        }
    }
    out
}

/// Byte ranges of `source` that are not plain program text, each with what it is: string text
/// ([`Context::StringText`]), comments ([`Context::Comment`]) and the code inside an
/// interpolation ([`Context::Interpolation`]). Sorted and disjoint; a byte no range covers is
/// code.
///
/// The classification [`occurrences`] and [`code_only`] use, for a caller that matches
/// arbitrary text rather than one name and so has to know where a match begins and ends. A
/// string prefix (`b` in `b"..."`, `f` in `f"..."`) belongs to its literal. Whitespace between
/// Rust tokens is code, not comment: only the comment text itself is reported.
#[must_use]
pub fn context_ranges(path: &str, source: &str) -> Vec<(usize, usize, Context)> {
    reading(path, source).ranges
}

/// [`context_ranges`], and what the lexer could not settle in them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    /// Exactly what [`context_ranges`] returns.
    pub ranges: Vec<(usize, usize, Context)>,
    /// The `StringText` ranges that are JSX text or a JSX attribute value, sorted: text by
    /// JSX's rules, which a quote may open without closing and a line end does not end.
    pub markup: Vec<(usize, usize)>,
    /// Where JSX begins that the lexer could not read with certainty. From here to the end of
    /// the file nothing is reported as a string or comment: every byte is code, and a caller
    /// that would skip trivia has to treat what it finds here as unproven.
    pub unread_from: Option<usize>,
}

impl Reading {
    /// Whether `start..end` is one of the [`Reading::markup`] ranges.
    #[must_use]
    pub fn is_markup(&self, start: usize, end: usize) -> bool {
        self.markup.binary_search(&(start, end)).is_ok()
    }
}

/// The ranges [`context_ranges`] reports, with the JSX text among them and the offset from
/// which the file could not be read with certainty.
#[must_use]
pub fn reading(path: &str, source: &str) -> Reading {
    let rust = matches!(language_of(path), Some(Language::Rust));
    let regions = classify(path, source);
    let mut out = Vec::with_capacity(regions.len());
    let mut markup = Vec::new();
    let mut unread_from = None;
    for (index, region) in regions.iter().enumerate() {
        let context = match region.kind {
            Kind::Comment if rust => {
                out.extend(
                    rust_comment_spans(source, region.start, region.end)
                        .into_iter()
                        .map(|(start, end)| (start, end, Context::Comment)),
                );
                continue;
            }
            Kind::Comment => Context::Comment,
            Kind::Text => Context::StringText,
            Kind::Markup => {
                markup.push((region.start, region.end));
                Context::StringText
            }
            Kind::Unread => {
                unread_from = Some(region.start);
                continue;
            }
            Kind::Interpolation => Context::Interpolation,
            // A prefix glued to the literal after it is part of that literal; the `r#` of a raw
            // identifier is code.
            Kind::Skip
                if regions
                    .get(index + 1)
                    .is_some_and(|next| next.start == region.end && next.kind == Kind::Text) =>
            {
                Context::StringText
            }
            Kind::Skip => continue,
        };
        out.push((region.start, region.end, context));
    }
    Reading {
        ranges: out,
        markup,
        unread_from,
    }
}

/// Where the JSX of a script file is — its tags and its `{...}` expression containers — or
/// `None` for a file that cannot hold JSX (`.ts`, `.py`, ...). A tag's names (the element's, its
/// attributes') are code no binding is read through, unless the element is a component; a
/// container is an expression, never an object literal.
#[must_use]
pub(crate) fn jsx_layout(path: &str, source: &str) -> Option<JsxLayout> {
    match language_of(path) {
        Some(language @ (Language::JavaScript | Language::TypeScript))
            if jsx::allowed(extension(path).unwrap_or_default()) =>
        {
            Some(jsx::layout(source, language))
        }
        _ => None,
    }
}

/// The regions of `source` as the language of `path`; Rust through `proc_macro2` on a thread of
/// its own, the tokenizer when that lexer refuses the file.
fn classify(path: &str, source: &str) -> Vec<Region> {
    if matches!(language_of(path), Some(Language::Rust)) {
        on_fresh_thread(|| regions_for(path, source, true))
            .unwrap_or_else(|| regions_for(path, source, false))
    } else {
        regions_for(path, source, false)
    }
}

/// What an occurrence starting in a region of `kind` (or in none) is; `None` when it is no
/// occurrence at all.
fn context_of(kind: Option<Kind>) -> Option<Context> {
    match kind {
        Some(Kind::Skip) => None,
        Some(Kind::Text | Kind::Markup) => Some(Context::StringText),
        Some(Kind::Interpolation) => Some(Context::Interpolation),
        Some(Kind::Comment) => Some(Context::Comment),
        Some(Kind::Unread) | None => Some(Context::Code),
    }
}

/// The comments inside a stretch between two Rust tokens, which holds only whitespace and
/// comments: `//` to the end of the line, `/* */` with nesting. Anything else the lexer did not
/// spell as a token is reported as a comment up to the next whitespace.
fn rust_comment_spans(source: &str, start: usize, end: usize) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let end = end.min(bytes.len());
    let mut spans = Vec::new();
    let mut index = start;
    while index < end {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
            continue;
        }
        let from = index;
        if bytes[index..end].starts_with(b"//") {
            index = source[index..end]
                .find('\n')
                .map_or(end, |offset| index + offset);
        } else if bytes[index..end].starts_with(b"/*") {
            let mut depth = 0_usize;
            while index < end {
                if bytes[index..end].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..end].starts_with(b"*/") {
                    depth = depth.saturating_sub(1);
                    index += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    index += 1;
                }
            }
        } else {
            while index < end && !bytes[index].is_ascii_whitespace() {
                index += 1;
            }
        }
        let to = index.min(end);
        // Byte steps inside a comment can stop mid-character only at `end`, which is a boundary.
        if source.is_char_boundary(from) && source.is_char_boundary(to) {
            spans.push((from, to));
        }
    }
    spans
}

/// A file classified once, so that many names can be looked up in it without lexing it again.
///
/// [`occurrences`] lexes the whole file for every name it is asked about. A caller that asks
/// about many names in one file — every import of a file, say — classifies the file once here;
/// [`Classified::occurrences`] then returns exactly what [`occurrences`] would, for the cost of
/// a substring search.
#[derive(Debug, Clone)]
pub struct Classified {
    source: String,
    extra: &'static [char],
    regions: Vec<Region>,
    lines: Vec<usize>,
}

impl Classified {
    /// Classifies `source` as the language of `path`, as [`occurrences`] would.
    #[must_use]
    pub fn new(path: &str, source: &str) -> Self {
        Self {
            source: source.to_owned(),
            extra: identifier_extra(path),
            regions: classify(path, source),
            lines: line_starts(source),
        }
    }

    /// The text that was classified.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Every whole-word occurrence of `name`, in source order, classified: the same answer as
    /// [`occurrences`] over the same path and source.
    #[must_use]
    pub fn occurrences(&self, name: &str) -> Vec<Occurrence> {
        if name.is_empty() || !self.source.contains(name) {
            return Vec::new();
        }
        word_matches(&self.source, name, self.extra)
            .into_iter()
            .filter_map(|(start, end)| {
                Some(Occurrence {
                    start,
                    end,
                    line: line_of(&self.lines, start),
                    context: context_of(region_at(&self.regions, start))?,
                })
            })
            .collect()
    }
}

/// Runs `work` on a scoped thread of its own and returns its result, or `None` if it panicked.
///
/// `proc_macro2` (and so `syn`) keeps every lexed file in a thread-local source map that is
/// only freed when the thread ends. Parsing on a short-lived thread keeps a long-running server
/// from accumulating every file it ever looked at, and keeps this crate's spans from colliding
/// with spans a caller holds on its own thread.
pub(crate) fn on_fresh_thread<T: Send>(work: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|scope| scope.spawn(work).join().ok())
}

fn scan_files(
    root: &Path,
    files: &[String],
    name: &str,
    rust_lexer: bool,
) -> (Vec<RepoOccurrence>, Vec<String>) {
    let mut found = Vec::new();
    let mut unreadable = Vec::new();
    for file in files {
        let Some(source) = crate::evidence::read_source(root, file) else {
            unreadable.push(file.clone());
            continue;
        };
        if !source.contains(name) {
            continue;
        }
        let in_file = scan(file, &source, name, rust_lexer);
        if rust_lexer && matches!(language_of(file), Some(Language::Rust)) {
            // This thread is ours alone, so no span outlives the file it was lexed from.
            proc_macro2::extra::invalidate_current_thread_spans();
        }
        found.extend(in_file.into_iter().map(|occurrence| RepoOccurrence {
            file: file.clone(),
            occurrence,
        }));
    }
    (found, unreadable)
}

fn extension(path: &str) -> Option<&str> {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
}

fn language_of(path: &str) -> Option<Language> {
    extension(path).and_then(Language::from_extension)
}

/// Identifier characters beyond letters and digits, by extension.
///
/// Markup, prose and YAML count `.`, `:` or `@` as name characters for their own purposes;
/// for finding a program name that would hide `users` in `app.users`, in `handler: app.users`
/// or at the end of a sentence, so their word boundary is narrower here.
fn identifier_extra(path: &str) -> &'static [char] {
    match language_of(path) {
        Some(Language::Html) => &['_', '-', '$'],
        Some(Language::Xml | Language::Yaml) => &['_', '-'],
        // Dart allows `$` in names, but `$x` in a Dart string is an interpolation of `x`; a
        // narrower boundary over-reports a `$x` identifier rather than missing the use.
        Some(
            Language::Markdown | Language::Mdx | Language::ReStructuredText | Language::AsciiDoc,
        )
        | None => &['_'],
        Some(language) => language.syntax().identifier_extra,
    }
}

/// The classification of a non-code stretch of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    /// JSX text or a JSX attribute value: string text by JSX's rules.
    Markup,
    Interpolation,
    Comment,
    /// Not an occurrence at all: a string prefix like `f` or `b`.
    Skip,
    /// JSX that could not be read with certainty, to the end of the file: code.
    Unread,
}

/// A stretch of source that is not plain code. Regions are disjoint and sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    start: usize,
    end: usize,
    kind: Kind,
}

fn scan(path: &str, source: &str, name: &str, rust_lexer: bool) -> Vec<Occurrence> {
    if name.is_empty() || !source.contains(name) {
        return Vec::new();
    }
    let spans = word_matches(source, name, identifier_extra(path));
    if spans.is_empty() {
        return Vec::new();
    }
    let regions = regions_for(path, source, rust_lexer);
    let lines = line_starts(source);
    spans
        .into_iter()
        .filter_map(|(start, end)| {
            Some(Occurrence {
                start,
                end,
                line: line_of(&lines, start),
                context: context_of(region_at(&regions, start))?,
            })
        })
        .collect()
}

/// Byte ranges where `name` occurs as a whole word.
fn word_matches(source: &str, name: &str, extra: &[char]) -> Vec<(usize, usize)> {
    let part = |character: char| character.is_alphanumeric() || extra.contains(&character);
    let step = name.chars().next().map_or(1, char::len_utf8);
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = source.get(from..).and_then(|rest| rest.find(name)) {
        let start = from + offset;
        let end = start + name.len();
        let before = source[..start].chars().next_back().is_none_or(|c| !part(c));
        let after = source[end..].chars().next().is_none_or(|c| !part(c));
        if before && after {
            found.push((start, end));
        }
        from = start + step;
    }
    found
}

fn line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(source.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

fn line_of(starts: &[usize], offset: usize) -> u32 {
    u32::try_from(starts.partition_point(|start| *start <= offset)).unwrap_or(u32::MAX)
}

fn region_at(regions: &[Region], offset: usize) -> Option<Kind> {
    let index = regions.partition_point(|region| region.start <= offset);
    let region = regions.get(index.checked_sub(1)?)?;
    (offset < region.end).then_some(region.kind)
}

fn regions_for(path: &str, source: &str, rust_lexer: bool) -> Vec<Region> {
    match language_of(path) {
        Some(Language::Markdown | Language::ReStructuredText | Language::AsciiDoc) => {
            vec![Region {
                start: 0,
                end: source.len(),
                kind: Kind::Comment,
            }]
        }
        Some(Language::Rust) if rust_lexer => rust_regions(source)
            .unwrap_or_else(|| token_regions(source, 0, source.len(), Language::Rust)),
        Some(language @ (Language::JavaScript | Language::TypeScript))
            if jsx::allowed(extension(path).unwrap_or_default()) =>
        {
            jsx::regions(source, language)
        }
        Some(language) => token_regions(source, 0, source.len(), language),
        None => trivia_regions(source, extension(path).unwrap_or_default()),
    }
}

// ---------------------------------------------------------------------------------------------
// Tokenizer-backed languages
// ---------------------------------------------------------------------------------------------

/// Regions of `source[start..end]`, tokenized as `language`, in absolute offsets.
fn token_regions(source: &str, start: usize, end: usize, language: Language) -> Vec<Region> {
    let Some(fragment) = source.get(start..end) else {
        return Vec::new();
    };
    let tokens = tokenize(fragment, language);
    let mut out = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let (from, to) = (start + token.start, start + token.end);
        match token.kind {
            TokenKind::LineComment | TokenKind::BlockComment => {
                push(&mut out, from, to, Kind::Comment);
            }
            TokenKind::Regex => push(&mut out, from, to, Kind::Text),
            TokenKind::Unterminated if is_comment_start(token.text(fragment), language) => {
                push(&mut out, from, to, Kind::Comment);
            }
            TokenKind::String | TokenKind::Unterminated => {
                // The tokenizer ends an interpolated string at the first quote inside one of
                // its holes (`$"{(a ? "x" : "y")}"`, Python 3.12 `f"{d["k"]}"`). When the
                // literal really runs further, classify it whole and re-tokenize what follows.
                let real = holes_of(fragment, &tokens, index, language)
                    .and_then(|holes| interpolated_end(source, from, end, holes))
                    .filter(|real| *real > to);
                string_token(
                    source,
                    start,
                    &tokens,
                    index,
                    real.unwrap_or(to),
                    language,
                    &mut out,
                );
                if let Some(real) = real {
                    out.extend(token_regions(source, real, end, language));
                    return out;
                }
            }
            TokenKind::Identifier if is_string_prefix(fragment, &tokens, index, language) => {
                push(&mut out, from, to, Kind::Skip);
            }
            _ => {}
        }
    }
    out
}

/// How an interpolating literal nests code, for finding where it really ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Holes {
    /// `\(...)` holes (Swift) rather than `{...}` holes.
    backslash_paren: bool,
    /// A backslash escapes the next character.
    escapes: bool,
    /// A doubled quote is a literal quote (C# verbatim strings).
    doubled: bool,
}

/// The hole syntax of the string token at `index`, when it interpolates.
fn holes_of(fragment: &str, tokens: &[Token], index: usize, language: Language) -> Option<Holes> {
    match language {
        Language::Python => {
            let prefix = adjacent_before(tokens, index)
                .filter(|previous| previous.kind == TokenKind::Identifier)?
                .text(fragment);
            (is_python_prefix(prefix) && prefix.chars().any(|c| "fFtT".contains(c))).then(|| {
                Holes {
                    backslash_paren: false,
                    escapes: !prefix.chars().any(|c| "rR".contains(c)),
                    doubled: false,
                }
            })
        }
        Language::CSharp if csharp_interpolated(fragment, tokens, index) => {
            let verbatim = adjacent_before(tokens, index)
                .is_some_and(|previous| previous.text(fragment) == "@")
                || index
                    .checked_sub(1)
                    .and_then(|before| adjacent_before(tokens, before))
                    .is_some_and(|previous| previous.text(fragment) == "@");
            Some(Holes {
                backslash_paren: false,
                escapes: !verbatim,
                doubled: verbatim,
            })
        }
        Language::Swift => Some(Holes {
            backslash_paren: true,
            escapes: true,
            doubled: false,
        }),
        _ => None,
    }
}

/// The true end of an interpolating string literal whose first quote is at `open`, skipping
/// string literals nested inside its holes. `None` when it does not end before `limit` or a
/// single-line literal meets a newline — the tokenizer's own end then stands.
fn interpolated_end(source: &str, open: usize, limit: usize, holes: Holes) -> Option<usize> {
    let bytes = source.as_bytes();
    let quote = *bytes.get(open)?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let triple = bytes.get(open + 1) == Some(&quote) && bytes.get(open + 2) == Some(&quote);
    let mut index = open + if triple { 3 } else { 1 };
    while index < limit {
        let current = bytes[index];
        let next = bytes.get(index + 1).copied();
        if holes.escapes && current == b'\\' {
            if holes.backslash_paren && next == Some(b'(') {
                index = naive_close(source, index + 2, limit, b'(', b')')? + 1;
            } else {
                index += 2;
            }
            continue;
        }
        if current == quote {
            if triple {
                if next == Some(quote) && bytes.get(index + 2) == Some(&quote) {
                    return Some(index + 3);
                }
            } else if holes.doubled && next == Some(quote) {
                index += 2;
                continue;
            } else {
                return Some(index + 1);
            }
        }
        if !holes.backslash_paren && current == b'{' {
            if next == Some(b'{') {
                index += 2;
            } else {
                index = naive_close(source, index + 1, limit, b'{', b'}')? + 1;
            }
            continue;
        }
        if current == b'\n' && !triple && !holes.doubled {
            return None;
        }
        index += 1;
    }
    None
}

fn push(out: &mut Vec<Region>, start: usize, end: usize, kind: Kind) {
    if start < end {
        out.push(Region { start, end, kind });
    }
}

fn is_comment_start(text: &str, language: Language) -> bool {
    let syntax = language.syntax();
    syntax
        .line_comments
        .iter()
        .any(|marker| text.starts_with(marker))
        || syntax
            .block_comment
            .is_some_and(|(open, _)| text.starts_with(open))
}

/// The token right before `index`, when nothing separates the two.
fn adjacent_before(tokens: &[Token], index: usize) -> Option<&Token> {
    let current = tokens.get(index)?;
    let previous = tokens.get(index.checked_sub(1)?)?;
    (previous.end == current.start).then_some(previous)
}

fn is_python_prefix(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 2
        && text
            .chars()
            .all(|character| "rRbBuUfFtT".contains(character))
}

fn is_c_prefix(text: &str) -> bool {
    matches!(
        text,
        "L" | "u" | "U" | "u8" | "R" | "LR" | "uR" | "UR" | "u8R"
    )
}

/// Whether the identifier at `index` is the prefix of the string literal right after it.
fn is_string_prefix(fragment: &str, tokens: &[Token], index: usize, language: Language) -> bool {
    let Some(next) = tokens.get(index + 1) else {
        return false;
    };
    if !matches!(next.kind, TokenKind::String | TokenKind::Unterminated)
        || adjacent_before(tokens, index + 1).is_none()
    {
        return false;
    }
    let text = tokens[index].text(fragment);
    match language {
        Language::Python => is_python_prefix(text),
        Language::C | Language::Cpp => is_c_prefix(text),
        _ => false,
    }
}

/// Emits the regions of the string literal token at `index`, which really ends at `end`.
fn string_token(
    source: &str,
    base: usize,
    tokens: &[Token],
    index: usize,
    end: usize,
    language: Language,
    out: &mut Vec<Region>,
) {
    let start = base + tokens[index].start;
    let text = &source[start..end];
    // Rust raw and byte strings carry their prefix inside the token: `b"..."`, `br#"..."#`.
    let prefix = text.bytes().take_while(u8::is_ascii_alphabetic).count();
    let fragment = &source[base..];
    let (fields, nested) = match language {
        Language::JavaScript | Language::TypeScript if text.starts_with('`') => {
            (template_fields(source, start, end), Some(language))
        }
        Language::Python => match adjacent_before(tokens, index) {
            Some(previous)
                if previous.kind == TokenKind::Identifier
                    && is_python_prefix(previous.text(fragment))
                    && previous
                        .text(fragment)
                        .chars()
                        .any(|character| "fFtT".contains(character)) =>
            {
                let raw = previous
                    .text(fragment)
                    .chars()
                    .any(|character| "rR".contains(character));
                (
                    python_string_fields(source, start, end, raw),
                    Some(language),
                )
            }
            _ => (Vec::new(), None),
        },
        Language::Rust => (rust_string_fields(text, start), Some(language)),
        Language::CSharp if csharp_interpolated(fragment, tokens, index) => {
            (csharp_fields(source, start, end), Some(language))
        }
        Language::Swift => (swift_fields(source, start, end), Some(language)),
        Language::Bash if text.starts_with('"') => {
            (dollar_fields(source, start, end, true), Some(language))
        }
        Language::Terraform if text.starts_with('"') => {
            (dollar_fields(source, start, end, false), Some(language))
        }
        Language::Html if html_binding(fragment, tokens, index) => {
            let (open, close) = content_bounds(text, 0);
            (
                vec![(start + open, start + close)],
                Some(Language::JavaScript),
            )
        }
        _ => (Vec::new(), None),
    };
    emit_string(out, source, start, end, prefix, &fields, nested);
}

/// Emits a string as text, with each field's code as `Interpolation` and anything nested inside
/// a field (a string in a template expression, say) as what it is.
fn emit_string(
    out: &mut Vec<Region>,
    source: &str,
    start: usize,
    end: usize,
    prefix: usize,
    fields: &[(usize, usize)],
    nested: Option<Language>,
) {
    push(out, start, start + prefix, Kind::Skip);
    let mut cursor = start + prefix;
    for &(from, to) in fields {
        if from < cursor || to > end || from > to {
            continue;
        }
        push(out, cursor, from, Kind::Text);
        let inner = nested.map_or_else(Vec::new, |language| {
            token_regions(source, from, to, language)
        });
        let mut gap = from;
        for region in inner {
            push(out, gap, region.start, Kind::Interpolation);
            out.push(region);
            gap = region.end;
        }
        push(out, gap, to, Kind::Interpolation);
        cursor = to;
    }
    push(out, cursor, end, Kind::Text);
}

/// Opening-quote width and the content range of a quoted literal, relative to `text`.
///
/// `prefix` bytes are skipped first. A triple quote (`"""`, `'''`) opens a triple-quoted
/// literal; an unterminated literal's content runs to the end of the text.
fn content_bounds(text: &str, prefix: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let Some(&quote) = bytes.get(prefix) else {
        return (bytes.len(), bytes.len());
    };
    let triple =
        bytes.len() >= prefix + 6 && bytes[prefix + 1] == quote && bytes[prefix + 2] == quote;
    let width = if triple { 3 } else { 1 };
    let open = prefix + width;
    let closed = bytes.len() >= open + width
        && bytes[bytes.len() - width..]
            .iter()
            .all(|byte| *byte == quote);
    let close = if closed {
        bytes.len() - width
    } else {
        bytes.len()
    };
    (open, close.max(open))
}

/// Where the expression that starts at `from` stops, as the absolute offset of the stopping
/// punctuation and its text — the first of `stops` met outside any bracket, string or comment.
///
/// `bang_equal` makes `!=` not a stop for `!` (Python's conversion marker).
fn expression_stop(
    source: &str,
    from: usize,
    to: usize,
    language: Language,
    stops: &[&str],
    bang_equal: bool,
) -> Option<(usize, usize)> {
    let fragment = source.get(from..to)?;
    let mut depth = 0_u32;
    let mut tokens = Tokenizer::new(fragment, language).peekable();
    while let Some(token) = tokens.next() {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        let text = token.text(fragment);
        if depth == 0
            && let Some(which) = stops.iter().position(|stop| *stop == text)
        {
            let not_equal = bang_equal
                && text == "!"
                && tokens
                    .peek()
                    .is_some_and(|next| next.text(fragment) == "=" && next.start == token.end);
            if !not_equal {
                return Some((from + token.start, which));
            }
        }
        match text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// `${...}` code ranges of a JS/TS template literal `source[start..end]`.
fn template_fields(source: &str, start: usize, end: usize) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut fields = Vec::new();
    let mut index = start + 1;
    while index < end {
        match bytes[index] {
            b'\\' => index += 2,
            b'`' => break,
            b'$' if bytes.get(index + 1) == Some(&b'{') => {
                let from = index + 2;
                if let Some((close, _)) =
                    expression_stop(source, from, end, Language::JavaScript, &["}"], false)
                {
                    fields.push((from, close));
                    index = close + 1;
                } else {
                    // An unclosed field: everything after it may be code.
                    fields.push((from, end));
                    break;
                }
            }
            _ => index += 1,
        }
    }
    fields
}

/// Replacement-field code ranges of a Python f-string (or t-string) token `source[start..end]`.
fn python_string_fields(source: &str, start: usize, end: usize, raw: bool) -> Vec<(usize, usize)> {
    let (open, close) = content_bounds(&source[start..end], 0);
    let (from, to) = (start + open, start + close);
    let bytes = source.as_bytes();
    let mut fields = Vec::new();
    let mut index = from;
    while index < to {
        match bytes[index] {
            b'\\' if !raw => {
                if source[index + 1..to].starts_with("N{") {
                    index = source[index..to]
                        .find('}')
                        .map_or(to, |offset| index + offset + 1);
                } else {
                    index += 2;
                }
            }
            b'{' if index + 1 < to && bytes[index + 1] == b'{' => index += 2,
            b'}' if index + 1 < to && bytes[index + 1] == b'}' => index += 2,
            b'{' => index = python_field(source, index + 1, to, &mut fields),
            _ => index += 1,
        }
    }
    fields
}

/// One replacement field whose expression starts at `from`; returns the offset after its `}`.
fn python_field(source: &str, from: usize, to: usize, fields: &mut Vec<(usize, usize)>) -> usize {
    let bytes = source.as_bytes();
    let Some((stop, which)) =
        expression_stop(source, from, to, Language::Python, &["}", "!", ":"], true)
    else {
        fields.push((from, to));
        return to;
    };
    fields.push((from, stop));
    let mut index = stop + 1;
    if which == 0 {
        return index;
    }
    if which == 1 {
        while index < to && bytes[index] != b':' && bytes[index] != b'}' {
            index += 1;
        }
        if index >= to || bytes[index] == b'}' {
            return (index + 1).min(to);
        }
        index += 1;
    }
    // The format spec is text, but may hold nested replacement fields.
    while index < to {
        match bytes[index] {
            b'{' => index = python_field(source, index + 1, to, fields),
            b'}' => return index + 1,
            _ => index += 1,
        }
    }
    to
}

/// Whether the C# string token at `index` is interpolated: `$"..."`, `$@"..."`, `@$"..."`.
fn csharp_interpolated(fragment: &str, tokens: &[Token], index: usize) -> bool {
    let Some(previous) = adjacent_before(tokens, index) else {
        return false;
    };
    match previous.text(fragment) {
        "$" => true,
        "@" => {
            adjacent_before(tokens, index - 1).is_some_and(|before| before.text(fragment) == "$")
        }
        _ => false,
    }
}

/// Interpolation code ranges of a C# interpolated string token `source[start..end]`.
fn csharp_fields(source: &str, start: usize, end: usize) -> Vec<(usize, usize)> {
    let (open, close) = content_bounds(&source[start..end], 0);
    let (from, to) = (start + open, start + close);
    let bytes = source.as_bytes();
    let mut fields = Vec::new();
    let mut index = from;
    while index < to {
        match bytes[index] {
            b'{' if index + 1 < to && bytes[index + 1] == b'{' => index += 2,
            b'}' if index + 1 < to && bytes[index + 1] == b'}' => index += 2,
            b'{' => {
                let field = index + 1;
                let Some((stop, which)) =
                    expression_stop(source, field, to, Language::CSharp, &["}", ":", ","], false)
                else {
                    fields.push((field, to));
                    break;
                };
                fields.push((field, stop));
                index = if which == 0 {
                    stop + 1
                } else {
                    source[stop..to]
                        .find('}')
                        .map_or(to, |offset| stop + offset + 1)
                };
            }
            _ => index += 1,
        }
    }
    fields
}

/// `\(...)` code ranges of a Swift string token `source[start..end]`.
fn swift_fields(source: &str, start: usize, end: usize) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut fields = Vec::new();
    let mut index = start;
    while index < end {
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        if bytes.get(index + 1) != Some(&b'(') {
            index += 2;
            continue;
        }
        let from = index + 2;
        if let Some((close, _)) = expression_stop(source, from, end, Language::Swift, &[")"], false)
        {
            fields.push((from, close));
            index = close + 1;
        } else {
            fields.push((from, end));
            break;
        }
    }
    fields
}

/// `${...}`, `$(...)`, `` `...` `` and `$name` code ranges of a double-quoted shell string, or
/// `${...}` / `%{...}` ranges of a Terraform string.
fn dollar_fields(source: &str, start: usize, end: usize, shell: bool) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut fields = Vec::new();
    let mut index = start + 1;
    while index < end {
        let current = bytes[index];
        let next = bytes.get(index + 1).copied();
        if current == b'\\' && shell {
            index += 2;
            continue;
        }
        if !shell && current == b'$' && next == Some(b'$') {
            index += 2;
            continue;
        }
        let opens = match (current, next) {
            (b'$', Some(b'{')) => Some(b'}'),
            (b'%', Some(b'{')) if !shell => Some(b'}'),
            (b'$', Some(b'(')) if shell => Some(b')'),
            _ => None,
        };
        if let Some(closer) = opens {
            let from = index + 2;
            let close = naive_close(source, from, end, bytes[index + 1], closer).unwrap_or(end);
            fields.push((from, close));
            index = close + 1;
            continue;
        }
        if shell && current == b'`' {
            let from = index + 1;
            let close = source[from..end]
                .find('`')
                .map_or(end, |offset| from + offset);
            fields.push((from, close));
            index = close + 1;
            continue;
        }
        if shell
            && current == b'$'
            && next.is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        {
            let from = index + 1;
            let length = source[from..end]
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                .count();
            fields.push((from, from + length));
            index = from + length;
            continue;
        }
        index += 1;
    }
    fields
}

/// The offset of the `close` byte matching an already-consumed `open`, skipping quoted runs.
fn naive_close(source: &str, from: usize, to: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0_u32;
    let mut index = from;
    while index < to {
        let current = bytes[index];
        if current == b'\\' {
            index += 2;
            continue;
        }
        if current == b'"' || current == b'\'' {
            let mut inner = index + 1;
            while inner < to && bytes[inner] != current {
                inner += if bytes[inner] == b'\\' { 2 } else { 1 };
            }
            index = inner + 1;
            continue;
        }
        if current == close {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
        } else if current == open {
            depth += 1;
        }
        index += 1;
    }
    None
}

/// Whether the HTML string token at `index` is the value of a framework binding attribute,
/// whose contents are a JavaScript expression rather than text.
fn html_binding(fragment: &str, tokens: &[Token], index: usize) -> bool {
    let significant = |position: usize| {
        (0..position)
            .rev()
            .find(|&at| !matches!(tokens[at].kind, TokenKind::Whitespace | TokenKind::Newline))
    };
    let Some(equals) = significant(index) else {
        return false;
    };
    if tokens[equals].text(fragment) != "=" {
        return false;
    }
    let Some(attribute) = significant(equals) else {
        return false;
    };
    let text = tokens[attribute].text(fragment);
    if tokens[attribute].kind == TokenKind::Punctuation {
        // Angular `[prop]="x"`, `(event)="f()"`, `[(ngModel)]="x"`.
        return matches!(text, "]" | ")");
    }
    let lower = text.to_ascii_lowercase();
    let starred = attribute
        .checked_sub(1)
        .is_some_and(|before| matches!(tokens[before].text(fragment), "*" | "#"));
    starred
        || lower.starts_with(':')
        || lower.starts_with('@')
        || lower.starts_with("v-")
        || lower.starts_with("x-")
        || lower.starts_with("ng-")
        || (lower.starts_with("on") && lower.len() > 2)
}

/// Format-argument code ranges of a Rust string literal `text` (absolute base `start`).
///
/// Only plain and raw strings can be format strings; byte and C strings report none.
pub(crate) fn rust_string_fields(text: &str, start: usize) -> Vec<(usize, usize)> {
    let prefix = text.bytes().take_while(u8::is_ascii_alphabetic).count();
    let letters = &text[..prefix];
    if !matches!(letters, "" | "r") || !text[prefix..].starts_with(['"', '#']) {
        return Vec::new();
    }
    let hashes = text[prefix..]
        .bytes()
        .take_while(|byte| *byte == b'#')
        .count();
    let open = prefix + hashes + 1;
    let close = text.len().saturating_sub(hashes + 1).max(open);
    let Some(content) = text.get(open..close) else {
        return Vec::new();
    };
    rust_format_fields(content, letters.is_empty())
        .into_iter()
        .map(|(from, to)| (start + open + from, start + open + to))
        .collect()
}

/// Named arguments and `name$` counts of format fields in a string's contents.
fn rust_format_fields(content: &str, escapes: bool) -> Vec<(usize, usize)> {
    let bytes = content.as_bytes();
    let mut fields = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if escapes => {
                if content[index + 1..].starts_with("u{") {
                    index = content[index..]
                        .find('}')
                        .map_or(bytes.len(), |offset| index + offset + 1);
                } else {
                    index += 2;
                }
            }
            b'{' if bytes.get(index + 1) == Some(&b'{') => index += 2,
            b'}' if bytes.get(index + 1) == Some(&b'}') => index += 2,
            b'{' => {
                let field = index + 1;
                let Some(length) = content[field..].find(['}', '{']) else {
                    break;
                };
                let body = &content[field..field + length];
                let (argument, spec) = body.split_once(':').unwrap_or((body, ""));
                let leading = argument.len() - argument.trim_start().len();
                let trimmed = argument.trim();
                if is_rust_identifier(trimmed) {
                    fields.push((field + leading, field + leading + trimmed.len()));
                }
                let spec_start = field + argument.len() + 1;
                for (offset, counted) in dollar_counts(spec) {
                    fields.push((spec_start + offset, spec_start + offset + counted.len()));
                }
                index = field + length + usize::from(content[field + length..].starts_with('}'));
            }
            _ => index += 1,
        }
    }
    fields
}

/// `width` in a format spec like `>width$` or `.prec$`.
fn dollar_counts(spec: &str) -> Vec<(usize, &str)> {
    let mut counts = Vec::new();
    let mut index = 0;
    let bytes = spec.as_bytes();
    while index < bytes.len() {
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            let length = spec[index..]
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                .count();
            if spec[index + length..].starts_with('$') {
                counts.push((index, &spec[index..index + length]));
            }
            index += length;
        } else {
            index += 1;
        }
    }
    counts
}

fn is_rust_identifier(text: &str) -> bool {
    let text = text.strip_prefix("r#").unwrap_or(text);
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_')
        && text != "_"
}

// ---------------------------------------------------------------------------------------------
// Rust through proc_macro2
// ---------------------------------------------------------------------------------------------

/// Regions of a Rust file lexed by `proc_macro2`, or `None` when it does not lex.
///
/// Identifiers and literals are the only tokens a whole word can fall inside. Everything
/// between the tokens the source really spells is whitespace or a comment — a doc comment
/// becomes `#[doc = "..."]` tokens whose spans cover the comment, and they are recognised as
/// not spelled by their text not matching the source.
fn rust_regions(source: &str) -> Option<Vec<Region>> {
    let stream = proc_macro2::TokenStream::from_str(source).ok()?;
    let mut covered = Vec::new();
    let mut literals = Vec::new();
    walk(stream, source, &mut covered, &mut literals);
    covered.sort_unstable();
    let mut out = Vec::new();
    for &(start, _) in &covered {
        // The `r#` of a raw identifier is not an occurrence of a name `r`.
        if source[start..].starts_with("r#") && !literals.iter().any(|literal| literal.0 == start) {
            push(&mut out, start, start + 2, Kind::Skip);
        }
    }
    let mut cursor = 0;
    for (start, end) in covered {
        push(&mut out, cursor, start, Kind::Comment);
        cursor = cursor.max(end);
    }
    push(&mut out, cursor, source.len(), Kind::Comment);
    for (start, end) in literals {
        let text = &source[start..end];
        if text.starts_with(|character: char| character.is_ascii_digit()) {
            continue;
        }
        let prefix = text.bytes().take_while(u8::is_ascii_alphabetic).count();
        let fields = rust_string_fields(text, start);
        emit_string(
            &mut out,
            source,
            start,
            end,
            prefix,
            &fields,
            Some(Language::Rust),
        );
    }
    out.sort_unstable_by_key(|region| region.start);
    Some(out)
}

fn walk(
    stream: proc_macro2::TokenStream,
    source: &str,
    covered: &mut Vec<(usize, usize)>,
    literals: &mut Vec<(usize, usize)>,
) {
    use proc_macro2::{Delimiter, TokenTree};
    let spelled = |range: std::ops::Range<usize>, text: &str| {
        (source.get(range.clone()) == Some(text)).then_some((range.start, range.end))
    };
    for tree in stream {
        match tree {
            TokenTree::Group(group) => {
                let delimiters = match group.delimiter() {
                    Delimiter::Parenthesis => Some(("(", ")")),
                    Delimiter::Bracket => Some(("[", "]")),
                    Delimiter::Brace => Some(("{", "}")),
                    Delimiter::None => None,
                };
                if let Some((open, close)) = delimiters {
                    covered.extend(spelled(group.span_open().byte_range(), open));
                    covered.extend(spelled(group.span_close().byte_range(), close));
                }
                walk(group.stream(), source, covered, literals);
            }
            TokenTree::Ident(ident) => {
                covered.extend(spelled(ident.span().byte_range(), &ident.to_string()));
            }
            TokenTree::Punct(punct) => {
                let mut text = [0_u8; 4];
                covered.extend(spelled(
                    punct.span().byte_range(),
                    punct.as_char().encode_utf8(&mut text),
                ));
            }
            TokenTree::Literal(literal) => {
                if let Some(range) = spelled(literal.span().byte_range(), &literal.to_string()) {
                    covered.push(range);
                    literals.push(range);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Extensions the tokenizer does not know
// ---------------------------------------------------------------------------------------------

/// How a trivia-scanned language interpolates into its strings.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Interpolates {
    Never,
    /// `$name` and `${expr}` — Kotlin, Dart, Groovy, Scala (after an interpolator).
    Dollar,
    /// `$name`, `${name}` and `{$expr}` — PHP.
    Php,
    /// `#{expr}` — Ruby.
    Hash,
}

fn interpolation_style(extension: &str) -> (Interpolates, &'static [char]) {
    match extension.to_ascii_lowercase().as_str() {
        "kt" | "kts" | "groovy" | "gradle" | "scala" | "sc" => (Interpolates::Dollar, &['"']),
        "dart" => (Interpolates::Dollar, &['"', '\'']),
        "php" => (Interpolates::Php, &['"']),
        "rb" => (Interpolates::Hash, &['"']),
        _ => (Interpolates::Never, &[]),
    }
}

fn trivia_regions(source: &str, extension: &str) -> Vec<Region> {
    let (style, quotes) = interpolation_style(extension);
    let scala = matches!(extension.to_ascii_lowercase().as_str(), "scala" | "sc");
    let mut out = Vec::new();
    for (start, end, kind) in trivia(source, true) {
        if kind == TriviaKind::Comment {
            push(&mut out, start, end, Kind::Comment);
            continue;
        }
        let opens = source[start..]
            .chars()
            .next()
            .is_some_and(|quote| quotes.contains(&quote));
        // A Scala string interpolates only after an interpolator such as `s` or `f`.
        let interpolator = !scala
            || source[..start]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_');
        let fields = if style != Interpolates::Never && opens && interpolator {
            trivia_fields(source, start, end, style)
        } else {
            Vec::new()
        };
        emit_string(&mut out, source, start, end, 0, &fields, None);
    }
    out
}

fn trivia_fields(
    source: &str,
    start: usize,
    end: usize,
    style: Interpolates,
) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut fields = Vec::new();
    let mut index = start + 1;
    while index < end {
        let current = bytes[index];
        let next = bytes.get(index + 1).copied();
        if current == b'\\' {
            index += 2;
            continue;
        }
        let braced = matches!(
            (style, current, next),
            (Interpolates::Dollar | Interpolates::Php, b'$', Some(b'{'))
                | (Interpolates::Php, b'{', Some(b'$'))
                | (Interpolates::Hash, b'#', Some(b'{'))
        );
        if braced {
            let from = if current == b'{' {
                index + 1
            } else {
                index + 2
            };
            let close = naive_close(source, from, end, b'{', b'}').unwrap_or(end);
            fields.push((from, close));
            index = close + 1;
            continue;
        }
        if matches!(style, Interpolates::Dollar | Interpolates::Php)
            && current == b'$'
            && next.is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        {
            let from = index + 1;
            let length = source[from..end]
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                .count();
            fields.push((from, from + length));
            index = from + length;
            continue;
        }
        index += 1;
    }
    fields
}

mod jsx;

pub(crate) use jsx::Layout as JsxLayout;

#[cfg(test)]
mod tests;
