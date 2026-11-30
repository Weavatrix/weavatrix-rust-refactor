//! The plain comment above a declaration that may not be the declaration's own.
//!
//! A comment directly above a declaration usually describes it, and a deletion takes it along.
//! Two other comments sit in the same place, and nothing in the text tells them apart from that
//! one: the comment block that opens a file (a licence, a module note), and a section header —
//! `// Parsing helpers` above three functions. A plain comment that opens the file, or that the
//! next declaration answers with no comment of its own, stays where it is unless it names the
//! deleted declaration; the deletion reports it, and the reviewer removes it too if it described
//! only the deleted one. A kept section header is closed up onto the next declaration.
//! Documentation (`///`, `/** */`) and attributes always go with their declaration.

use crate::declaration::{DeclarationRange, encoding_declaration};

/// Why a comment above the declaration was left in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    /// It opens the file: it may be the file's header.
    OpensFile,
    /// The next declaration has no comment of its own: it may head that one too.
    MayHeadNext,
}

/// A plain comment above the declaration that the deletion leaves in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Kept {
    /// The first byte of its first line.
    pub(super) start: usize,
    /// The first byte of the line below it.
    pub(super) below: usize,
    pub(super) why: Why,
}

/// The plain comment lines that open the declaration's attached trivia, when they may not be
/// the declaration named `name`'s own.
pub(super) fn kept_comment(
    file: &str,
    source: &str,
    range: &DeclarationRange,
    name: &str,
) -> Option<Kept> {
    if range.leading >= range.start
        || range.end > source.len()
        || !source.is_char_boundary(range.leading)
        || !source.is_char_boundary(range.start)
        || !source.is_char_boundary(range.end)
    {
        return None;
    }
    let style = Style::of(file);
    let below = plain_block(style, source, range.leading, range.start)?;
    let start = line_start(source, range.leading);
    if names(&source[start..below], name) {
        return None;
    }
    let why = if opens_file(&source[..start]) {
        Why::OpensFile
    } else if sibling_below(style, source, range) {
        Why::MayHeadNext
    } else {
        return None;
    };
    Some(Kept { start, below, why })
}

/// Whether `comment` names the declaration `name` (leading `_`, `#` or `$` aside, in any case):
/// then it describes that declaration.
fn names(comment: &str, name: &str) -> bool {
    let name = name
        .trim_start_matches(['_', '#', '$'])
        .to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    let comment = comment.to_ascii_lowercase();
    let identifier = |character: char| character.is_alphanumeric() || character == '_';
    comment.match_indices(name.as_str()).any(|(at, _)| {
        !comment[..at].chars().next_back().is_some_and(identifier)
            && !comment[at + name.len()..]
                .chars()
                .next()
                .is_some_and(identifier)
    })
}

/// Whether `before` holds nothing but blank lines, a shebang, a Python encoding line, and Rust
/// inner attributes and docs (`#![...]`, `//!`) on lines of their own.
fn opens_file(before: &str) -> bool {
    before.lines().enumerate().all(|(index, line)| {
        let line = line.trim();
        line.is_empty()
            || line.starts_with("#!")
            || line.starts_with("//!")
            || (index < 2 && encoding_declaration(line))
    })
}

/// `end` moved past the blank lines that follow it, when it ends a line: once the deleted
/// declaration is gone, the section header it kept sits directly on the next one.
pub(super) fn close_gap(source: &str, end: usize) -> usize {
    if end > source.len() || !(end == 0 || source[..end].ends_with('\n')) {
        return end;
    }
    let mut at = end;
    while let Some(offset) = source[at..].find('\n') {
        if !source[at..at + offset].trim().is_empty() {
            break;
        }
        at += offset + 1;
    }
    at
}

/// How a language writes comments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    /// `//`, `/* */`; `///`, `//!`, `/** */` and `/*! */` are documentation.
    Rust,
    /// `#`; `#!` is a shebang.
    Hash,
    /// `//`, `/* */`; `///` (C# XML, TypeScript directives) and `/** */` are documentation.
    Slash,
}

impl Style {
    fn of(file: &str) -> Self {
        let extension = file
            .rsplit_once('.')
            .map_or("", |(_, extension)| extension)
            .to_ascii_lowercase();
        match extension.as_str() {
            "rs" => Self::Rust,
            "py" | "pyi" => Self::Hash,
            _ => Self::Slash,
        }
    }

    /// Whether the trimmed `line` opens a plain comment: not documentation, not a directive.
    fn plain(self, line: &str) -> bool {
        let block_doc = |line: &str| {
            line.starts_with("/**") && !line.starts_with("/***") && !line.starts_with("/**/")
        };
        match self {
            Self::Hash => line.starts_with('#') && !line.starts_with("#!"),
            Self::Rust => {
                (line.starts_with("//")
                    && (!line.starts_with("///") || line.starts_with("////"))
                    && !line.starts_with("//!"))
                    || (line.starts_with("/*") && !line.starts_with("/*!") && !block_doc(line))
            }
            Self::Slash => {
                (line.starts_with("//") && !line.starts_with("///"))
                    || (line.starts_with("/*") && !block_doc(line))
            }
        }
    }

