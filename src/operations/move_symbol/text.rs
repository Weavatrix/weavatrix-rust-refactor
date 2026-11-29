//! Text a move writes: per-file byte edits, line endings, and what precedes an occurrence.
//!
//! Every edit is planned in bytes of the file as it was read. Edits that touch (an insertion at
//! the offset where a removal starts) are merged into one, and edits that overlap refuse the
//! plan: two edits over the same bytes would each claim a `before` the other already changed.
//! Inserted lines take the file's own line ending, so a CRLF file never gains bare LF lines.

use super::super::edits::{ByteEdit, push_edits};
use crate::plan::PlanBuilder;
use blazingly_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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
            close_trailing_gap(source, &mut merged);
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

/// A removal that runs to the end of the file (the moved item was the last one) also takes the
/// blank lines before it, down to the line break that ends the code that stays: otherwise the
/// file would end in a blank line, which rustfmt and most formatters reject. Blank lines that
/// another edit already removes or follows are left alone.
fn close_trailing_gap(source: &str, edits: &mut [ByteEdit]) {
    let count = edits.len();
    let floor = count
        .checked_sub(2)
        .and_then(|index| edits.get(index))
        .map_or(0, |edit| edit.end);
    let Some(last) = edits.last_mut() else {
        return;
    };
    if last.end != source.len() || !last.after.is_empty() || last.start <= floor {
        return;
    }
    let Some(head) = source.get(floor..last.start) else {
        return;
    };
    let kept = head.trim_end();
    if kept.is_empty() {
        return;
    }
    let mut start = floor + kept.len();
    let rest = source.get(start..).unwrap_or_default();
    if rest.starts_with("\r\n") {
        start += 2;
    } else if rest.starts_with('\n') {
        start += 1;
    } else {
        return;
    }
    if start < last.start {
        last.start = start;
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

/// The text before the path whose last segment starts at `offset`: `-> crate::a::` of
/// `-> crate::a::Point` is cut back to `-> `.
fn path_head(code: &str, offset: usize) -> &str {
    let mut head = code.get(..offset).unwrap_or_default();
    loop {
        let Some(rest) = head.trim_end().strip_suffix("::") else {
            return head;
        };
        let rest = rest.trim_end();
        let start = rest
            .char_indices()
            .rev()
            .find(|(_, character)| !(*character == '_' || character.is_alphanumeric()))
            .map_or(0, |(index, character)| index + character.len_utf8());
        head = rest.get(..start).unwrap_or_default();
    }
}

/// The word that ends `text` (past trailing whitespace), if `text` ends with one.
fn last_word(text: &str) -> Option<&str> {
    let text = text.trim_end();
    words(text)
        .last()
        .filter(|(offset, word)| offset + word.len() == text.len())
        .map(|(_, word)| *word)
}

/// Whether the type name at `offset` builds or destructures a value (`Name { .. }`,
/// `Name(..)`), rather than naming the type before a body (`-> Name {`, `impl Name {`,
/// `for Name {`) or declaring it.
pub(super) fn builds(code: &str, offset: usize, word: &str) -> bool {
    let opens = code
        .get(offset + word.len()..)
        .is_some_and(|rest| rest.trim_start().starts_with(['{', '(']));
    if !opens {
        return false;
    }
    let head = path_head(code, offset);
    if head.trim_end().ends_with("->") {
        return false;
    }
    !matches!(
        last_word(head),
        Some(
            "impl"
                | "for"
                | "struct"
                | "enum"
                | "union"
                | "trait"
                | "type"
                | "fn"
                | "mod"
                | "dyn"
                | "macro_rules"
        )
    )
}

/// The index of the bracket that closes the one opening at `open`, in `code`.
pub(super) fn closing(code: &str, open: usize) -> Option<usize> {
    let mut depth = 0_i64;
    for (index, character) in code.get(open..)?.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Splits `text` on commas outside brackets and generic arguments (`->` is not a bracket).
pub(super) fn top_level_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_i64;
    let mut start = 0;
    let mut previous = ' ';
    for (index, character) in text.char_indices() {
        match character {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '>' if previous != '-' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text.get(start..index).unwrap_or_default());
                start = index + 1;
            }
            _ => {}
        }
        previous = character;
    }
    parts.push(text.get(start..).unwrap_or_default());
    parts
}

