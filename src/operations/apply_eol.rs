//! Line endings an edit would mix into a file.
//!
//! A planner writes `\n` in its replacement text whatever the file uses, so an insert into a
//! CRLF file used to leave it with both kinds of line ending — a diff that touches every line
//! the next time an editor saves it, and in some tools a file that no longer round-trips. The
//! rule is judged on the whole file, not on one edit's text: the plan is applied in memory, and
//! only when the result mixes line endings are the edits' line breaks converted to the file's
//! dominant one. Each break is judged with its neighbours in the file, so an insert between a
//! CRLF line's `\r` and `\n` (v1 coordinates keep the `\r` in the line) or an edit that ends
//! after that `\r` is completed rather than doubled. The answer names every file where that
//! happened.
//!
//! What is never converted: a plan whose result has one kind of line ending (a deliberate
//! conversion of the whole file included), and an edit whose only change is its line endings —
//! that edit means them. When the result still mixes line endings that the file did not mix
//! before, the answer says so and names the file instead of claiming it keeps one.
//!
//! The conversion changes only the `after` text, never `before`: the guard still compares the
//! exact bytes the plan was made against, and the token still proves the plan as previewed. A
//! file with no dominant line ending (none at all, or as many of each) is left as planned.

use std::path::{Component, Path};

use blazingly_json::{Value, json};
use weavatrix_refactor_plan::{ApplyLimits, EditPlan, FileEdit, prepare_edits_with_limits};
use weavatrix_worktree::WorktreeLimits;

/// One file whose line endings the applier converted, or whose result mixes them anyway.
pub(super) struct Converted {
    path: String,
    /// The line ending converted breaks were written in; `None` when nothing was converted.
    eol: Option<Eol>,
    /// How many edits had their line breaks converted.
    edits: usize,
    /// Plan-order indices of edits that change only line endings, left as planned.
    deliberate: Vec<usize>,
    /// The result's line breaks when it mixes kinds the file did not mix before the plan.
    mixed: Option<Counts>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Eol {
    Lf,
    Crlf,
}

impl Eol {
    const fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
        }
    }
}

/// How many line breaks of each kind a text holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Counts {
    crlf: usize,
    lf: usize,
    /// A `\r` not followed by `\n`.
    cr: usize,
}

impl Counts {
    fn of(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut counts = Self::default();
        for (index, byte) in bytes.iter().enumerate() {
            match byte {
                b'\n' if index > 0 && bytes[index - 1] == b'\r' => counts.crlf += 1,
                b'\n' => counts.lf += 1,
                b'\r' if bytes.get(index + 1) != Some(&b'\n') => counts.cr += 1,
                _ => {}
            }
        }
        counts
    }

    /// More than one kind of line break.
    fn mixed(self) -> bool {
        [self.crlf, self.lf, self.cr]
            .iter()
            .filter(|count| **count > 0)
            .count()
            > 1
    }

    /// The line ending most of the lines use, when one does.
    fn dominant(self) -> Option<Eol> {
        match self.crlf.cmp(&self.lf) {
            std::cmp::Ordering::Greater => Some(Eol::Crlf),
            std::cmp::Ordering::Less => Some(Eol::Lf),
            std::cmp::Ordering::Equal => None,
        }
    }

    fn describe(self) -> String {
        let mut parts = Vec::new();
        for (count, label) in [(self.crlf, "CRLF"), (self.lf, "LF"), (self.cr, "a bare CR")] {
            if count > 0 {
                parts.push(format!("{count} ending in {label}"));
            }
        }
        parts.join(", ")
    }
}

/// The plan with each file's line breaks converted where the result would otherwise mix line
/// endings, and the files where that happened or could not be avoided. A file that cannot be
/// read, or whose edits do not apply, is left for the worktree to refuse.
pub(super) fn normalize(root: &Path, plan: &EditPlan) -> (EditPlan, Vec<Converted>) {
    let mut normalized = plan.clone();
    let mut converted = Vec::new();
    for file in &mut normalized.files {
        let relative = Path::new(&file.path);
        let confined = !relative.is_absolute()
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
        if !confined {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(relative)) else {
            continue;
        };
        if let Some(found) = normalize_file(&text, file) {
            converted.push(found);
        }
    }
    (normalized, converted)
}

