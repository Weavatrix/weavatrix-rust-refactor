//! `rollback_last_apply`: restores the most recent retained apply.
//!
//! The exact rollback is weavatrix-worktree's: it compares every path with the receipt's
//! committed evidence and restores the retained backups behind its own journal. What this module
//! adds is the order (the worktree lists receipts by id, not by age) and what happens when that
//! rollback cannot run as it stands: an interrupted transaction is recovered first, and a
//! rollback that stops part-way is completed by recovery as soon as its cause is gone.

use std::path::Path;

use blazingly_json::{Value, json};
use weavatrix_worktree::{UndoReceipt, UndoRollbackReport, Worktree, WorktreeError};

use super::apply_recovery::{self, needs_recovery};

/// What to do after a rollback, naming only steps this server offers.
pub(super) const ROLLED_BACK_NEXT: &str = "the files are back to their content before that \
     apply. To retry the refactor, run the tool that produced the plan again for a fresh one and \
     preview it with apply_edit_plan; rollback_last_apply again undoes the apply before this one.";

/// `rollback_last_apply`.
pub(super) fn rollback_last_apply(root: &Path, write_allowed: bool) -> Value {
    if !write_allowed {
        return json!({
            "status": "WRITE_GATE_CLOSED",
            "reason": "the server was started without source edits enabled",
        });
    }
    let _lock = match super::journal::acquire(root, true) {
        Ok(lock) => lock,
        Err(refusal) => return refusal,
    };
    let tree = match super::apply::worktree(root) {
        Ok(tree) => tree,
        Err(refusal) => return refusal,
    };
    let (receipts, recovered) = match retained(root, &tree) {
        Ok(listed) => listed,
        Err(answer) => return answer,
    };
    let mut answer = roll_back_latest(root, &tree, &receipts);
    apply_recovery::attach(&mut answer, recovered.as_ref());
    answer
}

/// The retained receipts, after recovering an interrupted transaction that kept the worktree
/// from listing them, and what that recovery did.
///
/// # Errors
///
/// The complete answer when recovery stopped, when it completed an interrupted rollback (that
/// rollback is the one this call was for, so nothing else is rolled back), or when the store
/// cannot be read.
fn retained(root: &Path, tree: &Worktree) -> Result<(Vec<UndoReceipt>, Option<Value>), Value> {
    let error = match tree.undo_receipts() {
        Ok(receipts) => return Ok((receipts, None)),
        Err(error) => error,
    };
    if !needs_recovery(&error) {
        return Err(super::apply::failure(&error));
    }
    let recovery = apply_recovery::recover(root, tree)?;
    if let Some(recovery) = &recovery
        && let Some(undo) = &recovery.completed_rollback
    {
        return Err(completed_by_recovery(undo, &recovery.value));
    }
    let recovered = recovery.map(|recovery| recovery.value);
    match tree.undo_receipts() {
        Ok(receipts) => Ok((receipts, recovered)),
        Err(error) => {
            let mut answer = super::apply::failure(&error);
            apply_recovery::attach(&mut answer, recovered.as_ref());
            Err(answer)
        }
    }
}

/// Rolls back the newest retained apply.
fn roll_back_latest(root: &Path, tree: &Worktree, receipts: &[UndoReceipt]) -> Value {
    let ids = receipts
        .iter()
        .map(|receipt| receipt.id().as_str().to_owned())
        .collect::<Vec<_>>();
    let Some(receipt) = super::journal::latest_undo(root, &ids).and_then(|latest| {
        receipts
            .iter()
            .find(|receipt| receipt.id().as_str() == latest)
    }) else {
        return json!({
            "status": "NO_CHANGE",
            "reason": "no retained apply exists for this repository; there is nothing to roll back",
        });
    };
    match tree.rollback_undo(receipt.id()) {
        Ok(report) => rolled_back(root, &report),
        Err(error) if needs_recovery(&error) => {
            stopped_part_way(root, tree, receipt.id().as_str(), &error)
        }
        Err(error) => incomplete(&error),
    }
}

/// `ROLLED_BACK` for an exact rollback, after forgetting the apply and removing the directories
/// it created once they are empty.
fn rolled_back(root: &Path, report: &UndoRollbackReport) -> Value {
    let undo = report.undo_id().as_str();
    let dirs = super::journal::forget_undo(root, undo);
    super::journal::prune_empty(root, &dirs);
    json!({
        "status": "ROLLED_BACK",
        "undoId": undo,
        "restored": report.restored_paths(),
        "rollbackTransactionId": report.rollback_transaction_id(),
        "next": ROLLED_BACK_NEXT,
    })
}

/// A rollback that stopped after it began restoring — a file another program holds open — left
/// its journal. Recovery completes it at once when the cause is already gone; otherwise the
/// answer says what stopped it and the one step that unblocks it, and the next call completes
/// it.
fn stopped_part_way(root: &Path, tree: &Worktree, undo: &str, error: &WorktreeError) -> Value {
    match apply_recovery::recover(root, tree) {
        Err(mut refusal) => {
            if let Some(object) = refusal.as_object_mut() {
                object.insert(
                    "reason".to_owned(),
                    format!(
                        "the rollback of apply {undo} stopped part-way ({}) and could not be \
                         completed yet. The files it had not restored keep the applied content; \
                         the next rollback_last_apply or apply_edit_plan apply completes it once \
                         the cause is gone.",
                        error.message()
                    )
                    .into(),
                );
                object.insert("undoId".to_owned(), undo.into());
            }
            refusal
        }
        Ok(Some(recovery)) if recovery.completed_rollback.as_deref() == Some(undo) => {
            completed_by_recovery(undo, &recovery.value)
        }
        Ok(recovery) => {
            let mut answer = incomplete(error);
            apply_recovery::attach(
                &mut answer,
                recovery.map(|recovery| recovery.value).as_ref(),
            );
            answer
        }
    }
}

/// `ROLLED_BACK` for a rollback recovery completed: an interrupted one, or one that stopped
/// part-way in this call.
fn completed_by_recovery(undo: &str, recovered: &Value) -> Value {
    json!({
        "status": "ROLLED_BACK",
        "undoId": undo,
        "restored": recovered
            .get("files")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        "restoredBy": "recovery",
        "reason": format!(
            "the rollback of apply {undo} had been interrupted part-way; recovery completed it, \
             so no other apply was rolled back"
        ),
        "recovered": recovered,
        "next": ROLLED_BACK_NEXT,
    })
}

/// `ROLLBACK_INCOMPLETE` for a rollback the worktree refused before it changed anything.
fn incomplete(error: &WorktreeError) -> Value {
    let mut answer = json!({
        "status": "ROLLBACK_INCOMPLETE",
        "reason": format!(
            "nothing was restored; the retained contents are kept and the rollback can be \
             retried: {error}"
        ),
    });
    if let (Some(path), Some(object)) = (error.path(), answer.as_object_mut()) {
        object.insert("files".to_owned(), json!([path]));
    }
    answer
}
