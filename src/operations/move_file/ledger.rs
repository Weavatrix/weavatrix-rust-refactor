//! What a move found: the paths it rewrites and the references it leaves as written.

use crate::coordinates::utf16_offset;
use crate::plan::sha256_of;
use blazingly_json::{Value, json};
use std::collections::BTreeMap;

/// One path that has to change, located in its file.
pub(super) struct Rewrite {
    pub(super) file: String,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) line: u32,
    pub(super) start_char: u32,
    pub(super) end_char: u32,
    pub(super) before: String,
    pub(super) after: String,
}

/// One reference that could not be rewritten, and where it is.
pub(super) struct Finding {
    pub(super) file: String,
    pub(super) range: Option<(usize, usize)>,
    pub(super) entry: Value,
}

/// A file being read: its path and text.
#[derive(Clone, Copy)]
pub(super) struct At<'a> {
    pub(super) file: &'a str,
    pub(super) source: &'a str,
}

/// Everything found so far.
#[derive(Default)]
pub(super) struct Ledger {
    pub(super) rewrites: Vec<Rewrite>,
    pub(super) findings: Vec<Finding>,
    pub(super) hashes: BTreeMap<String, String>,
}

impl Ledger {
    /// Replaces `source[start..end]` of `at.file` with `after`.
    pub(super) fn edit(&mut self, at: At<'_>, start: usize, end: usize, after: String) {
        let before = at.source.get(start..end).unwrap_or_default().to_owned();
        if before == after
            || self
                .rewrites
                .iter()
                .any(|rewrite| rewrite.file == at.file && rewrite.start == start)
        {
            return;
        }
        let Some((line, start_char, end_char)) = positioned(at.source, (start, end)) else {
            self.note(
                at,
                Some((start, end)),
                "edit",
                &before,
                "the path could not be positioned for an edit, so it was not rewritten",
            );
            return;
        };
        self.hashes
            .entry(at.file.to_owned())
            .or_insert_with(|| sha256_of(at.source));
        self.rewrites.push(Rewrite {
            file: at.file.to_owned(),
            start,
            end,
            line,
            start_char,
            end_char,
            before,
            after,
        });
    }

    /// Records a reference that stays as written, unless a rewrite or an earlier finding
    /// already covers it.
    pub(super) fn note(
        &mut self,
        at: At<'_>,
        range: Option<(usize, usize)>,
        kind: &str,
        written: &str,
        reason: &str,
    ) {
        if let Some((start, end)) = range
            && self.covers(at.file, start, end)
        {
            return;
        }
        let mut entry = json!({
            "file": at.file,
            "kind": kind,
            "specifier": written,
            "reason": reason,
        });
        if let Some((start, _)) = range {
            entry["line"] = json!(line_of(at.source, start));
            entry["excerpt"] = json!(excerpt(at.source, start));
        }
        self.findings.push(Finding {
            file: at.file.to_owned(),
            range,
            entry,
        });
    }

    /// Takes what a scan of a file that cannot be edited found: every rewrite becomes a
    /// reference left as written, for `reason`.
    pub(super) fn absorb_unwritable(&mut self, at: At<'_>, scan: Self, reason: &str) {
        for rewrite in scan.rewrites {
            self.note(
                at,
                Some((rewrite.start, rewrite.end)),
                "unwritable",
                &rewrite.before,
                reason,
            );
        }
        for finding in scan.findings {
            let covered = finding
                .range
                .is_some_and(|(start, end)| self.covers(&finding.file, start, end));
            if !covered {
                self.findings.push(finding);
            }
        }
    }

    fn covers(&self, file: &str, start: usize, end: usize) -> bool {
        let overlaps =
            |from: usize, to: usize| from < end.max(start + 1) && start < to.max(from + 1);
        self.rewrites
            .iter()
            .any(|rewrite| rewrite.file == file && overlaps(rewrite.start, rewrite.end))
            || self.findings.iter().any(|finding| {
                finding.file == file && finding.range.is_some_and(|(from, to)| overlaps(from, to))
            })
    }
}

/// Turns a byte range into the plan's line and UTF-16 columns.
fn positioned(source: &str, range: (usize, usize)) -> Option<(u32, u32, u32)> {
    let before = source.get(..range.0)?;
    let line = u32::try_from(before.matches('\n').count() + 1).ok()?;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let start_column = u32::try_from(range.0 - line_start + 1).ok()?;
    let end_column = u32::try_from(range.1 - line_start + 1).ok()?;
    let start_char = utf16_offset(source, line, start_column).ok()?;
    let end_char = utf16_offset(source, line, end_column).ok()?;
    Some((line, start_char, end_char))
}

fn line_of(source: &str, offset: usize) -> u32 {
    let before = source.get(..offset).unwrap_or(source);
    u32::try_from(before.matches('\n').count() + 1).unwrap_or(u32::MAX)
}

/// The trimmed line holding `offset`, at most 160 characters.
pub(super) fn excerpt(source: &str, offset: usize) -> String {
    let start = source
        .get(..offset)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |index| index + 1);
    let line = source
        .get(start..)
        .and_then(|rest| rest.lines().next())
        .unwrap_or_default()
        .trim();
    line.chars().take(160).collect()
}