fn apply_limits() -> ApplyLimits {
    let limits = WorktreeLimits::default();
    ApplyLimits {
        max_source_bytes: limits.max_source_bytes_per_file,
        max_edits: limits.max_edits_per_file,
        max_output_bytes: limits.max_output_bytes_per_file,
    }
}

/// Converts one file's edits in place; `Some` when the answer has something to say about it.
fn normalize_file(text: &str, file: &mut FileEdit) -> Option<Converted> {
    let prepared = prepare_edits_with_limits(text, &file.edits, apply_limits()).ok()?;
    if !Counts::of(&prepared.apply().text).mixed() {
        // One kind of line ending (or none) in the result: nothing is mixed, whatever the
        // edits wrote — a deliberate conversion of the whole file included.
        return None;
    }
    let original = Counts::of(text);
    let target = original.dominant();
    let changes = prepared.changes().collect::<Vec<_>>();
    let mut written = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut rewritten = Vec::new();
    let mut deliberate = Vec::new();
    for (position, change) in changes.iter().enumerate() {
        written.push_str(text.get(cursor..change.source_range.start).unwrap_or(""));
        cursor = cursor.max(change.source_range.end);
        let after = match target {
            Some(_) if only_line_endings(change.before, change.after) => {
                deliberate.push(change.input_order);
                change.after.to_owned()
            }
            Some(eol) => {
                // The text that follows in the file, unless another edit starts right there.
                let adjacent = changes
                    .get(position + 1)
                    .is_some_and(|next| next.source_range.start == change.source_range.end);
                let following = if adjacent {
                    None
                } else {
                    text.get(change.source_range.end..)
                        .and_then(|rest| rest.chars().next())
                };
                convert(change.after, eol, written.chars().next_back(), following)
            }
            None => change.after.to_owned(),
        };
        if after != change.after {
            rewritten.push((change.input_order, after.clone()));
        }
        written.push_str(&after);
    }
    written.push_str(text.get(cursor..).unwrap_or(""));
    let edits = rewritten.len();
    for (order, after) in rewritten {
        if let Some(edit) = file.edits.get_mut(order) {
            edit.after = after;
        }
    }
    let result = Counts::of(&written);
    let mixed = (result.mixed() && !original.mixed()).then_some(result);
    deliberate.sort_unstable();
    (edits > 0 || mixed.is_some()).then(|| Converted {
        path: file.path.clone(),
        eol: target.filter(|_| edits > 0),
        edits,
        deliberate,
        mixed,
    })
}

/// An edit whose `before` and `after` differ only in their line endings.
fn only_line_endings(before: &str, after: &str) -> bool {
    before != after && before.replace('\r', "") == after.replace('\r', "")
}

/// `after` with its line breaks in `eol`, judged with `previous`, the character written just
/// before it, and `following`, the file's character just after the edit (`None` when unknown).
///
/// To CRLF: a `\n` gets a `\r` unless one precedes it, in `after` or just before the edit, and
/// an `after` that ends right before the file's `\n` ends with `\r`, so a CRLF line the edit
/// cut keeps its ending. To LF: a `\r` that pairs with a `\n` is dropped.
fn convert(after: &str, eol: Eol, previous: Option<char>, following: Option<char>) -> String {
    let characters = after.chars().collect::<Vec<_>>();
    let mut converted = String::with_capacity(after.len() + after.len() / 16 + 1);
    match eol {
        Eol::Crlf => {
            for (index, character) in characters.iter().enumerate() {
                let before = if index == 0 {
                    previous
                } else {
                    characters.get(index - 1).copied()
                };
                if *character == '\n' && before != Some('\r') {
                    converted.push('\r');
                }
                converted.push(*character);
            }
            // The file's '\n' after the edit lost the '\r' before it (the range ended after
            // that '\r', or the insert sits between the two): the edit's text supplies it.
            if following == Some('\n') && characters.last().copied().or(previous) != Some('\r') {
                converted.push('\r');
            }
        }
        Eol::Lf => {
            for (index, character) in characters.iter().enumerate() {
                let next = characters.get(index + 1).copied().or(following);
                if *character == '\r' && next == Some('\n') {
                    continue;
                }
                converted.push(*character);
            }
        }
    }
    converted
}

/// `lineEndings` entries and one warning per file.
pub(super) fn report(converted: &[Converted]) -> (Vec<Value>, Vec<String>) {
    converted
        .iter()
        .map(|file| (entry(file), warning(file)))
        .unzip()
}

