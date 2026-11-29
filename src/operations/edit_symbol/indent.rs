//! Content lines placed at the indentation of the declaration they replace or sit next to.
//!
//! Content comes in one of two shapes. Copied from a plan's own `before` text, its first line has
//! no indentation (the edit starts after the indentation already in the file) and every later
//! line sits at its column in the file. Written fresh, it is one block indented relative to its
//! own first code line, usually column zero. Both are placed at the declaration's indentation:
//! the first shape by indenting only its head (comments, attributes and the declaration's own
//! line, written at column zero), the second by moving every line by the same amount, comments
//! included. A line that begins inside a multi-line string literal never moves, because its text
//! is part of the literal's value.
//!
//! The two shapes can look alike: `def f():` at column zero over `    return 1` reads as the
//! first shape with an empty body, and as the second with the body one level in. Python's block
//! structure follows indentation, so [`readings`] returns every reading the shape admits, the
//! literal one first, and the caller keeps the first the syntax gate and the declaration's owner
//! accept. A Python statement indented less than the content's first code line, or with tabs
//! where that line has spaces, fits no reading: it is refused with the line it is on, since any
//! placement would move it, or the declaration, into another block. In a braced language the
//! same line is only cosmetic and goes to the declaration's indentation.
//!
//! A shell or Terraform heredoc is a string literal the tokenizer reads as code: its body and its
//! terminator keep their columns too ([`super::heredoc`]).

use super::{heredoc, trivia};
use weavatrix_parse::{Language, TokenKind, tokenize};

/// Where the content's first line lands in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FirstLine {
    /// After the indentation of the declaration's line: a replacement that starts at the
    /// declaration or its first attribute, and a `{ ... }` body that continues its signature.
    AfterIndent,
    /// At column zero of a line of its own: an insertion at a line start.
    LineStart,
    /// In a line the content does not start: an insertion after a declaration's end. The first
    /// line is written as it is and takes no part in the placement.
    Continues,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Blank,
    /// Begins inside a multi-line string literal, template or unterminated token, or is a
    /// heredoc's body or terminator.
    Literal,
    /// Begins inside a block comment.
    InComment,
    /// Its first token is a comment.
    Comment,
    /// Continues a Python bracket or backslash line, so its indentation is not structure.
    Continuation,
    Code,
}

struct Line<'a> {
    text: &'a str,
    row: Row,
    /// The spaces and tabs it begins with.
    indent: &'a str,
}

impl Line<'_> {
    fn is_code(&self) -> bool {
        matches!(self.row, Row::Code | Row::Continuation)
    }

    fn unindented(&self) -> &str {
        self.text.get(self.indent.len()..).unwrap_or_default()
    }
}

/// The ways `content` reads when placed at `indent`, the literal one first and none twice, or
/// why one of its lines fits none.
pub(super) fn readings(
    content: &str,
    indent: &str,
    first: FirstLine,
    language: Option<Language>,
) -> Result<Vec<String>, String> {
    let lines = lines_of(content, language);
    let Some(anchor) = anchor_line(&lines, first) else {
        return Ok(vec![content.to_owned()]);
    };
    let significant = language.is_some_and(|language| language.syntax().significant_indentation);
    let mut found = Vec::new();
    if let Some(head_end) = head_at_column_zero(content, &lines, anchor, indent, first, language) {
        found.push(head_placed(&lines, anchor, head_end, indent, first));
    }
    match as_block(&lines, anchor, indent, first, significant) {
        Ok(block) => {
            if !found.contains(&block) {
                found.push(block);
            }
        }
        Err(reason) if found.is_empty() => return Err(reason),
        Err(_) => {}
    }
    Ok(found)
}

/// `content` without a last line of only spaces and tabs, which at a line start would only
/// indent whatever the file has after the insertion.
pub(super) fn without_trailing_indentation(content: &str) -> &str {
    match content.rfind('\n') {
        Some(index)
            if index + 1 < content.len()
                && content
                    .get(index + 1..)
                    .is_some_and(|tail| tail.trim_matches([' ', '\t']).is_empty()) =>
        {
            content.get(..=index).unwrap_or(content)
        }
        _ => content,
    }
}

