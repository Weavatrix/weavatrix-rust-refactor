//! `rollback_last_apply`: restores the most recent retained apply.
//!
//! The exact rollback is weavatrix-worktree's: it compares every path with the receipt's
//! committed evidence and restores the retained backups behind its own journal. What this module
//! adds is the order (the worktree lists receipts by id, not by age) and what happens when that
//! rollback cannot run as it stands: an interrupted transaction is recovered first, and a
//! rollback that stops part-way is completed by recovery as soon as its cause is gone.

use std::path::Path;

use blazingly_json::{Value, json};
use weavatrix_worktree::{
    UndoReceipt, UndoRollbackReport, Worktree, WorktreeError, WorktreeErrorCode,
};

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
    if error.code() == WorktreeErrorCode::UndoCorrupt && apply_recovery::pending(root).is_none() {
        // A damaged receipt with no transaction pending: nothing to recover.
        return Err(apply_recovery::damaged_store(root, &error));
    }
    let recovery = apply_recovery::recover(root, tree)?;
    if let Some(recovery) = &recovery
        && let Some(undo) = &recovery.completed_rollback
    {
        return Err(completed_by_recovery(undo, &recovery.value));
    }
    if let Some(recovery) = &recovery
        && recovery.undid_apply
    {
        return Err(apply_undone_by_recovery(&recovery.value));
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
///
/// The order comes from the content ledgers' sequence numbers when every retained apply has
/// one, else from `refactor-journal.json`. A lost or damaged journal is written again from the
/// ledgers; when the order still cannot be proven the answer says so — how many applies are
/// retained, and why none is chosen — instead of claiming there is nothing to roll back.
fn roll_back_latest(root: &Path, tree: &Worktree, receipts: &[UndoReceipt]) -> Value {
    let ids = receipts
        .iter()
        .map(|receipt| receipt.id().as_str().to_owned())
        .collect::<Vec<_>>();
    // An apply whose receipt is gone — consumed by a rollback stopped before it forgot the
    // apply — leaves the order, and the directories made for it go once empty.
    let mut known = super::journal::recorded_undos(root);
    known.extend(super::journal::ledgers(root).into_iter().map(|(id, _)| id));
    known.sort();
    known.dedup();
    for recorded in known {
        if !ids.contains(&recorded) {
            let dirs = super::journal::forget_undo(root, &recorded);
            super::journal::prune_empty(root, &dirs);
        }
    }
    super::journal::drop_stale_ledgers(root, &ids);
    let order = super::journal::apply_order(root, &ids);
    let rebuilt = super::journal::rebuild(root, &order);
    let Some(receipt) = order.latest().and_then(|latest| {
        receipts
            .iter()
            .find(|receipt| receipt.id().as_str() == latest)
    }) else {
        return unprovable(&order);
    };
    let mut answer = roll_back(root, tree, receipt);
    if rebuilt {
        super::apply::push_warning(
            &mut answer,
            &format!(
                "APPLY_ORDER_REBUILT: .weavatrix/refactor-journal.json was {}; the order of the \
                 {} retained apply(es) was taken from their content ledgers and the file written \
                 again",
                order.journal.describe(),
                order.ordered.len()
            ),
        );
    }
    answer
}

/// The answer when no retained apply can be chosen: `NO_CHANGE` when none is retained (or every
/// one was already undone), otherwise `ROLLBACK_INCOMPLETE` saying exactly why.
fn unprovable(order: &super::journal::ApplyOrder) -> Value {
    let live = order.ordered.len() + order.unordered.len();
    if live == 0 {
        return json!({
            "status": "NO_CHANGE",
            "reason": "no retained apply exists for this repository; there is nothing to roll back",
        });
    }
    json!({
        "status": "ROLLBACK_INCOMPLETE",
        "reason": format!(
            "{live} retained applies exist, but which is newest cannot be proven: the apply-order \
             file .weavatrix/refactor-journal.json is {}, and {} of them have no content ledger \
             to date them (an older version made them, or .weavatrix/refactor-ledger was lost). \
             None was rolled back: rolling back the wrong one would undo an older change \
             underneath a newer one. Their changes are still applied.",
            if order.journal == super::journal::JournalState::Present {
                "present but does not record those"
            } else {
                order.journal.describe()
            },
            order.unordered.len()
        ),
        "retainedApplies": live,
        "undated": order.unordered,
        "dated": order.ordered,
        "manualStep": FRESH_UNDO_HISTORY,
    })
}

/// The one safe step when the retained applies cannot be ordered: their changes stay, only
/// their undo goes. Shared with the capacity refusal, which meets the same history.
pub(super) const FRESH_UNDO_HISTORY: &str = "compare the files with version control to decide \
     which changes to keep and undo any by hand. To start a fresh undo history, move \
     .weavatrix/worktree out of the repository (keep the copy) while no tool is running: every \
     change stays applied, only its undo goes with the copy.";

/// Rolls back one retained apply.
fn roll_back(root: &Path, tree: &Worktree, receipt: &UndoReceipt) -> Value {
    match tree.rollback_undo(receipt.id()) {
        Ok(report) => rolled_back(root, &report),
        // A conflict is decided before anything changes; a refusal raised mid-restore (a path
        // that diverged while the rollback ran) leaves a journal, which recovery resolves.
        Err(error)
            if error.code() == WorktreeErrorCode::UndoConflict && !needs_recovery(&error) =>
        {
            by_content(root, tree, receipt, &error)
        }
        Err(error) if needs_recovery(&error) => {
            stopped_part_way(root, tree, receipt.id().as_str(), &error)
        }
        Err(error) => incomplete(&error),
    }
}

/// What to do about paths that diverged from what an apply left.
const UNBLOCK: &str = "Nothing was restored. To roll this apply back, give each listed path the \
     content the apply left (undo the later edits to it, put back a missing one, remove one now \
     present) and call rollback_last_apply again. Applies older than this one cannot be rolled \
     back before it.";

/// The worktree refused the exact rollback as a conflict. The content ledger decides: when every
/// path still holds exactly what the apply left, only the files' identities changed (an atomic
/// save, or a later apply and rollback of the same path), and the before state is restored by
/// content as one transaction; otherwise every diverged path is listed and nothing is restored.
/// An apply without a ledger keeps the exact rollback's refusal, with every drifted path its
/// receipt lets this read.
fn by_content(root: &Path, tree: &Worktree, receipt: &UndoReceipt, error: &WorktreeError) -> Value {
    let undo = receipt.id().as_str();
    let Some(ledger) = super::apply_ledger::read(root, undo) else {
        let paths = super::apply_recovery::receipt_paths(root, undo)
            .into_iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>();
        if super::apply_ledger::receipt_undone(root, undo) {
            return already_undone(root, tree, receipt, "", &paths);
        }
        return drift_refusal(
            undo,
            error,
            super::apply_ledger::receipt_drift(root, undo),
            "this apply has no usable content ledger (missing, damaged, or made by an older \
             version), so it can only be rolled back exactly",
        );
    };
    let drifted = super::apply_ledger::drift(root, &ledger);
    if !drifted.is_empty() {
        if super::apply_ledger::undone(root, &ledger) {
            return already_undone(root, tree, receipt, ledger.operation(), &ledger.paths());
        }
        return drift_refusal(undo, error, drifted, "the content ledger shows it");
    }
    let plan = match super::apply_ledger::restore_plan(root, &ledger) {
        Ok(plan) => plan,
        Err(unrestorable) => return unrestorable_refusal(undo, error, &unrestorable),
    };
    let restored = if plan.operations.is_empty() {
        Ok(None)
    } else {
        tree.apply_plan(&plan).map(Some)
    };
    match restored {
        Ok(report) => restored_by_content(root, tree, receipt, &ledger, error, report.as_ref()),
        Err(failed) if needs_recovery(&failed) => {
            let mut answer = incomplete(&failed);
            match apply_recovery::recover(root, tree) {
                Ok(recovery) => apply_recovery::attach(
                    &mut answer,
                    recovery.map(|recovery| recovery.value).as_ref(),
                ),
                Err(refusal) => answer = refusal,
            }
            answer
        }
        Err(failed) => {
            let mut answer = incomplete(&failed);
            answer["reason"] = format!(
                "every path holds what apply {undo} left, but restoring it by content failed, so \
                 nothing was restored: {failed}"
            )
            .into();
            answer
        }
    }
}

/// `ROLLED_BACK` after a restore by content: the stale receipt is discarded (or, when the
/// worktree will not discard it, marked spent so it is never rolled back again and is evicted
/// first), the apply forgotten, and the directories it created removed once empty.
fn restored_by_content(
    root: &Path,
    tree: &Worktree,
    receipt: &UndoReceipt,
    ledger: &super::apply_ledger::Ledger,
    conflict: &WorktreeError,
    report: Option<&weavatrix_worktree::WorktreeApplyReport>,
) -> Value {
    let undo = receipt.id().as_str();
    let discarded = tree.discard_undo(receipt.id());
    let dirs = super::journal::forget_undo(root, undo);
    if discarded.is_err() {
        super::journal::mark_spent(root, undo);
    }
    super::journal::prune_empty(root, &dirs);
    let paths = ledger.paths();
    let changed = conflict
        .path()
        .map_or_else(|| "a path".to_owned(), str::to_owned);
    let mut answer = json!({
        "status": "ROLLED_BACK",
        "undoId": undo,
        "operation": ledger.operation(),
        "restored": paths.len(),
        "restoredBy": "content",
        "restoredByContent": paths,
        "identityChanged": conflict.path().map_or_else(Vec::new, |path| vec![path.to_owned()]),
        "reason": format!(
            "weavatrix-worktree refused the exact rollback because {changed} is no longer the \
             file it wrote ({}), although every path holds exactly the content the apply left — \
             what an editor's atomic save or a later apply and rollback of the same file does. \
             Every path was restored by content from the ledger, in one transaction.",
            conflict.message()
        ),
        "next": ROLLED_BACK_NEXT,
    });
    if let (Some(report), Some(object)) = (report, answer.as_object_mut()) {
        object.insert(
            "rollbackTransactionId".to_owned(),
            report.transaction_id().into(),
        );
    }
    if let Err(error) = discarded {
        super::apply::push_warning(
            &mut answer,
            &format!(
                "UNDO_RECEIPT_KEPT: the stale undo receipt {undo} could not be discarded \
                 ({error}); it is marked spent, is never rolled back again, and is the first \
                 evicted"
            ),
        );
    }
    answer
}

/// `ROLLED_BACK` for an apply whose paths all hold their content from before it already: an
/// earlier rollback restored them and was stopped (a crash, a kill) before it dropped the
/// receipt, or the files were put back by hand. Nothing is written; the receipt is discarded (or
/// marked spent when the worktree will not discard it), the apply forgotten and the directories
/// it created removed once empty, so the next rollback reaches the apply before it.
fn already_undone(
    root: &Path,
    tree: &Worktree,
    receipt: &UndoReceipt,
    operation: &str,
    paths: &[String],
) -> Value {
    let undo = receipt.id().as_str();
    let discarded = tree.discard_undo(receipt.id());
    let dirs = super::journal::forget_undo(root, undo);
    if discarded.is_err() {
        super::journal::mark_spent(root, undo);
    }
    super::journal::prune_empty(root, &dirs);
    let mut answer = json!({
        "status": "ROLLED_BACK",
        "undoId": undo,
        "restored": 0,
        "restoredBy": "already",
        "alreadyRestored": paths,
        "reason": format!(
            "every path apply {undo} changed already holds its content from before it — an \
             earlier rollback_last_apply restored them and was stopped before it could drop the \
             undo, or they were put back by hand. Nothing was written; its undo was dropped."
        ),
        "next": ROLLED_BACK_NEXT,
    });
    if !operation.is_empty()
        && let Some(object) = answer.as_object_mut()
    {
        object.insert("operation".to_owned(), operation.into());
    }
    if let Err(error) = discarded {
        super::apply::push_warning(
            &mut answer,
            &format!(
                "UNDO_RECEIPT_KEPT: the stale undo receipt {undo} could not be discarded \
                 ({error}); it is marked spent, is never rolled back again, and is the first \
                 evicted"
            ),
        );
    }
    answer
}

/// `ROLLBACK_INCOMPLETE` for an apply every path of which holds what it left, but whose before
/// state cannot be restored by content — a ledger copy lost or damaged since the apply. Nothing
/// is restored: writing bytes that do not verify would be a wrong restore reported as a rollback.
fn unrestorable_refusal(
    undo: &str,
    conflict: &WorktreeError,
    unrestorable: &super::apply_ledger::Unrestorable,
) -> Value {
    let files = unrestorable.path.iter().cloned().collect::<Vec<_>>();
    let named = unrestorable
        .path
        .clone()
        .unwrap_or_else(|| "each path".to_owned());
    json!({
        "status": "ROLLBACK_INCOMPLETE",
        "undoId": undo,
        "reason": format!(
            "apply {undo} cannot be rolled back exactly ({}), and not by content either: {}. \
             Nothing was restored.",
            conflict.message(),
            unrestorable.reason
        ),
        "files": files,
        "detail": conflict.to_string(),
        "manualStep": format!(
            "give {named}, and every other path apply {undo} changed, its content from before \
             the apply (from version control), then call rollback_last_apply again: an apply \
             whose paths all hold their content from before it is recognised as undone, its \
             undo is dropped, and the next rollback reaches the apply before it."
        ),
    })
}

/// `ROLLBACK_INCOMPLETE` naming every path that diverged from what the apply left, and how.
fn drift_refusal(undo: &str, conflict: &WorktreeError, drifted: Vec<Value>, why: &str) -> Value {
    let mut drifted = drifted;
    if drifted.is_empty()
        && let Some(path) = conflict.path()
    {
        drifted.push(json!({
            "path": path,
            "drift": "identity changed",
            "detail": "it holds the content the apply left, but it is no longer the same file \
                       (replaced by a copy)",
        }));
    }
    let listed = drifted
        .iter()
        .filter_map(|entry| {
            Some(format!(
                "{} ({})",
                entry.get("path").and_then(Value::as_str)?,
                entry.get("drift").and_then(Value::as_str)?
            ))
        })
        .collect::<Vec<_>>();
    json!({
        "status": "ROLLBACK_INCOMPLETE",
        "undoId": undo,
        "reason": format!(
            "apply {undo} cannot be rolled back: {} of its paths no longer hold what it left — \
             {}; {why}. {UNBLOCK}",
            drifted.len(),
            listed.join(", ")
        ),
        "drifted": drifted,
        "files": drifted
            .iter()
            .filter_map(|entry| entry.get("path").cloned())
            .collect::<Vec<_>>(),
        "detail": conflict.to_string(),
    })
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

/// `ROLLED_BACK` when recovery restored the files an interrupted apply had changed: that apply
/// — the last one, never completed — is undone, and no other apply is rolled back in the same
/// call, as for an interrupted rollback.
fn apply_undone_by_recovery(recovered: &Value) -> Value {
    let transaction = recovered
        .get("transactionId")
        .and_then(Value::as_str)
        .unwrap_or("of unknown id");
    json!({
        "status": "ROLLED_BACK",
        "restored": recovered
            .get("files")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        "restoredBy": "recovery",
        "reason": format!(
            "the last apply (transaction {transaction}) had been interrupted part-way; recovery \
             restored every file it had changed, which undoes it. No other apply was rolled \
             back."
        ),
        "recovered": recovered,
        "next": "rollback_last_apply again undoes the completed apply before the interrupted \
                 one, if one is retained.",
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
