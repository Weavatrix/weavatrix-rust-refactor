//! Doc tests: code inside documentation that a test runner compiles or runs.
//!
//! A Rust doc test is a fenced code block in a `///` or `//!` comment that rustdoc compiles —
//! where those blocks are is [`super::name_net::rust_doc_tests`], the reading rename uses — and
//! `cargo test --doc` runs it. A Python doctest is an example in a string: a `>>>` line, its
//! `...` continuation lines, then the output it must print; `doctest` runs it. Either is code
//! however much it looks like a comment or a string: a rewrite that leaves it behind passes the
//! build and fails the tests.
//!
//! [`DocTest::code`] holds each line's code with its comment marker, rustdoc's hidden-line `#`
//! or doctest's prompt left out, so it can be lexed as the language it is.
//! [`DocTest::opaque`] holds what has no such reading here: a Python example's expected output,
//! which `doctest` compares with what the code prints, and a fenced block in a `/** */` or
//! `/*! */` comment, whose ` * ` decoration rustdoc strips before it compiles the block.

use super::name_net::{compiled_block, rust_doc_tests};

/// One doc test: a Rust code block, or one Python example.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DocTest {
    /// The code of each line, as byte ranges of the source.
    pub(crate) code: Vec<(usize, usize)>,
    /// Lines that belong to the test and cannot be read as plain code.
    pub(crate) opaque: Vec<(usize, usize)>,
}

impl DocTest {
    /// The bytes from the start of its first line's code to the end of its last line.
    pub(crate) fn span(&self) -> Option<(usize, usize)> {
        let all = || self.code.iter().chain(&self.opaque);
        Some((
            all().map(|range| range.0).min()?,
            all().map(|range| range.1).max()?,
        ))
    }
}

/// The doc tests of a Rust file. `comments` are its comment ranges, sorted: a `/** */` or
/// `/*! */` comment among them may hold fenced blocks too.
pub(crate) fn rust(source: &str, comments: &[(usize, usize)]) -> Vec<DocTest> {
    let mut tests = rust_doc_tests(source)
        .into_iter()
        .map(|(from, to)| DocTest {
            code: lines(source, from, to)
                .filter_map(|(start, end)| line_doc_code(source, start, end))
                .collect(),
            opaque: Vec::new(),
        })
        .filter(|test| !test.code.is_empty())
        .collect::<Vec<_>>();
    tests.extend(
        comments
            .iter()
            .filter(|&&(start, end)| is_block_doc(source.get(start..end).unwrap_or_default()))
            .flat_map(|&(start, end)| block_doc_tests(source, start, end)),
    );
    tests.extend(indented_tests(source));
    tests
}

/// One line of a `///` or `//!` doc comment, for [`indented_tests`].
struct DocLine {
    start: usize,
    end: usize,
    /// Its leading blanks after the marker (a tab counts four), `None` for a blank line.
    indent: Option<usize>,
    /// The text after those blanks.
    text: (usize, usize),
}

/// The indented code blocks of the line doc comments. Markdown makes four spaces of indent after
/// a blank line a code block, and rustdoc compiles such a block as Rust just like a fenced one:
/// `///     assert_eq!(f(1), 2);` is a doc test.
///
/// The indent is counted from the least indented line of the comment, as rustdoc strips it. A
/// block opens after a blank line, never inside a list item, and ends at the first line less
/// indented than that; a fenced block is never read as indented code.
fn indented_tests(source: &str) -> Vec<DocTest> {
    let mut tests = Vec::new();
    let mut comment: Vec<DocLine> = Vec::new();
    for (start, end) in lines(source, 0, source.len()) {
        if let Some(line) = doc_line(source, start, end) {
            comment.push(line);
        } else if !comment.is_empty() {
            indented_in(source, &comment, &mut tests);
            comment.clear();
        }
    }
    indented_in(source, &comment, &mut tests);
    tests
}

