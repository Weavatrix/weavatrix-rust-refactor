//! What a match sits in: code, an interpolation, string text, a comment, or ground the scan
//! cannot prove.
//!
//! The classification is [`crate::lexical::context_ranges`], corrected where it is known to
//! misread:
//!
//! * Rust: a `{name}` field is a capture only in a format string ([`super::rust_format`]); a
//!   field whose string cannot be told is [`Site::MaybeCapture`]. When `proc_macro2` refuses a
//!   file, the tokenizer fallback still misreads `b"\""`, so no match in that file is
//!   classified: each is [`Site::Unlexed`].
//! * JavaScript and TypeScript: a `'...'` or `"..."` literal cannot cross a line, and a quote
//!   glued to a word opens none. The tokenizer reads both as a string that hides the code after
//!   it, so the file is lexed again after the stray quote. JSX text and attribute values are
//!   exempt: they follow JSX's rules, where a quote opens nothing and a value may cross lines
//!   ([`crate::lexical::Reading::markup`]). A file with more stray quotes than [`MAX_RELEX`] is
//!   [`Site::Unlexed`] from the last one on, and so is a file from the JSX the lexer could not
//!   read with certainty ([`crate::lexical::Reading::unread_from`]).
//! * HTML, Vue and Svelte: the markup reader's classification stands — element text and plain
//!   attribute values are string text, template expressions and `<script>` blocks code. Markup
//!   it could not read with certainty, and a script literal the tokenizer misread (one that
//!   crosses a line or follows a word), make every match from there on [`Site::Unlexed`].
//! * Rust and Python doc tests: a match in a doc comment's code block or a doctest example is
//!   read again as the code it is ([`super::doc_sites`]): [`Site::DocTest`] when it is code
//!   there, [`Site::DocTestUnproven`] when the scan cannot tell.
//! * Python: the name in a `{name}` field of a string that `.format(...)` or `.format_map(...)`
//!   is called on is [`Site::FormatField`] ([`super::python_format`]): the call's keyword may
//!   be renamed with it or not, and a field left behind raises `KeyError`.

use super::doc_sites::DocSites;
use super::{python_format, rust_format};
use crate::lexical::{Context, context_ranges, on_fresh_thread, reading};
use std::path::Path;
use std::str::FromStr;
use weavatrix_parse::Language;

/// How many stray quotes one file is lexed again after before the rest of it is unproven.
const MAX_RELEX: usize = 64;

/// Words after which a JavaScript literal may follow with no space: `return"x"`, `case'a'`.
const WORDS_BEFORE_A_LITERAL: [&str; 20] = [
    "return",
    "case",
    "typeof",
    "in",
    "of",
    "from",
    "import",
    "export",
    "delete",
    "void",
    "throw",
    "new",
    "else",
    "do",
    "yield",
    "await",
    "instanceof",
    "default",
    "extends",
    "satisfies",
];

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
    /// A `{name}` field of a Rust string that may or may not be a format capture.
    MaybeCapture,
    /// Where strings and comments are is unproven at this match.
    Unlexed,
    /// Code in a doc test, which `cargo test --doc` or `doctest` runs: code, as far as a
    /// replace goes.
    DocTest,
    /// In a doc test, where the scan cannot tell code from text: a doctest's expected output, a
    /// block it cannot lex, a match across the comment markers.
    DocTestUnproven,
    /// The name of a `{name}` field of a Python string that `.format(...)` fills: the keyword
    /// argument or mapping key it names may or may not be renamed with it.
    FormatField,
}

impl Site {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "CODE",
            Self::Interpolation => "INTERPOLATION",
            Self::Text(context) => context.as_str(),
            Self::Mixed => "MIXED",
            Self::MaybeCapture | Self::FormatField => "MAYBE_INTERPOLATION",
            Self::Unlexed => "UNLEXED",
            Self::DocTest | Self::DocTestUnproven => "DOC_TEST",
        }
    }
}

/// The languages whose classification is corrected here.
enum Corrected {
    Rust,
    Script,
    Markup,
    Python,
}

