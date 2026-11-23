//! Text a move writes: per-file byte edits, line endings, and what precedes an occurrence.
//!
//! Every edit is planned in bytes of the file as it was read. Edits that touch (an insertion at
//! the offset where a removal starts) are merged into one, and edits that overlap refuse the
//! plan: two edits over the same bytes would each claim a `before` the other already changed.
//! Inserted lines take the file's own line ending, so a CRLF file never gains bare LF lines.

use super::super::edits::{ByteEdit, push_edits};
use crate::plan::PlanBuilder;
use blazingly_json::Value;
use std::collections::BTreeMap;

/// The line ending a file is written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Eol {
    Lf,
    Crlf,
}

impl Eol {
    pub(super) fn of(text: &str) -> Self {
        if text.contains("\r\n") {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    /// `text`, whatever endings it was written with, in this one.
    pub(super) fn apply(self, text: &str) -> String {
        let plain = text.replace("\r\n", "\n");
        match self {
            Self::Lf => plain,
            Self::Crlf => plain.replace('\n', "\r\n"),
        }
    }
}

/// `text` with CRLF line endings turned into LF.
pub(super) fn lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// One file's path, its text as read, and its edits sorted and merged.
type Merged<'a> = (&'a str, &'a str, Vec<ByteEdit>);

/// Lines, each with its newline.
pub(super) fn block(lines: &[String]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The edits of every existing file a move touches.
#[derive(Default)]
pub(super) struct Edits {
    files: BTreeMap<String, (String, Vec<ByteEdit>)>,
}

impl Edits {
    /// Replaces `source[start..end]` of `file` with `after`, written in the file's line ending.
    pub(super) fn replace(
        &mut self,
        file: &str,
        source: &str,
        start: usize,
        end: usize,
        after: &str,
    ) {
        let eol = Eol::of(source);
        let entry = self
            .files
            .entry(file.to_owned())
            .or_insert_with(|| (source.to_owned(), Vec::new()));
        entry.1.push(ByteEdit::new(start, end, eol.apply(after)));
    }

    /// Inserts `text` at `at`.
    pub(super) fn insert(&mut self, file: &str, source: &str, at: usize, text: &str) {
        self.replace(file, source, at, at, text);
    }

    /// Each file's edits sorted and merged, or the file whose edits overlap.
    fn merged(&self) -> Result<Vec<Merged<'_>>, String> {
        let mut out = Vec::new();
        for (file, (source, edits)) in &self.files {
            let mut ordered = edits.clone();
            ordered.sort_by_key(|edit| (edit.start, edit.end));
            let mut merged: Vec<ByteEdit> = Vec::new();
            for edit in ordered {
                match merged.last_mut() {
                    Some(last) if edit.start < last.end => return Err(file.clone()),
                    Some(last) if edit.start == last.end => {
                        last.end = edit.end;
                        last.after.push_str(&edit.after);
                    }
                    _ => merged.push(edit),
                }
            }
            merged.retain(|edit| source.get(edit.start..edit.end) != Some(edit.after.as_str()));
            out.push((file.as_str(), source.as_str(), merged));
        }
        Ok(out)
    }

    /// Each touched file as `(path, before, after)`.
    ///
    /// # Errors
    ///
    /// Names the file whose edits overlap or do not apply.
    pub(super) fn results(&self) -> Result<Vec<(String, String, String)>, String> {
        let mut out = Vec::new();
        for (file, source, edits) in self.merged()? {
            let after =
                super::super::edits::rewrite(source, &edits).ok_or_else(|| file.to_owned())?;
            out.push((file.to_owned(), source.to_owned(), after));
        }
        Ok(out)
    }

    /// Adds every edit to `builder`.
    ///
    /// # Errors
    ///
    /// A refusal when a range does not convert to plan coordinates, or edits overlap.
    pub(super) fn into_plan(self, mut builder: PlanBuilder) -> Result<PlanBuilder, Value> {
        let merged = self
            .merged()
            .map_err(|file| super::super::stale_graph(&file))?;
        for (file, source, edits) in merged {
            if edits.is_empty() {
                continue;
            }
            builder = push_edits(builder, file, source, &edits)?;
        }
        Ok(builder)
    }
}

/// What sits right before an occurrence, past whitespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Before {
    /// `x.name` or `x?.name`: a field, method or property, never a free item.
    Member,
    /// `a::name`: a path segment.
    Path,
    Other,
}

pub(super) fn before(text: &str, offset: usize) -> Before {
    let head = text.get(..offset).unwrap_or_default().trim_end();
    if head.ends_with("::") {
        Before::Path
    } else if head.ends_with('.') && !head.ends_with("..") {
        Before::Member
    } else {
        Before::Other
    }
}

/// The offset where the line holding `offset` starts.
pub(super) fn line_start(text: &str, offset: usize) -> usize {
    text.get(..offset)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |index| index + 1)
}

