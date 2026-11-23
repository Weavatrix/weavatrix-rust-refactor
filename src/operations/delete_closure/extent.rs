//! Where each deleted thing begins and ends, in bytes.
//!
//! A graph span is not a deletion range. A Rust function's span starts at its identifier, so
//! deleting it leaves `pub fn`, every `#[attribute]` and every `///` doc behind; a Python
//! function's span is the four bytes `def `, so deleting it leaves the body; a JavaScript span
//! stops short of the `/** ... */` comment above it. A declaration is removed over its proven extent instead
//! ([`crate::declaration::locate`] and [`crate::declaration::removal_span`]): the attached
//! attributes, decorators and docs through the closing brace or the end of the indented block,
//! as whole lines, with a trailing comment on the closing line. A declaration whose end is not
//! proven is never removed: the caller keeps it, or refuses.
//!
//! A route registration is removed as its whole statement — the line the endpoint names and the
//! lines its open parenthesis continues onto — so `app.get("/x",\n  handler);` does not leave
//! `  handler);` behind.

use super::{nth_line, paren_debt};
use crate::coordinates::{slice_between, utf16_offset};
use crate::declaration::{DeclarationRange, locate, removal_span};
use std::collections::BTreeMap;
use std::path::Path;
use weavatrix_graph::{SourcePosition, SourceSpan};
use weavatrix_parse::{Language, TokenKind, tokenize};

/// How many lines one route statement may span before only its first line is cut, which the
/// syntax gate then judges.
const MAX_STATEMENT_LINES: u32 = 400;

/// A byte range of one file the plan removes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Cut {
    pub(super) file: String,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Cut {
    pub(super) fn covers(&self, file: &str, offset: usize) -> bool {
        self.file == file && self.start <= offset && offset < self.end
    }

    pub(super) fn overlaps(&self, file: &str, start: usize, end: usize) -> bool {
        self.file == file && self.start < end.max(start + 1) && start < self.end
    }
}

/// A declaration's removal range and the trivia attached above it.
pub(super) struct Declared {
    pub(super) cut: Cut,
    /// `source[leading..start]`: the attributes, decorators and docs that bind the declaration.
    pub(super) leading: String,
}

/// The files a plan reads, each read once.
#[derive(Default)]
pub(super) struct Sources {
    texts: BTreeMap<String, Option<String>>,
}

impl Sources {
    /// Reads `file` unless it was read already, and says whether it is readable.
    pub(super) fn load(&mut self, root: &Path, file: &str) -> bool {
        self.texts
            .entry(file.to_owned())
            .or_insert_with(|| crate::evidence::read_source(root, file))
            .is_some()
    }

    pub(super) fn text(&self, file: &str) -> Option<&str> {
        self.texts.get(file).and_then(Option::as_deref)
    }
}

/// The proven removal range of the declaration `name` the graph places at `span`.
///
/// # Errors
///
/// The reason, when the parser does not report the declaration there, when its end is not
/// proven, or when the declaration found does not cover the graph's own position.
pub(super) fn declaration(
    source: &str,
    file: &str,
    name: &str,
    span: &SourceSpan,
) -> Result<Declared, String> {
    let line = span.start.line;
    let Some(range) = locate(source, file, name, line) else {
        return Err(format!(
            "no declaration of `{name}` was found at {file}:{line}, so its extent is not proven"
        ));
    };
    if !range.end_proven {
        return Err(format!(
            "the end of `{name}` at {file}:{line} is not proven; deleting it could leave its body \
             behind or remove the code after it"
        ));
    }
    let anchor = byte_at(source, span.start);
    if !anchor.is_some_and(|anchor| anchor >= range.leading && anchor < range.end) {
        return Err(format!(
            "the declaration found for `{name}` does not cover its graph position {file}:{line}"
        ));
    }
    let widened = DeclarationRange {
        end: trailing_end(source, file, range.end),
        ..range
    };
    let Some((start, end)) = removal_span(source, &widened) else {
        return Err(format!(
            "the removal range of `{name}` at {file}:{line} could not be proven"
        ));
    };
    Ok(Declared {
        cut: Cut {
            file: file.to_owned(),
            start,
            end,
        },
        leading: source
            .get(range.leading..range.start)
            .unwrap_or_default()
            .to_owned(),
    })
}

/// The end of a declaration widened over what still belongs to it on its closing line: a `;`
/// right after the brace (`};`) outside Python, and a trailing comment (`} // end`).
fn trailing_end(source: &str, file: &str, end: usize) -> usize {
    let Some(rest) = source.get(end..) else {
        return end;
    };
    if source
        .get(..end)
        .is_some_and(|before| before.ends_with('\n'))
    {
        return end;
    }
    let line = rest.split('\n').next().unwrap_or_default();
    let line = line.strip_suffix('\r').unwrap_or(line);
    let Some(language) = language_of(file) else {
        return end;
    };
    let semicolon = usize::from(language != Language::Python && line.starts_with(';'));
    let tail = &line[semicolon..];
    let tokens = tokenize(tail, language);
    let only_trivia = tokens.iter().all(|token| {
        matches!(
            token.kind,
            TokenKind::Whitespace
                | TokenKind::Indent
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment
        )
    });
    if !only_trivia {
        return end;
    }
    end + semicolon + tail.trim_end().len()
}