fn considered(first: FirstLine, index: usize) -> bool {
    first != FirstLine::Continues || index > 0
}

/// The first code line, or without one the first comment line: what the block is measured
/// from.
fn anchor_line(lines: &[Line], first: FirstLine) -> Option<usize> {
    let position = |comment: bool| {
        lines.iter().enumerate().position(|(index, line)| {
            considered(first, index)
                && if comment {
                    line.row == Row::Comment
                } else {
                    line.is_code()
                }
        })
    };
    position(false).or_else(|| position(true))
}

/// The first reading: when the content's head (up to its declaration's own line) is written at
/// column zero and every later code line already starts with `indent`, the line after which the
/// content is at its columns in the file.
fn head_at_column_zero(
    content: &str,
    lines: &[Line],
    anchor: usize,
    indent: &str,
    first: FirstLine,
    language: Option<Language>,
) -> Option<usize> {
    if indent.is_empty() || !lines.get(anchor)?.indent.is_empty() {
        return None;
    }
    let declaration_line = language.map_or(anchor, |language| {
        let (_, rest) = trivia::leading_items(content, language);
        line_of(content, rest)
    });
    let code = lines
        .iter()
        .enumerate()
        .filter(|(index, line)| considered(first, *index) && line.is_code())
        .collect::<Vec<_>>();
    let at_zero = code
        .iter()
        .take_while(|(_, line)| line.indent.is_empty())
        .count();
    let (head, tail) = code.split_at(at_zero);
    let (head_end, _) = *head.last()?;
    (head_end <= declaration_line
        && !tail.is_empty()
        && tail.iter().all(|(_, line)| line.indent.starts_with(indent)))
    .then_some(head_end)
}

fn line_of(content: &str, offset: usize) -> usize {
    content
        .get(..offset)
        .map_or(0, |before| before.matches('\n').count())
}

/// The first reading written out: the head moved to `indent`, the rest as written.
fn head_placed(
    lines: &[Line],
    anchor: usize,
    head_end: usize,
    indent: &str,
    first: FirstLine,
) -> String {
    let placed = lines.iter().enumerate().map(|(index, line)| {
        let lead = lead(index, indent, first);
        match line.row {
            _ if !considered(first, index) => line.text.to_owned(),
            Row::Blank | Row::Literal => line.text.to_owned(),
            Row::Comment if index < anchor => format!("{lead}{}", line.unindented()),
            _ if index <= head_end => format!("{lead}{}", line.text),
            _ => line.text.to_owned(),
        }
    });
    placed.collect::<Vec<_>>().join("\n")
}

/// The second reading: every line moved by the same amount, so the first code line lands at
/// `indent`. A comment above the first code line goes to `indent` itself.
fn as_block(
    lines: &[Line],
    anchor: usize,
    indent: &str,
    first: FirstLine,
    significant: bool,
) -> Result<String, String> {
    let base = lines.get(anchor).map_or("", |line| line.indent);
    let mut placed = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let deeper = line.indent.strip_prefix(base);
        let rest = match line.row {
            _ if !considered(first, index) => None,
            Row::Blank | Row::Literal => None,
            Row::InComment => deeper,
            Row::Comment if index < anchor => Some(""),
            Row::Comment | Row::Continuation => Some(deeper.unwrap_or_default()),
            Row::Code => match deeper {
                Some(deeper) => Some(deeper),
                None if !significant => Some(""),
                None => return Err(unplaced(index, anchor, line.indent, base)),
            },
        };
        placed.push(match rest {
            Some(rest) => format!("{}{rest}{}", lead(index, indent, first), line.unindented()),
            None => line.text.to_owned(),
        });
    }
    Ok(placed.join("\n"))
}

/// The indentation the file does not already give line `index`.
fn lead(index: usize, indent: &str, first: FirstLine) -> &str {
    if index == 0 && first == FirstLine::AfterIndent {
        ""
    } else {
        indent
    }
}