fn corrected(path: &str) -> Option<Corrected> {
    let extension = Path::new(path).extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("rs") {
        return Some(Corrected::Rust);
    }
    match Language::from_extension(extension)? {
        Language::JavaScript | Language::TypeScript => Some(Corrected::Script),
        Language::Html => Some(Corrected::Markup),
        Language::Python => Some(Corrected::Python),
        _ => None,
    }
}

/// What every byte of one file is.
pub(super) struct Classifier {
    ranges: Vec<(usize, usize, Context)>,
    /// Interpolation ranges that may or may not be format captures, by start.
    maybe: Vec<(usize, usize)>,
    /// The names in Python `{name}` fields a `str.format` call fills, sorted.
    format_fields: Vec<(usize, usize)>,
    /// From this offset on, where strings and comments are is unproven.
    unlexed_from: Option<usize>,
    /// The file's doc tests, whose text is code.
    doc_tests: DocSites,
}

impl Classifier {
    pub(super) fn new(path: &str, source: &str) -> Self {
        let mut classifier = Self::plain(path, source);
        classifier.doc_tests = DocSites::of(path, source, &classifier.ranges);
        classifier
    }

    /// A file classified by its lexer and the corrections here, its doc tests left as the text
    /// they look like: how a doc test's own code is read.
    pub(super) fn plain(path: &str, source: &str) -> Self {
        let corrected = corrected(path);
        let (ranges, maybe, unlexed_from) = match corrected {
            Some(Corrected::Rust) => rust(path, source),
            Some(Corrected::Script) => {
                let (ranges, unlexed_from) = relexed(path, source);
                (ranges, Vec::new(), unlexed_from)
            }
            Some(Corrected::Markup) => markup(path, source),
            Some(Corrected::Python) | None => (context_ranges(path, source), Vec::new(), None),
        };
        let format_fields = if matches!(corrected, Some(Corrected::Python)) {
            python_format::fields(source, &ranges)
        } else {
            Vec::new()
        };
        Self {
            ranges,
            maybe,
            format_fields,
            unlexed_from,
            doc_tests: DocSites::default(),
        }
    }

    fn is_maybe(&self, start: usize) -> bool {
        self.maybe
            .binary_search_by_key(&start, |range| range.0)
            .is_ok()
    }

    /// What the match `start..end` covers. Whitespace between two classified ranges is neither
    /// code nor text; text in a doc test is read as the code it may be, and a Python format
    /// field's name as the argument it may name.
    pub(super) fn site(&self, source: &str, start: usize, end: usize) -> Site {
        let site = self.lexical_site(source, start, end);
        if !matches!(site, Site::Text(_)) {
            return site;
        }
        if let Some(in_doc_test) = self.doc_tests.site(source, start, end) {
            return in_doc_test;
        }
        let first = self.format_fields.partition_point(|field| field.1 <= start);
        if site == Site::Text(Context::StringText)
            && self
                .format_fields
                .get(first)
                .is_some_and(|field| field.0 < end)
        {
            return Site::FormatField;
        }
        site
    }

    /// [`Self::site`] by the file's own lexing alone.
    fn lexical_site(&self, source: &str, start: usize, end: usize) -> Site {
        if self.unlexed_from.is_some_and(|from| end > from) {
            return Site::Unlexed;
        }
        let bytes = source.as_bytes();
        let mut index = self.ranges.partition_point(|range| range.1 <= start);
        let mut cursor = start;
        let (mut code, mut interpolation, mut maybe, mut trivia) = (false, false, false, None);
        while cursor < end {
            let next = self.ranges.get(index).filter(|range| range.0 < end);
            let gap_end = next.map_or(end, |range| range.0.max(cursor));
            if bytes
                .get(cursor..gap_end)
                .is_some_and(|gap| gap.iter().any(|byte| !byte.is_ascii_whitespace()))
            {
                code = true;
            }
            let Some(&(range_start, range_end, context)) = next else {
                break;
            };
            if context == Context::Interpolation {
                interpolation = true;
                maybe |= self.is_maybe(range_start);
            } else {
                trivia.get_or_insert(context);
            }
            cursor = range_end.max(cursor);
            index += 1;
        }
        match trivia {
            None if interpolation && !code && maybe => Site::MaybeCapture,
            None if interpolation && !code => Site::Interpolation,
            None => Site::Code,
            Some(context) if !code && !interpolation => Site::Text(context),
            Some(_) => Site::Mixed,
        }
    }
}