/// The marker-stripped reading of a `///` or `//!` line, `None` for any other line.
fn doc_line(source: &str, start: usize, end: usize) -> Option<DocLine> {
    let line = source.get(start..end)?;
    let at = line.len() - line.trim_start().len();
    let after = &line[at..];
    if !((after.starts_with("///") && !after.starts_with("////")) || after.starts_with("//!")) {
        return None;
    }
    let content = start + at + 3;
    let text = source.get(content..end)?;
    let mut indent = 0;
    let mut offset = 0;
    for byte in text.bytes() {
        match byte {
            b' ' => indent += 1,
            b'\t' => indent += 4,
            _ => break,
        }
        offset += 1;
    }
    let blank = offset == text.len();
    Some(DocLine {
        start,
        end,
        indent: (!blank).then_some(indent),
        text: (content + offset, end),
    })
}

/// The indented code blocks of one doc comment's lines, added to `tests`.
fn indented_in(source: &str, comment: &[DocLine], tests: &mut Vec<DocTest>) {
    let least = comment.iter().filter_map(|line| line.indent).min();
    let Some(least) = least else {
        return;
    };
    let mut current = DocTest::default();
    let mut fence: Option<&str> = None;
    let mut after_blank = true;
    let mut in_list = false;
    for line in comment {
        let Some(indent) = line.indent else {
            after_blank = true;
            continue;
        };
        let text = source.get(line.text.0..line.text.1).unwrap_or_default();
        if let Some(open) = fence {
            if text.starts_with(open) {
                fence = None;
            }
        } else if indent - least >= 4 && (after_blank || !current.code.is_empty()) {
            if !in_list && let Some(range) = line_doc_code(source, line.start, line.end) {
                current.code.push(range);
            }
        } else {
            if !current.code.is_empty() {
                tests.push(std::mem::take(&mut current));
            }
            if let Some(open) = ["```", "~~~"]
                .into_iter()
                .find(|open| text.starts_with(open))
            {
                fence = Some(open);
            } else if list_item(text) {
                in_list = true;
            } else if after_blank && indent == least {
                in_list = false;
            }
        }
        after_blank = false;
    }
    if !current.code.is_empty() {
        tests.push(current);
    }
}

/// Whether a line of Markdown opens a list item: `- `, `* `, `+ `, `1. ` or `1) `.
fn list_item(text: &str) -> bool {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &text[digits..];
    if digits > 0 {
        return rest.starts_with(". ") || rest.starts_with(") ");
    }
    ["- ", "* ", "+ "]
        .iter()
        .any(|marker| rest.starts_with(marker))
}

/// The code of one `///` or `//!` line of a doc test: after the marker, and after the `#` of a
/// line rustdoc hides (`# use ...;`) or unescapes (`##`). `None` when the line holds no code.
fn line_doc_code(source: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let line = source.get(start..end)?;
    let indent = line.len() - line.trim_start().len();
    let after = &line[indent..];
    if !(after.starts_with("///") || after.starts_with("//!")) {
        return None;
    }
    let content = start + indent + 3;
    let text = source.get(content..end)?;
    let lead = text.len() - text.trim_start().len();
    let body = &text[lead..];
    let hidden = body == "#" || body.starts_with("# ") || body.starts_with("#\t");
    let from = if hidden || body.starts_with("##") {
        content + lead + 1
    } else {
        content
    };
    (from < end).then_some((from, end))
}

/// Whether a comment is a block doc comment: `/** ... */` (not `/***`, not the empty `/**/`)
/// or `/*! ... */`.
fn is_block_doc(comment: &str) -> bool {
    (comment.starts_with("/**") && !comment.starts_with("/***") && comment != "/**/")
        || comment.starts_with("/*!")
}