fn unplaced(index: usize, anchor: usize, indent: &str, base: &str) -> String {
    let problem = if base.starts_with(indent) {
        "is indented less than"
    } else {
        "mixes tabs and spaces differently from"
    };
    format!(
        "line {} of the content {problem} its first code line (line {}), so it belongs to no \
         block of the declaration: placed anywhere, it or the declaration would move into \
         another block. Write the content as one block whose lines are all at least as deep as \
         its first code line, or, with that line at column zero, every later line at its column \
         in the file",
        index + 1,
        anchor + 1
    )
}

/// The lines of `content`, each with what its first byte is part of.
fn lines_of(content: &str, language: Option<Language>) -> Vec<Line<'_>> {
    let tokens = language.map_or_else(Vec::new, |language| tokenize(content, language));
    let significant = language.is_some_and(|language| language.syntax().significant_indentation);
    let in_heredoc = heredoc::lines(content, &tokens, language);
    let mut lines = Vec::new();
    let mut offset = 0_usize;
    // Tokens before `cursor` end at or before the current line's first byte.
    let mut cursor = 0_usize;
    let mut depth = 0_u32;
    let mut backslash = false;
    for (index, text) in content.split('\n').enumerate() {
        while let Some(token) = tokens.get(cursor).filter(|token| token.end <= offset) {
            match token.kind {
                TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::Indent
                | TokenKind::LineComment
                | TokenKind::BlockComment => {}
                TokenKind::Punctuation => {
                    let word = token.text(content);
                    match word {
                        "(" | "[" | "{" => depth += 1,
                        ")" | "]" | "}" => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    backslash = word == "\\";
                }
                _ => backslash = false,
            }
            cursor += 1;
        }
        let width = text.len() - text.trim_start_matches([' ', '\t']).len();
        let line_end = offset + text.len();
        let layout = |kind: TokenKind| {
            matches!(
                kind,
                TokenKind::Whitespace | TokenKind::Indent | TokenKind::Newline
            )
        };
        // A token that began on an earlier line and is still open: a literal or a comment.
        let spanning = tokens
            .get(cursor)
            .filter(|token| token.start < offset && !layout(token.kind))
            .map(|token| token.kind);
        let first_token = tokens
            .iter()
            .skip(cursor)
            .take_while(|token| token.start < line_end)
            .find(|token| token.start >= offset && !layout(token.kind))
            .map(|token| token.kind);
        let row = if text.trim().is_empty() {
            Row::Blank
        } else if in_heredoc.contains(&index) {
            Row::Literal
        } else {
            match spanning {
                Some(TokenKind::BlockComment) => Row::InComment,
                Some(_) => Row::Literal,
                None if matches!(
                    first_token,
                    Some(TokenKind::LineComment | TokenKind::BlockComment)
                ) =>
                {
                    Row::Comment
                }
                None if significant && (depth > 0 || backslash) => Row::Continuation,
                None => Row::Code,
            }
        };
        lines.push(Line {
            text,
            row,
            indent: text.get(..width).unwrap_or_default(),
        });
        offset = line_end + 1;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{FirstLine, readings, without_trailing_indentation};
    use weavatrix_parse::Language;

    fn read(content: &str, indent: &str, first: FirstLine, language: Language) -> Vec<String> {
        readings(content, indent, first, Some(language)).expect("placed")
    }

    #[test]
    fn content_at_column_zero_takes_the_declaration_indentation() {
        let rust = Language::Rust;
        assert_eq!(
            read(
                "#[test]\nfn t() {\n    1;\n}\n\n",
                "    ",
                FirstLine::LineStart,
                rust
            ),
            ["    #[test]\n    fn t() {\n        1;\n    }\n\n"]
        );
        assert_eq!(
            read("\n\nfn t() {}", "    ", FirstLine::Continues, rust),
            ["\n\n    fn t() {}"]
        );
        assert_eq!(
            read("    fn t() {}\n", "    ", FirstLine::LineStart, rust),
            ["    fn t() {}\n"],
            "content already at the declaration's indentation stays there"
        );
        assert_eq!(
            read("        fn t() {}\n", "    ", FirstLine::LineStart, rust),
            ["    fn t() {}\n"],
            "a block indented deeper moves to the declaration's indentation"
        );
        assert_eq!(
            read("fn t() {}\n", "", FirstLine::LineStart, rust),
            ["fn t() {}\n"]
        );
    }

    #[test]
    fn a_line_inside_a_string_literal_keeps_its_column() {
        assert_eq!(
            read(
                "fn t() {\n    let s = \"a\nb\";\n    let r = r#\"c\nd\"#;\n}\n",
                "    ",
                FirstLine::LineStart,
                Language::Rust
            ),
            ["    fn t() {\n        let s = \"a\nb\";\n        let r = r#\"c\nd\"#;\n    }\n"]
        );
        assert_eq!(
            read(
                "def f():\n    \"\"\"Doc.\nMore.\n\"\"\"\n",
                "    ",
                FirstLine::LineStart,
                Language::Python
            ),
            [
                "    def f():\n    \"\"\"Doc.\nMore.\n\"\"\"\n",
                "    def f():\n        \"\"\"Doc.\nMore.\n\"\"\"\n"
            ],
            "the body may be at its column in the file, or one level into the block"
        );
    }

    #[test]
    fn a_head_at_column_zero_over_lines_at_their_file_columns_moves_alone() {
        let content = "# Build.\ndef build(\n        cls,\n    ) -> int:\n        return 1\n";
        assert_eq!(
            read(content, "    ", FirstLine::AfterIndent, Language::Python),
            [
                "# Build.\n    def build(\n        cls,\n    ) -> int:\n        return 1\n",
                "# Build.\n    def build(\n            cls,\n        ) -> int:\n            return 1\n",
            ]
        );
        let content = "/// Doc.\nfn f() {\n        1\n    }";
        assert_eq!(
            read(content, "    ", FirstLine::AfterIndent, Language::Rust),
            [
                "/// Doc.\n    fn f() {\n        1\n    }",
                "/// Doc.\n    fn f() {\n            1\n        }",
            ]
        );
    }

    #[test]
    fn comments_move_with_the_block() {
        let content = "    # Build.\n    def build(cls):\n        # inside\n        return 1\n";
        assert_eq!(
            read(content, "\t", FirstLine::LineStart, Language::Python),
            ["\t# Build.\n\tdef build(cls):\n\t    # inside\n\t    return 1\n"]
        );
    }

    #[test]
    fn a_python_statement_left_of_the_block_is_refused_with_its_line() {
        let reason = readings(
            "    def f(self):\n        return 1\nx = 1\n",
            "    ",
            FirstLine::AfterIndent,
            Some(Language::Python),
        )
        .expect_err("refused");
        assert!(
            reason.contains("line 3 of the content is indented less than its first code line"),
            "{reason}"
        );
        let reason = readings(
            "    def f(self):\n\treturn 1\n",
            "    ",
            FirstLine::AfterIndent,
            Some(Language::Python),
        )
        .expect_err("refused");
        assert!(reason.contains("mixes tabs and spaces"), "{reason}");
        assert_eq!(
            read(
                "    fn f() {\n        1\n}",
                "    ",
                FirstLine::AfterIndent,
                Language::Rust
            ),
            ["fn f() {\n        1\n    }"],
            "a braced language only loses a cosmetic column"
        );
        assert_eq!(
            read(
                "    x = f(\n1)\n",
                "",
                FirstLine::LineStart,
                Language::Python
            ),
            ["x = f(\n1)\n"],
            "a bracket continuation has no structure to keep"
        );
    }

    #[test]
    fn a_trailing_indentation_only_line_is_dropped() {
        assert_eq!(without_trailing_indentation("a\n\n    "), "a\n\n");
        assert_eq!(without_trailing_indentation("a\r\n\t"), "a\r\n");
        assert_eq!(without_trailing_indentation("a\n"), "a\n");
        assert_eq!(without_trailing_indentation("a\n  b"), "a\n  b");
        assert_eq!(without_trailing_indentation("    "), "    ");
    }
}