/// The offset just past the newline that ends the line holding `offset`, or the end of `text`.
pub(super) fn line_end(text: &str, offset: usize) -> usize {
    text.get(offset..)
        .and_then(|tail| tail.find('\n'))
        .map_or(text.len(), |index| offset + index + 1)
}

/// The leading whitespace of the line holding `offset`.
pub(super) fn indentation(text: &str, offset: usize) -> &str {
    let start = line_start(text, offset);
    let line = text.get(start..).unwrap_or_default();
    let width = line.len() - line.trim_start_matches([' ', '\t']).len();
    line.get(..width).unwrap_or_default()
}

/// Identifier words in `code` with their offsets.
pub(super) fn words(code: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut start = None;
    for (index, character) in code.char_indices() {
        let part = character == '_' || character == '$' || character.is_alphanumeric();
        match (part, start) {
            (true, None) => start = Some(index),
            (false, Some(from)) => {
                found.push((from, &code[from..index]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        found.push((from, &code[from..]));
    }
    found
        .into_iter()
        .filter(|(_, word)| !word.starts_with(|first: char| first.is_ascii_digit()))
        .collect()
}

/// Names `code` uses as free names: not after `.` and not after `::`.
pub(super) fn free_names(code: &str) -> Vec<String> {
    let mut names = words(code)
        .into_iter()
        .filter(|(offset, _)| before(code, *offset) == Before::Other)
        .map(|(_, word)| word.to_owned())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names
}

/// Whether `code` calls a method anywhere (`.name(`), which a trait import may be serving.
pub(super) fn calls_methods(code: &str) -> bool {
    words(code).into_iter().any(|(offset, word)| {
        before(code, offset) == Before::Member
            && code
                .get(offset + word.len()..)
                .is_some_and(|rest| rest.trim_start().starts_with(['(', ':']))
    })
}

/// `text` with every range in `cut` blanked to spaces (newlines kept), so offsets stay valid.
pub(super) fn blank(text: &str, cut: &[(usize, usize)]) -> String {
    text.char_indices()
        .map(|(offset, character)| {
            if character != '\n'
                && character != '\r'
                && cut
                    .iter()
                    .any(|(start, end)| offset >= *start && offset < *end)
            {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// Byte spans of `use ...;` statements in Rust code with strings and comments blanked.
pub(super) fn use_statements(code: &str) -> Vec<(usize, usize)> {
    words(code)
        .into_iter()
        .filter(|(_, word)| *word == "use")
        .filter_map(|(offset, _)| {
            let end = code.get(offset..)?.find(';')?;
            Some((offset, offset + end + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Before, Edits, Eol, before, free_names, line_end, line_start, use_statements};

    #[test]
    fn touching_edits_merge_and_overlapping_ones_refuse() {
        let source = "one\ntwo\nthree\n";
        let mut edits = Edits::default();
        edits.replace("a.rs", source, 4, 8, "");
        edits.insert("a.rs", source, 8, "inserted\n");
        let results = edits.results().expect("touching edits merge");
        assert_eq!(results[0].2, "one\ninserted\nthree\n");
        let mut clash = Edits::default();
        clash.replace("a.rs", source, 0, 6, "");
        clash.replace("a.rs", source, 4, 8, "");
        assert!(clash.results().is_err());
    }

    #[test]
    fn inserted_lines_take_the_file_line_ending() {
        let source = "a\r\nb\r\n";
        let mut edits = Edits::default();
        edits.insert("a.rs", source, 3, "x\ny\n");
        assert_eq!(
            edits.results().expect("applies")[0].2,
            "a\r\nx\r\ny\r\nb\r\n"
        );
        assert_eq!(Eol::of("a\nb\n"), Eol::Lf);
    }

    #[test]
    fn member_and_path_positions_are_told_apart() {
        let code = "x.helper(); a::helper(); helper(); 0..helper";
        let offsets = code
            .match_indices("helper")
            .map(|(at, _)| at)
            .collect::<Vec<_>>();
        assert_eq!(before(code, offsets[0]), Before::Member);
        assert_eq!(before(code, offsets[1]), Before::Path);
        assert_eq!(before(code, offsets[2]), Before::Other);
        assert_eq!(before(code, offsets[3]), Before::Other);
        assert_eq!(free_names("x.len() + a::b(c)"), ["a", "c", "x"]);
    }

    #[test]
    fn lines_and_use_statements_are_found() {
        let text = "use a::b;\nfn f() {}\n";
        assert_eq!(line_start(text, 12), 10);
        assert_eq!(line_end(text, 0), 10);
        assert_eq!(use_statements(text), [(0, 9)]);
    }
}