/// The whole route statement the endpoint at `span` registers, as a cut over whole lines.
///
/// `None` when the named line is blank or missing: the graph no longer describes the file.
pub(super) fn statement(text: &str, span: &SourceSpan) -> Option<Cut> {
    let first = span.start.line;
    if nth_line(text, first)?.trim().is_empty() {
        return None;
    }
    let mut debt = 0_i32;
    let mut last = first;
    for line_no in first..first.saturating_add(MAX_STATEMENT_LINES) {
        let Some(line) = nth_line(text, line_no) else {
            break;
        };
        debt += paren_debt(line);
        last = line_no;
        if debt <= 0 {
            break;
        }
    }
    if debt > 0 {
        last = first;
    }
    let start = line_start(text, first)?;
    let end = line_start(text, last.saturating_add(1)).unwrap_or(text.len());
    Some(Cut {
        file: span.file.clone(),
        start,
        end,
    })
}

/// A graph span as a cut. A point span is the whole line the extractor marked.
pub(super) fn site(text: &str, span: &SourceSpan) -> Option<Cut> {
    if span.start == span.end {
        if nth_line(text, span.start.line)?.trim().is_empty() {
            return None;
        }
        let start = line_start(text, span.start.line)?;
        let end = line_start(text, span.start.line.saturating_add(1)).unwrap_or(text.len());
        return Some(Cut {
            file: span.file.clone(),
            start,
            end,
        });
    }
    let widened = cover_closers(span, text);
    let start = byte_at(text, widened.start)?;
    let end = byte_at(text, widened.end)?;
    (start < end).then(|| Cut {
        file: span.file.clone(),
        start,
        end,
    })
}

/// Cuts sorted by file and offset, with overlapping and touching cuts joined into one.
pub(super) fn merged(mut cuts: Vec<Cut>) -> Vec<Cut> {
    cuts.sort();
    let mut joined: Vec<Cut> = Vec::with_capacity(cuts.len());
    for cut in cuts {
        if let Some(last) = joined.last_mut()
            && last.file == cut.file
            && cut.start <= last.end
        {
            last.end = last.end.max(cut.end);
            continue;
        }
        joined.push(cut);
    }
    joined
}

/// `text` without the cuts that belong to `file`. The cuts must be merged.
pub(super) fn without(text: &str, file: &str, cuts: &[Cut]) -> Option<String> {
    let mut kept = String::with_capacity(text.len());
    let mut from = 0_usize;
    for cut in cuts.iter().filter(|cut| cut.file == file) {
        kept.push_str(text.get(from..cut.start)?);
        from = cut.end;
    }
    kept.push_str(text.get(from..)?);
    Some(kept)
}

/// The edit-plan coordinates of a cut: 1-based lines, 0-based UTF-16 characters, and the text.
pub(super) fn edit_of(text: &str, cut: &Cut) -> Option<(u32, u32, u32, u32, String)> {
    let before = text.get(cut.start..cut.end)?;
    if before.is_empty() {
        return None;
    }
    let (start_line, start_column) = position(text, cut.start)?;
    let (end_line, end_column) = position(text, cut.end)?;
    let start_char = utf16_offset(text, start_line, start_column).ok()?;
    let end_char = utf16_offset(text, end_line, end_column).ok()?;
    Some((
        start_line,
        start_char,
        end_line,
        end_char,
        before.to_owned(),
    ))
}

/// A cut as the graph positions [`super::super::delete_imports`] compares against.
pub(super) fn span_of(text: &str, cut: &Cut) -> Option<SourceSpan> {
    let (start_line, start_column) = position(text, cut.start)?;
    let (end_line, end_column) = position(text, cut.end)?;
    Some(SourceSpan::new(
        cut.file.clone(),
        SourcePosition::new(start_line, start_column),
        SourcePosition::new(end_line, end_column),
    ))
}

/// A graph span as a cut, exactly as recorded.
pub(super) fn cut_of(text: &str, span: &SourceSpan) -> Option<Cut> {
    let start = byte_at(text, span.start)?;
    let end = byte_at(text, span.end)?;
    (start < end).then(|| Cut {
        file: span.file.clone(),
        start,
        end,
    })
}

/// The byte offset of a 1-based line and 1-based byte column.
pub(super) fn byte_at(text: &str, position: SourcePosition) -> Option<usize> {
    let start = line_start(text, position.line)?;
    let row = text[start..].split('\n').next().unwrap_or_default();
    let row = row.strip_suffix('\r').unwrap_or(row);
    let offset = usize::try_from(position.column.saturating_sub(1)).ok()?;
    (offset <= row.len() && row.is_char_boundary(offset)).then_some(start + offset)
}

fn line_start(text: &str, line: u32) -> Option<usize> {
    let wanted = usize::try_from(line.checked_sub(1)?).ok()?;
    if wanted == 0 {
        return Some(0);
    }
    text.match_indices('\n')
        .nth(wanted - 1)
        .map(|(index, _)| index + 1)
}