/// The compiled fenced blocks of the block doc comment `start..end`, each as one opaque test.
fn block_doc_tests(source: &str, start: usize, end: usize) -> Vec<DocTest> {
    let mut tests = Vec::new();
    let mut open: Option<(usize, bool, &str)> = None;
    for (line_start, line_end, next) in lines_ending(source, start, end) {
        let line = source.get(line_start..line_end).unwrap_or_default();
        let content = line
            .trim_start()
            .trim_start_matches(['/', '*', '!'])
            .trim_start();
        match open {
            Some((from, compiled, fence)) if content.starts_with(fence) => {
                if compiled && from < line_start {
                    tests.push(DocTest {
                        code: Vec::new(),
                        opaque: vec![(from, line_start)],
                    });
                }
                open = None;
            }
            Some(_) => {}
            None => {
                if let Some(fence) = ["```", "~~~"]
                    .into_iter()
                    .find(|fence| content.starts_with(fence))
                {
                    let info = content.trim_start_matches(['`', '~']);
                    open = Some((next, compiled_block(info), fence));
                }
            }
        }
    }
    if let Some((from, true, _)) = open
        && from < end
    {
        tests.push(DocTest {
            code: Vec::new(),
            opaque: vec![(from, end)],
        });
    }
    tests
}

/// The doctest examples of a Python file. `strings` are its string literal ranges, sorted: an
/// example is read only inside one, where `doctest` finds it.
pub(crate) fn python(source: &str, strings: &[(usize, usize)]) -> Vec<DocTest> {
    let mut tests = Vec::new();
    for &(start, end) in strings {
        if source
            .get(start..end)
            .is_some_and(|literal| literal.contains(">>>"))
        {
            examples(source, start, end, &mut tests);
        }
    }
    tests
}

/// Where an example stands while its lines are read.
enum Example {
    Outside,
    /// In its source lines, indented this far.
    Source(usize),
    /// In its expected output.
    Output,
}

/// The examples in the string `start..end`.
fn examples(source: &str, start: usize, end: usize, tests: &mut Vec<DocTest>) {
    let mut state = Example::Outside;
    let mut current = DocTest::default();
    for (line_start, line_end) in lines(source, start, end) {
        let line = source.get(line_start..line_end).unwrap_or_default();
        let indent = line.len() - line.trim_start().len();
        let rest = &line[indent..];
        if let Some(code) = prompted(rest, ">>>") {
            if !current.code.is_empty() {
                tests.push(std::mem::take(&mut current));
            }
            current = DocTest::default();
            current
                .code
                .extend(code_range(line_start + indent, code, line_end));
            state = Example::Source(indent);
            continue;
        }
        let continued = prompted(rest, "...");
        match (&state, continued) {
            (Example::Outside, _) => {}
            (Example::Source(at), Some(code)) if indent == *at => {
                current
                    .code
                    .extend(code_range(line_start + indent, code, line_end));
            }
            (Example::Source(_) | Example::Output, _) if rest.trim().is_empty() => {
                tests.push(std::mem::take(&mut current));
                state = Example::Outside;
            }
            (Example::Source(_) | Example::Output, _) => {
                current.opaque.push((line_start + indent, line_end));
                state = Example::Output;
            }
        }
    }
    if !current.code.is_empty() {
        tests.push(current);
    }
}

/// The code after `prompt` at the start of `rest` — the prompt alone, or the prompt and one
/// space — as its offset in `rest`; `None` when `rest` does not open with that prompt.
fn prompted(rest: &str, prompt: &str) -> Option<usize> {
    let after = rest.strip_prefix(prompt)?;
    if after.is_empty() {
        return Some(prompt.len());
    }
    after.starts_with([' ', '\t']).then_some(prompt.len() + 1)
}

/// The non-empty range of a line's code that starts `offset` bytes after `from`.
fn code_range(from: usize, offset: usize, end: usize) -> Option<(usize, usize)> {
    let start = from + offset;
    (start < end).then_some((start, end))
}

/// The lines of `start..end`, each without its line feed or carriage return.
fn lines(source: &str, start: usize, end: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    lines_ending(source, start, end).map(|(from, to, _)| (from, to))
}

/// [`lines`], each with the offset where the line after it starts.
fn lines_ending(
    source: &str,
    start: usize,
    end: usize,
) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    let text = source.get(start..end).unwrap_or_default();
    let mut offset = start;
    text.split_inclusive('\n').map(move |line| {
        let from = offset;
        offset += line.len();
        let visible = line.strip_suffix('\n').unwrap_or(line);
        let visible = visible.strip_suffix('\r').unwrap_or(visible);
        (from, from + visible.len(), offset)
    })
}

#[cfg(test)]
mod tests {
    use super::{DocTest, python, rust};