    /// Whether the trimmed `line` opens any comment, documentation included.
    fn comment(self, line: &str) -> bool {
        match self {
            Self::Hash => line.starts_with('#'),
            Self::Rust | Self::Slash => line.starts_with("//") || line.starts_with("/*"),
        }
    }
}

fn line_start(source: &str, offset: usize) -> usize {
    source[..offset].rfind('\n').map_or(0, |index| index + 1)
}

fn indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|character| *character == ' ' || *character == '\t')
        .count()
}

/// The first byte of the line below the plain comment lines that open `from..start`, or `None`
/// when the trivia does not open with one that ends on a line of its own.
fn plain_block(style: Style, source: &str, from: usize, start: usize) -> Option<usize> {
    let mut at = line_start(source, from);
    let mut below = None;
    let mut in_block = false;
    while at < start {
        let line_end = source[at..]
            .find('\n')
            .map_or(source.len(), |offset| at + offset + 1);
        if line_end > start {
            break;
        }
        let line = source[at..line_end].trim();
        if in_block {
            in_block = !line.contains("*/");
        } else if style.plain(line) {
            in_block = line.starts_with("/*") && !line.contains("*/");
        } else {
            break;
        }
        at = line_end;
        below = Some(at);
    }
    below.filter(|_| !in_block)
}

/// Whether, past at least one blank line, the next line at the declaration's own indentation is
/// code that carries no comment of its own: another declaration the comment above may head.
///
/// A declaration followed directly by the next line, by a comment, by the close of its block or
/// by a dedent is taken to own the comment above it.
fn sibling_below(style: Style, source: &str, range: &DeclarationRange) -> bool {
    let own_line = line_start(source, range.start);
    if !source[own_line..range.start].trim().is_empty() {
        return false;
    }
    let own = indent_width(&source[own_line..range.start]);
    let rest = if source[..range.end].ends_with('\n') {
        range.end
    } else {
        let Some(offset) = source[range.end..].find('\n') else {
            return false;
        };
        if !source[range.end..range.end + offset].trim().is_empty() {
            return false;
        }
        range.end + offset + 1
    };
    let mut blank = false;
    for line in source[rest..].split('\n') {
        let text = line.trim();
        if text.is_empty() {
            blank = true;
            continue;
        }
        return blank
            && indent_width(line) == own
            && !style.comment(text)
            && !text.starts_with(['}', ')', ']']);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{Style, close_gap, names, opens_file, plain_block};

    #[test]
    fn a_comment_that_names_the_declaration_is_its_own() {
        assert!(names("    # comment about middle\n", "_middle"));
        assert!(names("// Builds the Parser.\n", "parser"));
        assert!(!names(
            "// V6: attributes on dead fns\n",
            "rq_must_use_dead"
        ));
        assert!(!names("// parsers\n", "parser"), "whole words only");
        assert!(!names("// x\n", "_"));
    }

    #[test]
    fn a_file_opens_after_its_shebang_encoding_and_inner_items_only() {
        assert!(opens_file(""));
        assert!(opens_file(
            "#!/usr/bin/env python3\n# -*- coding: utf-8 -*-\n"
        ));
        assert!(opens_file("#![allow(dead_code)]\r\n//! Docs.\r\n\r\n"));
        assert!(!opens_file("use std::fs;\n\n"));
        assert!(!opens_file("x = 1\n\n# coding: utf-8\n"));
    }

    #[test]
    fn documentation_is_never_a_plain_comment() {
        for (style, line) in [
            (Style::Rust, "/// Doc."),
            (Style::Rust, "//! Inner."),
            (Style::Rust, "/** Doc. */"),
            (Style::Rust, "/*! Inner. */"),
            (Style::Slash, "/** JSDoc. */"),
            (Style::Slash, "/// <reference path=\"x\" />"),
            (Style::Hash, "#!/usr/bin/env python3"),
        ] {
            assert!(!style.plain(line), "{line}");
        }
        for (style, line) in [
            (Style::Rust, "// Plain."),
            (Style::Rust, "//// Not doc."),
            (Style::Rust, "/* Plain. */"),
            (Style::Rust, "/**/"),
            (Style::Slash, "// Plain."),
            (Style::Slash, "/* Plain"),
            (Style::Hash, "# Plain."),
        ] {
            assert!(style.plain(line), "{line}");
        }
    }

    #[test]
    fn a_block_comment_is_read_to_its_close() {
        let source = "/* Section\n   two lines */\n#[inline]\nfn f() {}\n";
        let start = source.find("fn").unwrap_or_default();
        assert_eq!(
            plain_block(Style::Rust, source, 0, start),
            source.find("#[")
        );
        let open = "/* never closed\n#[inline]\nfn f() {}\n";
        let start = open.find("fn").unwrap_or_default();
        assert_eq!(plain_block(Style::Rust, open, 0, start), None);
    }

    #[test]
    fn the_gap_closes_over_blank_lines_only() {
        let source = "a\n\n  \r\n\nb\n";
        assert_eq!(close_gap(source, 2), source.find('b').unwrap_or_default());
        assert_eq!(close_gap(source, 1), 1, "not at a line start");
        assert_eq!(close_gap("a\n", 2), 2);
    }
}