fn position(text: &str, offset: usize) -> Option<(u32, u32)> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return None;
    }
    let before = text.get(..offset)?;
    let line = u32::try_from(before.matches('\n').count() + 1).ok()?;
    let line_begin = before.rfind('\n').map_or(0, |index| index + 1);
    let column = u32::try_from(offset - line_begin + 1).ok()?;
    Some((line, column))
}

fn language_of(path: &str) -> Option<Language> {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(Language::from_extension)
}

/// A span that ends on the line of its closing brace without including it is extended across
/// the brace-only lines, so the cut does not leave a stray `}`.
fn cover_closers(span: &SourceSpan, text: &str) -> SourceSpan {
    let Some(before) = slice_between(
        text,
        (span.start.line, span.start.column),
        (span.end.line, span.end.column),
    ) else {
        return span.clone();
    };
    let mut debt = brace_debt(&before);
    if debt <= 0 {
        return span.clone();
    }
    let mut line_no = span.end.line;
    let mut column = span.end.column;
    let mut advanced = false;
    while debt > 0 {
        let Some(line) = nth_line(text, line_no) else {
            break;
        };
        let Some(rest) = byte_tail(line, column) else {
            break;
        };
        let Some(closers) = closer_count(rest) else {
            break;
        };
        debt -= closers;
        advanced = true;
        if nth_line(text, line_no.saturating_add(1)).is_some() {
            line_no = line_no.saturating_add(1);
            column = 1;
        } else {
            column = u32::try_from(line.len())
                .unwrap_or(u32::MAX)
                .saturating_add(1);
            break;
        }
    }
    if !advanced {
        return span.clone();
    }
    SourceSpan::new(
        span.file.clone(),
        span.start,
        SourcePosition::new(line_no, column),
    )
}

fn brace_debt(text: &str) -> i32 {
    let mut debt = 0_i32;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '{' => debt += 1,
            '}' => debt -= 1,
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                while chars.peek().is_some_and(|next| *next != '\n') {
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                while let Some(current) = chars.next() {
                    if current == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        break;
                    }
                }
            }
            '"' | '\'' | '`' => super::skip_quoted(&mut chars, character),
            _ => {}
        }
    }
    debt
}

/// A closer line may carry a trailing `//` or `/* */` comment. `#` stays, so a Rust attribute
/// is not treated as a comment.
fn closer_body(rest: &str) -> String {
    let mut body = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '/' && chars.peek() == Some(&'/') {
            break;
        }
        if character == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(current) = chars.next() {
                if current == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
            continue;
        }
        body.push(character);
    }
    body
}

fn byte_tail(line: &str, column: u32) -> Option<&str> {
    let offset = usize::try_from(column.saturating_sub(1)).ok()?;
    if offset > line.len() || !line.is_char_boundary(offset) {
        return None;
    }
    Some(&line[offset..])
}

fn closer_count(rest: &str) -> Option<i32> {
    let body = closer_body(rest);
    let trimmed = body.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|character| character == '}' || character == ';')
    {
        return None;
    }
    let count = trimmed
        .chars()
        .filter(|character| *character == '}')
        .count();
    i32::try_from(count).ok().filter(|count| *count > 0)
}

#[cfg(test)]
mod tests {
    use super::{Cut, merged, statement, trailing_end, without};
    use weavatrix_graph::{SourcePosition, SourceSpan};

    fn cut(start: usize, end: usize) -> Cut {
        Cut {
            file: "a.js".to_owned(),
            start,
            end,
        }
    }

    #[test]
    fn a_semicolon_and_a_trailing_comment_belong_to_the_closing_line() {
        let source = "const f = () => {\n  return 1\n}; // done\nf()\n";
        let end = source.find('}').expect("brace") + 1;
        assert_eq!(
            &source[..trailing_end(source, "a.js", end)],
            "const f = () => {\n  return 1\n}; // done"
        );
        let code = "fn a() {} fn b() {}\n";
        assert_eq!(
            trailing_end(code, "a.rs", 9),
            9,
            "code after the brace stays"
        );
        let python = "def f():\n    return 1\n";
        assert_eq!(trailing_end(python, "a.py", python.len()), python.len());
    }

    #[test]
    fn a_route_statement_runs_to_its_closing_parenthesis() {
        let source = "app.get('/a',\n  handler);\nnext();\n";
        let span = SourceSpan::new(
            "a.js".to_owned(),
            SourcePosition::new(1, 5),
            SourcePosition::new(1, 5),
        );
        let found = statement(source, &span).expect("statement");
        assert_eq!(
            &source[found.start..found.end],
            "app.get('/a',\n  handler);\n"
        );
    }

    #[test]
    fn touching_and_overlapping_cuts_join_and_are_removed_once() {
        let joined = merged(vec![cut(4, 6), cut(0, 2), cut(2, 4), cut(8, 9)]);
        assert_eq!(joined, vec![cut(0, 6), cut(8, 9)]);
        assert_eq!(
            without("abcdefghij", "a.js", &joined).as_deref(),
            Some("ghj")
        );
    }
}