/// What [`Classifier::plain`] keeps of a file: its ranges, the interpolations that may or may
/// not be format captures, and where it stops being certain.
type Classified = (
    Vec<(usize, usize, Context)>,
    Vec<(usize, usize)>,
    Option<usize>,
);

/// A Rust file through `proc_macro2`, its format strings settled; unproven throughout when that
/// lexer refuses it.
fn rust(path: &str, source: &str) -> Classified {
    let lexes =
        on_fresh_thread(|| proc_macro2::TokenStream::from_str(source).is_ok()).unwrap_or(false);
    if !lexes {
        return (Vec::new(), Vec::new(), Some(0));
    }
    let mut ranges = context_ranges(path, source);
    let mut maybe = rust_format::settle(source, &mut ranges);
    maybe.sort_unstable();
    (ranges, maybe, None)
}

/// An HTML, Vue or Svelte file, read as markup. A script literal the tokenizer misread cannot
/// be lexed again from the middle of a script block the way [`relexed`] does for a script
/// file, so the file is unproven from there on.
fn markup(path: &str, source: &str) -> Classified {
    let read = reading(path, source);
    let stray = read
        .ranges
        .iter()
        .find(|&&(start, end, context)| {
            context == Context::StringText
                && !read.is_markup(start, end)
                && misread(source, start, end)
        })
        .map(|range| range.0);
    let unlexed_from = match (read.unread_from, stray) {
        (Some(unread), Some(stray)) => Some(unread.min(stray)),
        (unread, stray) => unread.or(stray),
    };
    (read.ranges, Vec::new(), unlexed_from)
}

/// The ranges of a JavaScript or TypeScript file, lexed again after every stray quote, and
/// where the scan stopped trusting them when there were too many.
fn relexed(path: &str, source: &str) -> (Vec<(usize, usize, Context)>, Option<usize>) {
    let mut ranges = Vec::new();
    let mut base = 0;
    for _ in 0..=MAX_RELEX {
        let rest = source.get(base..).unwrap_or_default();
        let read = reading(path, rest);
        let part = &read.ranges;
        let stray = part.iter().position(|&(start, end, context)| {
            context == Context::StringText
                && !read.is_markup(start, end)
                && misread(source, base + start, base + end)
        });
        let cut = stray.unwrap_or(part.len());
        ranges.extend(
            part.iter()
                .take(cut)
                .map(|&(start, end, context)| (base + start, base + end, context)),
        );
        let Some(stray) = stray else {
            return (ranges, read.unread_from.map(|from| base + from));
        };
        // The quote or slash opens no literal; what follows it is lexed again as code. Both
        // are one byte, so the next offset is a character boundary.
        base += part.get(stray).map_or(rest.len(), |range| range.0) + 1;
    }
    (ranges, Some(base))
}

/// Whether the string text `start..end` is a literal the tokenizer misread: a quoted string
/// that crosses a line or never closes, a quote glued to a word, or a regular expression that
/// crosses a line or never closes.
fn misread(source: &str, start: usize, end: usize) -> bool {
    let Some(text) = source.get(start..end) else {
        return false;
    };
    match text.as_bytes().first() {
        Some(&quote @ (b'\'' | b'"')) => {
            glued_to_word(source, start) || !closes_on_its_line(text.as_bytes(), quote)
        }
        Some(b'/') => !regex_closes_on_its_line(text.as_bytes()),
        _ => false,
    }
}

