//! A refusal from the transaction, in words that name the file, the edit and the cause.
//!
//! `weavatrix-worktree` wraps the edit engine's verdict in its own error — "weavatrix-edit
//! rejected the file plan" — and keeps the verdict as the error's source. The verdict is the
//! useful part: which file, which edit, which other edit it overlaps, and for a before-text
//! mismatch what was expected and what is there. It is read from the source here, so no
//! refusal leaves an agent guessing which of forty edits to fix.

use blazingly_json::{Value, json};
use std::error::Error as _;
use weavatrix_refactor_plan::{EditError, EditPlan, ErrorCode, PlanError};
use weavatrix_worktree::{WorktreeError, WorktreeErrorCode};

/// Where in the plan a failure sits, and what it is, in words.
pub(super) struct Described {
    /// `<file>, edit <n>: <cause>` — or `<file>: <cause>`, or `the plan: <cause>`.
    pub(super) reason: String,
    /// `file`, `fileIndex`, `editIndex`, `relatedEditIndex`, `cause`, `expected`, `found`.
    pub(super) fields: Vec<(&'static str, Value)>,
}

impl Described {
    /// Adds the located fields to a refusal.
    pub(super) fn attach(&self, answer: &mut Value) {
        if let Some(object) = answer.as_object_mut() {
            for (key, value) in &self.fields {
                object.insert((*key).to_owned(), value.clone());
            }
        }
    }
}

/// Describes a transaction failure for `plan`. `moves` says whether the plan was run as an
/// operation plan (renames, deletes, creates), whose file indexes count operations rather than
/// `plan.files`.
pub(super) fn describe(error: &WorktreeError, plan: &EditPlan, moves: bool) -> Described {
    let edit = error
        .source()
        .and_then(|source| source.downcast_ref::<EditError>());
    let profile = error
        .source()
        .and_then(|source| source.downcast_ref::<PlanError>());
    let index = edit
        .and_then(EditError::file_index)
        .or_else(|| error.file_index());
    let path = error
        .path()
        .map(str::to_owned)
        .or_else(|| profile.and_then(PlanError::path).map(str::to_owned))
        .or_else(|| {
            let index = index.or_else(|| profile.and_then(PlanError::operation_index))?;
            if moves {
                operation_paths(plan).into_iter().nth(index)
            } else {
                plan.files.get(index).map(|file| file.path.clone())
            }
        });
    let edit_index = edit
        .and_then(EditError::edit_index)
        .or_else(|| profile.and_then(PlanError::edit_index));
    let related = edit
        .and_then(EditError::related_edit_index)
        .or_else(|| profile.and_then(PlanError::related_edit_index));
    let mut fields = Vec::new();
    let cause = match (edit, profile) {
        (Some(edit), _) => edit_cause(edit, related, &mut fields),
        (None, Some(profile)) => {
            fields.push(("cause", json!(profile.code().as_str())));
            profile.message().to_owned()
        }
        (None, None) => {
            fields.push(("cause", json!(error.code().as_str())));
            worktree_cause(error)
        }
    };
    let location = match (&path, edit_index) {
        (Some(path), Some(edit)) => format!("{path}, edit {edit}"),
        (Some(path), None) => path.clone(),
        (None, Some(edit)) => format!("edit {edit}"),
        (None, None) => "the plan".to_owned(),
    };
    if let Some(path) = &path {
        fields.push(("file", json!(path)));
    }
    if let Some(index) = index.filter(|_| !moves) {
        fields.push(("fileIndex", json!(index)));
    }
    if let Some(edit) = edit_index {
        fields.push(("editIndex", json!(edit)));
    }
    if let Some(related) = related {
        fields.push(("relatedEditIndex", json!(related)));
    }
    Described {
        reason: format!("{location}: {cause}"),
        fields,
    }
}

/// The edit engine's verdict as a sentence.
fn edit_cause(
    edit: &EditError,
    related: Option<usize>,
    fields: &mut Vec<(&'static str, Value)>,
) -> String {
    fields.push(("cause", json!(edit.code().as_str())));
    let message = edit.message();
    match edit.code() {
        ErrorCode::BeforeMismatch => {
            let Some(mismatch) = edit.mismatch() else {
                return "the file's text at the edit's range is not the edit's before text"
                    .to_owned();
            };
            let expected = mismatch.expected().text();
            let found = mismatch.actual().text();
            fields.push(("expected", json!(expected)));
            fields.push(("found", json!(found)));
            format!(
                "the file holds {found:?} at the edit's range, not the edit's before text \
                 {expected:?}{}",
                if mismatch.expected().is_truncated() || mismatch.actual().is_truncated() {
                    " (both shortened)"
                } else {
                    ""
                }
            )
        }
        ErrorCode::OverlappingEdits => related.map_or_else(
            || format!("its range overlaps another edit of the same file ({message})"),
            |other| format!("its range overlaps edit {other} of the same file ({message})"),
        ),
        ErrorCode::PositionOutOfRange => format!(
            "its range lies outside the file or splits a character ({message}); line numbers \
             are 1-based, characters 0-based UTF-16 units"
        ),
        ErrorCode::InvalidPath => format!(
            "the path is not a repository-relative path that stays inside the repository \
             ({message})"
        ),
        ErrorCode::UnprovenEdit => {
            "its provenance is not one that is ever applied (EXACT_LSP, RESOLVED, EXTRACTED or \
             LEXICAL_EXACT)"
                .to_owned()
        }
        _ => message.to_owned(),
    }
}

/// A transaction failure with no edit verdict behind it.
fn worktree_cause(error: &WorktreeError) -> String {
    let words = match error.code() {
        WorktreeErrorCode::SourceHashMismatch => {
            "the file's sha256 is not the one the plan was made against; it changed since"
        }
        WorktreeErrorCode::ConcurrentModification => "the file changed while it was being written",
        WorktreeErrorCode::PathMissing => "the path does not exist",
        WorktreeErrorCode::PathExists => "the path already exists",
        WorktreeErrorCode::PathEscape => "the path leaves the repository",
        WorktreeErrorCode::SymlinkNotAllowed => "the path is or passes through a symbolic link",
        WorktreeErrorCode::NotRegularFile => "the path is not a regular file",
        WorktreeErrorCode::HardlinkNotAllowed => "the file has more than one hard link",
        WorktreeErrorCode::ReadOnlyFile => "the file is read-only",
        WorktreeErrorCode::NonUtf8Source => "the file is not UTF-8 text",
        WorktreeErrorCode::SourceTooLarge | WorktreeErrorCode::TransactionTooLarge => {
            "the change is larger than one transaction may be"
        }
        WorktreeErrorCode::OperationConflict => "two operations of the plan touch the same path",
        WorktreeErrorCode::ReservedPath => "the path is reserved for the transaction journal",
        _ => "",
    };
    let detail = error.message();
    if words.is_empty() {
        format!("{detail} ({} during {})", error.code(), error.phase())
    } else {
        format!(
            "{words} ({detail}; {} during {})",
            error.code(),
            error.phase()
        )
    }
}

/// The path each operation of the plan's operation form names, in the order
/// `as_worktree_plan` builds them: renames (by source), deletes, creates, then the text edits
/// that neither travel with a rename nor sit on a deleted file.
fn operation_paths(plan: &EditPlan) -> Vec<String> {
    let entries = |key: &str| {
        plan.extensions
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .to_vec()
    };
    let field = |entry: &Value, key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let renames = entries("renames");
    let deletes = entries("deletes");
    let sources = renames
        .iter()
        .map(|rename| field(rename, "from"))
        .collect::<Vec<_>>();
    let removed = deletes
        .iter()
        .map(|delete| field(delete, "path"))
        .collect::<Vec<_>>();
    let mut paths = sources.clone();
    paths.extend(removed.iter().cloned());
    paths.extend(
        entries("creates")
            .iter()
            .map(|create| field(create, "path")),
    );
    paths.extend(
        plan.files
            .iter()
            .filter(|file| !sources.contains(&file.path) && !removed.contains(&file.path))
            .map(|file| file.path.clone()),
    );
    paths
}