    fn texts<'a>(source: &'a str, ranges: &[(usize, usize)]) -> Vec<&'a str> {
        ranges.iter().map(|&(from, to)| &source[from..to]).collect()
    }

    #[test]
    fn rust_blocks_are_read_without_their_markers_and_hidden_line_hashes() {
        let source = "/// Adds one.\r\n///\r\n/// ```\r\n/// # use krate::dwidget;\r\n/// assert_eq!(dwidget(1), 2);\r\n/// ##[derive(Debug)] struct S;\r\n/// ```\r\n///\r\n/// ```text\r\n/// dwidget\r\n/// ```\r\npub fn dwidget() {}\r\n";
        let tests = rust(source, &[]);
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!(
            texts(source, &tests[0].code),
            [
                " use krate::dwidget;",
                " assert_eq!(dwidget(1), 2);",
                "#[derive(Debug)] struct S;"
            ]
        );
    }

    #[test]
    fn an_indented_block_is_a_doc_test_unless_a_paragraph_a_list_or_a_fence_holds_it() {
        let source = "/// Adds one.\r\n///\r\n///     dwidget(1);\r\n///     # use dwidget;\r\n///\r\n///     dwidget(2);\r\n/// text\r\n///     dwidget(3) goes on with the paragraph\r\n///\r\n/// - item\r\n///\r\n///     dwidget(4) is in the item\r\n///\r\n/// ```text\r\n///\r\n///     dwidget(5)\r\n/// ```\r\n//! \tdwidget(6) is not after a blank line\r\npub fn dwidget() {}\r\n///\r\n///     dwidget(7); // the least indent is this block's own\r\nfn other() {}\r\n";
        let tests = rust(source, &[]);
        // (the last comment's only line sets its own least indent: a paragraph, no code)
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!(
            texts(source, &tests[0].code),
            ["     dwidget(1);", " use dwidget;", "     dwidget(2);"]
        );
    }

    #[test]
    fn a_fenced_block_in_a_block_doc_comment_is_opaque() {
        let source = "/**\n * Adds one.\n *\n * ```\n * assert_eq!(dwidget(1), 2);\n * ```\n */\npub fn dwidget() {}\n/* ```\n dwidget\n``` */\n";
        let comment = (0, source.find("*/").map_or(0, |at| at + 2));
        let plain = source
            .rfind("/*")
            .map_or((0, 0), |at| (at, source.len() - 1));
        let tests = rust(source, &[comment, plain]);
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!(
            texts(source, &tests[0].opaque),
            [" * assert_eq!(dwidget(1), 2);\n"]
        );
    }

    #[test]
    fn python_examples_have_code_and_expected_output() {
        let source = "def dwidget(n):\n    \"\"\"Add one.\n\n    >>> dwidget(1)\n    2\n    >>> for i in [1]:\n    ...     print(dwidget(i))\n    2\n\n    dwidget prose\n    \"\"\"\n    return n + 1\n";
        let open = source.find("\"\"\"").unwrap_or_default();
        let close = source.rfind("\"\"\"").unwrap_or_default() + 3;
        let tests = python(source, &[(open, close)]);
        assert_eq!(tests.len(), 2, "{tests:?}");
        assert_eq!(texts(source, &tests[0].code), ["dwidget(1)"]);
        assert_eq!(texts(source, &tests[0].opaque), ["2"]);
        assert_eq!(
            texts(source, &tests[1].code),
            ["for i in [1]:", "    print(dwidget(i))"]
        );
        assert_eq!(texts(source, &tests[1].opaque), ["2"]);
        assert_eq!(
            tests[0].span().map(|(from, _)| from),
            source.find("dwidget(1)")
        );
        assert_eq!(DocTest::default().span(), None);
    }

    #[test]
    fn a_prompt_needs_a_space_and_a_comment_is_no_example() {
        let source = "x = \"\"\"\n>>>no\n# >>> no\n>>>\n\"\"\"\n";
        let tests = python(source, &[(4, source.len() - 1)]);
        assert!(tests.iter().all(|test| test.code.is_empty()), "{tests:?}");
    }
}
