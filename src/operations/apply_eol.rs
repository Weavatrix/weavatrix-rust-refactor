//! Line endings an edit would mix into a file.
//!
//! A planner writes `\n` in its replacement text whatever the file uses, so an insert into a
//! CRLF file used to leave it with both kinds of line ending — a diff that touches every line
//! the next time an editor saves it, and in some tools a file that no longer round-trips. The
//! inserted line breaks are converted to the file's dominant line ending before anything is
//! checked or written, and the answer names every file where that happened.
//!
//! The conversion changes only the `after` text, never `before`: the guard still compares the
//! exact bytes the plan was made against, and the token still proves the plan as previewed. A
//! file with no dominant line ending (none at all, or as many of each) is left as planned.

use std::path::{Component, Path};

use blazingly_json::{Value, json};
use weavatrix_refactor_plan::EditPlan;

/// One file whose edits had their line breaks converted.
pub(super) struct Converted {
    path: String,
    eol: Eol,
    edits: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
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

/// The plan with each file's inserted line breaks in that file's dominant line ending, and the
/// files where that changed an edit. A file that cannot be read is left for the worktree to
/// refuse.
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
        let Some(eol) = dominant(&text) else {
            continue;
        };
        let mut edits = 0;
        for edit in &mut file.edits {
            let after = convert(&edit.after, eol);
            if after != edit.after {
                edit.after = after;
                edits += 1;
            }
        }
        if edits > 0 {
            converted.push(Converted {
                path: file.path.clone(),
                eol,
                edits,
            });
        }
    }
    (normalized, converted)
}

/// `lineEndings` entries and one warning per converted file.
pub(super) fn report(converted: &[Converted]) -> (Vec<Value>, Vec<String>) {
    converted
        .iter()
        .map(|file| {
            (
                json!({
                    "path": file.path,
                    "eol": file.eol.label(),
                    "convertedEdits": file.edits,
                }),
                format!(
                    "{}: {} edit(s) carried line breaks unlike the file's {}; they are written \
                     as {} so the file keeps one line ending",
                    file.path,
                    file.edits,
                    file.eol.label(),
                    file.eol.label()
                ),
            )
        })
        .unzip()
}

/// The line ending most of the file's lines use, when one does.
fn dominant(text: &str) -> Option<Eol> {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    match crlf.cmp(&lf) {
        std::cmp::Ordering::Greater => Some(Eol::Crlf),
        std::cmp::Ordering::Less => Some(Eol::Lf),
        std::cmp::Ordering::Equal => None,
    }
}

fn convert(text: &str, eol: Eol) -> String {
    match eol {
        Eol::Lf => text.replace("\r\n", "\n"),
        Eol::Crlf => {
            let mut converted = String::with_capacity(text.len() + text.len() / 16);
            let mut previous = None;
            for character in text.chars() {
                if character == '\n' && previous != Some('\r') {
                    converted.push('\r');
                }
                converted.push(character);
                previous = Some(character);
            }
            converted
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Eol, convert, dominant};

    #[test]
    fn the_dominant_line_ending_needs_a_majority() {
        assert!(dominant("a\r\nb\r\nc\n") == Some(Eol::Crlf));
        assert!(dominant("a\nb\nc\r\n") == Some(Eol::Lf));
        assert!(dominant("a\r\nb\n").is_none());
        assert!(dominant("one line").is_none());
    }

    #[test]
    fn conversion_touches_only_line_breaks_of_the_other_kind() {
        assert_eq!(convert("a\nb\r\nc", Eol::Crlf), "a\r\nb\r\nc");
        assert_eq!(convert("a\r\nb\nc", Eol::Lf), "a\nb\nc");
        assert_eq!(convert("no breaks", Eol::Crlf), "no breaks");
    }
}