/// The `(` that opens the parameter list of the `fn` whose keyword ends at `after`: past the
/// name and any generic parameters, which may hold parentheses of their own (`F: Fn(u32)`).
pub(super) fn parameter_list(code: &str, after: usize) -> Option<usize> {
    let rest = code.get(after..)?;
    let name = rest.trim_start();
    let mut at = after + (rest.len() - name.len());
    let ident = name
        .char_indices()
        .find(|(_, character)| !(*character == '_' || character.is_alphanumeric()))
        .map_or(name.len(), |(index, _)| index);
    at += ident;
    let tail = code.get(at..)?;
    let trimmed = tail.trim_start();
    at += tail.len() - trimmed.len();
    if trimmed.starts_with('<') {
        let mut depth = 0_i64;
        let mut previous = ' ';
        for (index, character) in trimmed.char_indices() {
            match character {
                '<' => depth += 1,
                '>' if previous != '-' => {
                    depth -= 1;
                    if depth == 0 {
                        at += index + 1;
                        break;
                    }
                }
                _ => {}
            }
            previous = character;
        }
    }
    let tail = code.get(at..)?;
    let trimmed = tail.trim_start();
    trimmed
        .starts_with('(')
        .then_some(at + (tail.len() - trimmed.len()))
}

/// The part of a parameter or `let` pattern before its type annotation (a `:` that is not `::`).
pub(super) fn before_annotation(pattern: &str) -> &str {
    let bytes = pattern.as_bytes();
    let mut depth = 0_i64;
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b':' if depth == 0
                && bytes.get(index + 1) != Some(&b':')
                && (index == 0 || bytes.get(index - 1) != Some(&b':')) =>
            {
                return pattern.get(..index).unwrap_or_default();
            }
            _ => {}
        }
    }
    pattern
}

/// The names a Rust pattern binds: lowercase identifiers that are not a path, a constructor or
/// a keyword of the pattern.
fn pattern_names(pattern: &str, into: &mut BTreeSet<String>) {
    for (offset, word) in words(pattern) {
        let rest = pattern.get(offset + word.len()..).unwrap_or_default();
        let next = rest.trim_start();
        let constructor = next.starts_with(['(', '{']) || next.starts_with("::");
        let lowercase = word.starts_with(|first: char| first == '_' || first.is_lowercase());
        if lowercase
            && !constructor
            && before(pattern, offset) == Before::Other
            && !matches!(word, "mut" | "ref" | "self" | "box" | "_")
        {
            into.insert(word.to_owned());
        }
    }
}

/// Names Rust code binds locally: parameters, `let` patterns, closure parameters and `for`
/// patterns. A name bound here and never called is a local, not a use of an item of that name.
pub(super) fn rust_locals(code: &str) -> BTreeSet<String> {
    let mut bound = BTreeSet::new();
    for (offset, word) in words(code) {
        let after = offset + word.len();
        match word {
            "fn" => {
                let Some(open) = parameter_list(code, after) else {
                    continue;
                };
                if let Some(close) = closing(code, open) {
                    for parameter in top_level_commas(code.get(open + 1..close).unwrap_or_default())
                    {
                        pattern_names(before_annotation(parameter), &mut bound);
                    }
                }
            }
            "let" | "for" => {
                let rest = code.get(after..).unwrap_or_default();
                let stop = if word == "for" { " in " } else { "=" };
                let end = rest
                    .find(stop)
                    .unwrap_or(rest.len())
                    .min(rest.find(';').unwrap_or(rest.len()));
                pattern_names(
                    before_annotation(rest.get(..end).unwrap_or_default()),
                    &mut bound,
                );
            }
            _ => {}
        }
    }
    closure_parameters(code, &mut bound);
    bound
}

/// Closure parameters, `|a, (b, c)|`: a `|` that opens an expression, not a binary or.
fn closure_parameters(code: &str, bound: &mut BTreeSet<String>) {
    let mut search = 0;
    while let Some(found) = code.get(search..).and_then(|rest| rest.find('|')) {
        let open = search + found;
        search = open + 1;
        if code
            .get(open + 1..)
            .is_some_and(|rest| rest.starts_with('|'))
        {
            search = open + 2;
            continue;
        }
        let head = code.get(..open).unwrap_or_default().trim_end();
        let opens = head.is_empty()
            || head.ends_with(['(', ',', '=', '{', ';', '[', '>'])
            || matches!(last_word(head), Some("move" | "return" | "async"));
        if !opens {
            continue;
        }
        let Some(close) = code.get(open + 1..).and_then(|rest| rest.find('|')) else {
            break;
        };
        let parameters = code.get(open + 1..open + 1 + close).unwrap_or_default();
        for parameter in top_level_commas(parameters) {
            pattern_names(before_annotation(parameter), bound);
        }
        search = open + 1 + close + 1;
    }
}

