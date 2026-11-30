//! Text matches inside doc tests, read again as the code they are.
//!
//! A Rust doc test sits in a comment and a Python doctest in a string, so the lexer reports a
//! match in either as text and the default scan would skip it. But `cargo test --doc` compiles
//! the one and `doctest` runs the other: a rename that leaves a call there behind passes the
//! build and fails the tests, under a plan that said `COMPLETE`.
//!
//! Where the doc tests are is [`crate::operations::doc_tests`] (for Rust, the blocks rename's
//! name net reads). Each test's code lines are lexed again on their own — comment markers,
//! hidden-line `#` and prompts blanked, offsets kept — so a match there is code
//! ([`Site::DocTest`], planned like any code), string text or a comment, as it would be in a
//! source file. What cannot be read that way is [`Site::DocTestUnproven`]: listed, not edited,
//! and the plan stays `PARTIAL`.

use super::classify::{Classifier, Site};
use crate::lexical::Context;
use crate::operations::doc_tests::{self, DocTest};
use std::cell::OnceCell;
use std::path::Path;

/// The doc tests of one file.
#[derive(Default)]
pub(super) struct DocSites {
    blocks: Vec<Block>,
}

/// One doc test, and its code read as a source of its own once a match needs it.
struct Block {
    test: DocTest,
    span: (usize, usize),
    rust: bool,
    read: OnceCell<Option<(String, Classifier)>>,
}

impl DocSites {
    /// The doc tests of `source`, a Rust or Python file whose lexical `ranges` are known.
    pub(super) fn of(path: &str, source: &str, ranges: &[(usize, usize, Context)]) -> Self {
        let extension = Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let of = |wanted: Context| {
            ranges
                .iter()
                .filter(|range| range.2 == wanted)
                .map(|range| (range.0, range.1))
                .collect::<Vec<_>>()
        };
        let (tests, rust) = match extension.as_str() {
            "rs" => (doc_tests::rust(source, &of(Context::Comment)), true),
            "py" => (doc_tests::python(source, &of(Context::StringText)), false),
            _ => return Self::default(),
        };
        Self {
            blocks: tests
                .into_iter()
                .filter_map(|test| {
                    Some(Block {
                        span: test.span()?,
                        test,
                        rust,
                        read: OnceCell::new(),
                    })
                })
                .collect(),
        }
    }

    /// What the text match `start..end` is when it falls in a doc test; `None` when it does
    /// not, and the match stays the text it is.
    pub(super) fn site(&self, source: &str, start: usize, end: usize) -> Option<Site> {
        let overlaps = |range: &&(usize, usize)| range.0 < end && start < range.1;
        let block = self.blocks.iter().find(|block| overlaps(&&block.span))?;
        if block.test.opaque.iter().any(|range| overlaps(&range)) {
            return Some(Site::DocTestUnproven);
        }
        if !block.test.code.iter().any(|range| overlaps(&range)) {
            // The comment marker or the prose between two lines of code, say.
            return None;
        }
        if !block
            .test
            .code
            .iter()
            .any(|&(from, to)| from <= start && end <= to)
        {
            // Across a line's marker or prompt: the edit would cover what is not code.
            return Some(Site::DocTestUnproven);
        }
        let Some((text, classifier)) = block.read(source) else {
            return Some(Site::DocTestUnproven);
        };
        let offset = block.span.0;
        Some(match classifier.site(text, start - offset, end - offset) {
            Site::Code | Site::Interpolation => Site::DocTest,
            Site::Unlexed | Site::DocTest | Site::DocTestUnproven => Site::DocTestUnproven,
            other => other,
        })
    }
}

impl Block {
    /// The test's code as a source of its own: the bytes of its span with everything but the
    /// code blanked (line ends kept, so offsets and lines hold), and that source classified.
    fn read(&self, source: &str) -> Option<&(String, Classifier)> {
        self.read
            .get_or_init(|| {
                let (from, to) = self.span;
                let mut bytes = source
                    .as_bytes()
                    .get(from..to)?
                    .iter()
                    .map(|&byte| {
                        if matches!(byte, b'\n' | b'\r') {
                            byte
                        } else {
                            b' '
                        }
                    })
                    .collect::<Vec<_>>();
                for &(start, end) in &self.test.code {
                    let code = source.as_bytes().get(start..end)?;
                    bytes
                        .get_mut(start - from..end - from)?
                        .copy_from_slice(code);
                }
                let text = String::from_utf8(bytes).ok()?;
                let path = if self.rust {
                    "doctest.rs"
                } else {
                    "doctest.py"
                };
                let classifier = Classifier::plain(path, &text);
                Some((text, classifier))
            })
            .as_ref()
    }
}