/// Whether a quoted literal ends at its own closing quote without crossing a line. A
/// backslash before a line end continues the line.
fn closes_on_its_line(text: &[u8], quote: u8) -> bool {
    let mut index = 1;
    while let Some(&byte) = text.get(index) {
        match byte {
            b'\\' => {
                index += if text.get(index + 1..index + 3) == Some(b"\r\n") {
                    3
                } else {
                    2
                };
            }
            b'\n' | b'\r' => return false,
            _ if byte == quote => return index + 1 == text.len(),
            _ => index += 1,
        }
    }
    false
}

/// Whether a regular expression literal closes on its line, flags allowed after it.
fn regex_closes_on_its_line(text: &[u8]) -> bool {
    let mut index = 1;
    let mut class = false;
    while let Some(&byte) = text.get(index) {
        match byte {
            b'\n' | b'\r' => return false,
            b'\\' if matches!(text.get(index + 1), Some(b'\n' | b'\r')) => return false,
            b'\\' => index += 2,
            b'[' => {
                class = true;
                index += 1;
            }
            b']' => {
                class = false;
                index += 1;
            }
            b'/' if !class => {
                return text
                    .get(index + 1..)
                    .is_some_and(|flags| flags.iter().all(u8::is_ascii_alphabetic));
            }
            _ => index += 1,
        }
    }
    false
}

/// Whether the quote at `start` follows a word with no space, which no literal does except
/// after a keyword.
fn glued_to_word(source: &str, start: usize) -> bool {
    let before = source.get(..start).unwrap_or_default();
    let word_start = before
        .char_indices()
        .rev()
        .take_while(|(_, character)| {
            character.is_alphanumeric() || *character == '_' || *character == '$'
        })
        .last()
        .map(|(index, _)| index);
    word_start.is_some_and(|word_start| {
        !WORDS_BEFORE_A_LITERAL.contains(&before.get(word_start..).unwrap_or_default())
    })
}

#[cfg(test)]
mod tests {
    use super::{Classifier, Site, misread};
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
    fn a_rust_capture_is_code_only_in_a_format_string() {
        let source = "fn f(w: u32) -> String {\n    let d = \"{w}\";\n    if !(w > 1) { return format!(\"{w}{d}\"); }\n    m!(\"{w}\");\n    d.to_owned()\n}\n";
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
        let in_unknown = source.find("m!(\"{w}").expect("macro") + 5;
        assert_eq!(
            Classifier::new("a.rs", source).site(source, in_unknown, in_unknown + 1),
            Site::MaybeCapture,
            "an unknown macro may or may not format"
        );
    }

    #[test]
    fn a_rust_file_that_does_not_lex_is_unlexed_everywhere() {
        let source = "fn a() { let _q = b\"\\\"\"; probe(1) }\n}\n";
        assert_eq!(site_of("a.rs", source, "probe", 0), Site::Unlexed);
        assert_eq!(site_of("a.rs", source, "_q", 0), Site::Unlexed);
    }

    #[test]
    fn a_stray_quote_in_jsx_text_does_not_hide_the_code_after_it() {
        let source = "const V = () => <p>Don't {widget(1)}</p>\nconst after = widget(2)\nconst s = 'widget'\n";
        for path in ["v.jsx", "v.tsx", "v.js"] {
            assert_eq!(site_of(path, source, "widget", 0), Site::Code, "{path}");
            assert_eq!(site_of(path, source, "widget", 1), Site::Code, "{path}");
            assert_eq!(
                site_of(path, source, "widget", 2),
                Site::Text(Context::StringText),
                "{path}: a real string after the stray quote is still a string"
            );
        }
    }

    #[test]
    fn misread_literals_are_told_from_real_ones() {
        let read = |source: &str| {
            misread(
                source,
                source.find(['\'', '"', '/']).expect("literal"),
                source.len(),
            )
        };
        assert!(!read("x = 'a'"));
        assert!(!read("return'a'"));
        assert!(!read("x = 'a\\\nb'"), "a backslash continues the line");
        assert!(read("Don't"));
        assert!(read("x = 'a\nb'"));
        assert!(read("x = 'a"));
        assert!(!read("x = /a[/]b/gi"));
        assert!(read("x = /a\nb/"));
    }
}