/// Whether `code` calls `name` (`name(`, `name!` or `name::`) at a free position.
pub(super) fn called(code: &str, name: &str) -> bool {
    words(code).into_iter().any(|(offset, word)| {
        word == name
            && before(code, offset) == Before::Other
            && code.get(offset + word.len()..).is_some_and(|rest| {
                let rest = rest.trim_start();
                rest.starts_with('(') || rest.starts_with("::")
            })
    })
}

/// The free names Rust code uses as items: [`free_names`] without the locals ([`rust_locals`])
/// it never calls, so a parameter named like a sibling function is not a use of that function.
pub(super) fn rust_free_names(code: &str) -> BTreeSet<String> {
    let locals = rust_locals(code);
    free_names(code)
        .into_iter()
        .filter(|name| !locals.contains(name) || called(code, name))
        .collect()
}

/// rustfmt's order of two `use` items (written as `use path;`, any visibility): segment by
/// segment, `self` < `super` < `crate` < names < `*` < `{..}`, names compared as text.
pub(super) fn use_order(left: &str, right: &str) -> std::cmp::Ordering {
    let segments = |line: &str| -> Vec<String> {
        let tree = line
            .find("use ")
            .and_then(|at| line.get(at + 4..))
            .unwrap_or(line)
            .trim()
            .trim_end_matches(';')
            .trim()
            .trim_start_matches("::");
        let mut parts = Vec::new();
        let mut depth = 0_i64;
        let mut current = String::new();
        let mut characters = tree.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '{' => depth += 1,
                '}' => depth -= 1,
                ':' if depth == 0 && characters.peek() == Some(&':') => {
                    characters.next();
                    parts.push(std::mem::take(&mut current).trim().to_owned());
                    continue;
                }
                _ => {}
            }
            current.push(character);
        }
        parts.push(current.trim().to_owned());
        parts
    };
    let rank = |segment: &str| match segment {
        "self" => 0,
        "super" => 1,
        "crate" => 2,
        "*" => 4,
        other if other.starts_with('{') => 5,
        _ => 3,
    };
    let (left, right) = (segments(left), segments(right));
    for (a, b) in left.iter().zip(right.iter()) {
        let order = rank(a).cmp(&rank(b)).then_with(|| a.cmp(b));
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

#[cfg(test)]
mod tests {
    use super::{
        Before, Edits, Eol, before, builds, free_names, line_end, line_start, rust_free_names,
        use_order, use_statements,
    };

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

    #[test]
    fn a_type_before_a_body_is_not_a_literal() {
        let code = "fn f() -> crate::a::P { P { x } } impl P { } let P(y) = p; impl T for P {}";
        let at = |nth: usize| {
            code.match_indices('P')
                .nth(nth)
                .map(|(offset, _)| offset)
                .expect("occurrence")
        };
        assert!(!builds(code, at(0), "P"), "return type");
        assert!(builds(code, at(1), "P"), "struct literal");
        assert!(!builds(code, at(2), "P"), "impl header");
        assert!(builds(code, at(3), "P"), "tuple pattern");
        assert!(!builds(code, at(4), "P"), "trait impl header");
    }

    #[test]
    fn locals_named_like_items_are_not_item_uses() {
        let code = "pub fn moved<F: Fn(u32)>(seed: u32, (a, b): (u32, u32)) -> u32 { let mut total = seed; [1].iter().map(|step| step + total).sum::<u32>() + other(a) + b }";
        let free = rust_free_names(code);
        for local in ["seed", "total", "step", "a", "b"] {
            assert!(!free.contains(local), "{local} is a local: {free:?}");
        }
        assert!(free.contains("other"), "{free:?}");
        let called = "fn moved() -> u32 { let first = seed(); let seed = 2; first + seed }";
        assert!(rust_free_names(called).contains("seed"));
    }

    #[test]
    fn use_items_sort_the_way_rustfmt_sorts_them() {
        let mut lines = vec![
            "use std::fmt::Write;",
            "pub use crate::caller::helper;",
            "use super::x;",
            "use blazingly_json::Value;",
            "use crate::util::add;",
            "use crate::util::{a, b};",
        ];
        lines.sort_by(|left, right| use_order(left, right));
        assert_eq!(
            lines,
            [
                "use super::x;",
                "pub use crate::caller::helper;",
                "use crate::util::add;",
                "use crate::util::{a, b};",
                "use blazingly_json::Value;",
                "use std::fmt::Write;",
            ]
        );
    }
}