fn entry(file: &Converted) -> Value {
    let mut entry = json!({"path": file.path, "convertedEdits": file.edits});
    if let Some(object) = entry.as_object_mut() {
        if let Some(eol) = file.eol {
            object.insert("eol".to_owned(), eol.label().into());
        }
        if !file.deliberate.is_empty() {
            object.insert(
                "lineEndingOnlyEdits".to_owned(),
                file.deliberate.clone().into(),
            );
        }
        object.insert("mixed".to_owned(), file.mixed.is_some().into());
    }
    entry
}

fn warning(file: &Converted) -> String {
    let converted = file.eol.map(|eol| {
        format!(
            "{} edit(s) carried line breaks unlike the file's {}; they are written as {}",
            file.edits,
            eol.label(),
            eol.label()
        )
    });
    let Some(mixed) = file.mixed else {
        return format!(
            "{}: {} so the file keeps one line ending",
            file.path,
            converted.unwrap_or_default()
        );
    };
    let because = if file.deliberate.is_empty() {
        "the edits split or replace line breaks in a way no conversion of their text repairs"
            .to_owned()
    } else {
        format!(
            "edit(s) {} change only line endings and are written as planned",
            file.deliberate
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "{}: {}the result mixes line endings ({} lines), which the file did not before: {because}. \
         Check its line endings after applying.",
        file.path,
        converted
            .map(|text| format!("{text}, but "))
            .unwrap_or_default(),
        mixed.describe()
    )
}

#[cfg(test)]
mod tests {
    use super::{Counts, Eol, convert, only_line_endings};

    #[test]
    fn the_dominant_line_ending_needs_a_majority() {
        assert_eq!(Counts::of("a\r\nb\r\nc\n").dominant(), Some(Eol::Crlf));
        assert_eq!(Counts::of("a\nb\nc\r\n").dominant(), Some(Eol::Lf));
        assert_eq!(Counts::of("a\r\nb\n").dominant(), None);
        assert_eq!(Counts::of("one line").dominant(), None);
    }

    #[test]
    fn a_bare_cr_counts_as_its_own_kind() {
        let counts = Counts::of("a\r\r\nb\n");
        assert_eq!((counts.crlf, counts.lf, counts.cr), (1, 1, 1));
        assert!(counts.mixed());
        assert!(!Counts::of("a\r\nb\r\n").mixed());
    }

    #[test]
    fn conversion_touches_only_line_breaks_of_the_other_kind() {
        assert_eq!(convert("a\nb\r\nc", Eol::Crlf, None, None), "a\r\nb\r\nc");
        assert_eq!(convert("a\r\nb\nc", Eol::Lf, None, None), "a\nb\nc");
        assert_eq!(convert("no breaks", Eol::Crlf, None, None), "no breaks");
    }

    #[test]
    fn conversion_completes_a_crlf_the_edit_sits_inside() {
        // Inserted between '\r' and '\n': the leading break pairs with the file's '\r', and the
        // file's '\n' after the insert needs a '\r' of its own.
        assert_eq!(
            convert("\nfn d() {}", Eol::Crlf, Some('\r'), Some('\n')),
            "\nfn d() {}\r"
        );
        // An edit that ended after a line's '\r' and dropped it.
        assert_eq!(
            convert("fn a() {} ", Eol::Crlf, None, Some('\n')),
            "fn a() {} \r"
        );
        // One that replaced "x\r" with a line break: both breaks end in CRLF.
        assert_eq!(convert("y\n", Eol::Crlf, Some('a'), Some('\n')), "y\r\n\r");
        // A deletion that took a line's '\r' with it gives it back.
        assert_eq!(convert("", Eol::Crlf, Some('a'), Some('\n')), "\r");
        assert_eq!(convert("", Eol::Crlf, Some('\r'), Some('\n')), "");
        // A '\r' at the end of an LF-file edit pairs with the file's '\n'.
        assert_eq!(convert("x\r", Eol::Lf, None, Some('\n')), "x");
    }

    #[test]
    fn an_edit_of_line_endings_alone_is_recognised() {
        assert!(only_line_endings("a\r\nb\r\n", "a\nb\n"));
        assert!(only_line_endings("a\r", "a"));
        assert!(!only_line_endings("a\r", "a "));
        assert!(!only_line_endings("same", "same"));
    }
}
