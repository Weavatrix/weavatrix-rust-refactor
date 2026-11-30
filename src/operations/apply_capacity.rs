//! Whether a new apply can keep its undo, and which retained applies it pushes out.
//!
//! weavatrix-worktree's undo store holds at most 32 receipts and 384 MiB (its defaults, and the
//! retention this crate asks for). A retained commit that does not fit is refused at commit
//! time — after a preview already said the plan was fine — and the writer evicts the oldest
//! retained apply to make room. Two things were missing: nothing checked that the plan could
//! fit at all before history was evicted for it, and nothing told the agent, before it applied,
//! that the oldest applies would stop being undoable. This module answers both from the store's
//! own usage, before anything is evicted.

use std::collections::BTreeSet;
use std::path::Path;

use blazingly_json::{Value, json};
use weavatrix_worktree::{
    UndoReceipt, UndoRetention, Worktree, WorktreeError, WorktreeLimits, WorktreeOperation,
    WorktreePlan,
};

/// What one receipt adds beyond the backups it keeps — its own JSON — per receipt and per path.
/// Deliberately generous: a preview should warn about at least as much as apply evicts.
const RECEIPT_BASE_BYTES: u64 = 4 * 1024;
const RECEIPT_PATH_BYTES: u64 = 2 * 1024;

/// The store's ceilings: the retention this crate asks for, within the worktree's limits.
pub(super) fn limits() -> (usize, u64) {
    let retention = UndoRetention::default();
    let limits = WorktreeLimits::default();
    let bytes = retention.max_bytes().min(limits.max_total_undo_bytes);
    (
        retention.max_receipts().min(limits.max_undo_receipts),
        u64::try_from(bytes).unwrap_or(u64::MAX),
    )
}

/// The undo bytes `plan` will retain: a backup of every file it replaces, moves or deletes, at
/// that file's size, plus its receipt.
pub(super) fn plan_bytes(root: &Path, plan: &WorktreePlan) -> u64 {
    let mut sources = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for operation in &plan.operations {
        match operation {
            WorktreeOperation::Modify(file) => {
                sources.insert(file.path.as_str());
                paths.insert(file.path.as_str());
            }
            WorktreeOperation::Delete(file) => {
                sources.insert(file.path.as_str());
                paths.insert(file.path.as_str());
            }
            WorktreeOperation::Rename(file) => {
                sources.insert(file.from.as_str());
                paths.insert(file.from.as_str());
                paths.insert(file.to.as_str());
            }
            WorktreeOperation::Create(file) => {
                paths.insert(file.path.as_str());
            }
        }
    }
    let backups = sources
        .iter()
        .filter_map(|path| std::fs::symlink_metadata(root.join(path)).ok())
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .fold(0_u64, u64::saturating_add);
    let receipt = RECEIPT_PATH_BYTES
        .saturating_mul(u64::try_from(paths.len()).unwrap_or(u64::MAX))
        .saturating_add(RECEIPT_BASE_BYTES);
    backups.saturating_add(receipt)
}

/// What committing a plan will do to the undo store.
#[derive(Debug)]
pub(super) struct Outlook {
    receipts: usize,
    bytes: u64,
    max_receipts: usize,
    max_bytes: u64,
    plan_bytes: u64,
    /// The retained applies that stop being undoable, oldest first: undo id and operation.
    pub(super) evicts: Vec<(String, String)>,
    /// Why the plan cannot keep an undo at all, when it cannot.
    pub(super) blocked: Option<String>,
    /// The safe step out, when the block is a history whose order cannot be proven.
    manual_step: Option<&'static str>,
    /// The complete refusal when the store itself is damaged (a receipt that cannot be read).
    damaged: Option<Value>,
}

impl Outlook {
    /// The outlook of a store holding a damaged receipt: every plan is refused with `refusal`
    /// (its status replaced by the caller's) until the receipt is moved aside.
    pub(super) fn damaged(refusal: Value) -> Self {
        let (max_receipts, max_bytes) = limits();
        Self {
            receipts: 0,
            bytes: 0,
            max_receipts,
            max_bytes,
            plan_bytes: 0,
            evicts: Vec::new(),
            blocked: None,
            manual_step: None,
            damaged: Some(refusal),
        }
    }

    /// The numbers behind the decision, as an answer carries them in `undoCapacity`.
    pub(super) fn numbers(&self) -> Value {
        json!({
            "receipts": self.receipts,
            "maxReceipts": self.max_receipts,
            "bytes": self.bytes,
            "maxBytes": self.max_bytes,
            "planBytes": self.plan_bytes,
        })
    }

    /// The `undoEviction` member and the warning a preview carries when applying the plan
    /// evicts retained applies; `None` when it evicts none.
    pub(super) fn eviction_note(&self) -> Option<(Value, String)> {
        if self.evicts.is_empty() {
            return None;
        }
        let count = self.evicts.len();
        let named = self
            .evicts
            .iter()
            .map(|(id, operation)| {
                if operation.is_empty() {
                    id.clone()
                } else {
                    format!("{id} ({operation})")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let warning = format!(
            "UNDO_EVICTS_OLDEST: the undo store is full ({} of {} applies, {} of {} bytes), so \
             applying this plan ends the undo of the {count} oldest retained apply(es): {named}. \
             They stay applied but rollback_last_apply can no longer undo them.",
            self.receipts, self.max_receipts, self.bytes, self.max_bytes
        );
        let note = json!({
            "code": "UNDO_EVICTS_OLDEST",
            "count": count,
            "undoIds": self.evicts.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            "operations": self.evicts.iter().map(|(_, operation)| operation.clone()).collect::<Vec<_>>(),
            "capacity": self.numbers(),
        });
        Some((note, warning))
    }

    /// The refusal for a plan that cannot keep an undo, under `status`.
    pub(super) fn refusal(&self, status: &str) -> Option<Value> {
        if let Some(damaged) = &self.damaged {
            let mut refusal = damaged.clone();
            if let Some(object) = refusal.as_object_mut() {
                object.insert("status".to_owned(), status.into());
            }
            return Some(refusal);
        }
        let reason = self.blocked.as_ref()?;
        let mut refusal = json!({
            "status": status,
            "reason": reason,
            "undoCapacity": self.numbers(),
        });
        if let (Some(step), Some(object)) = (self.manual_step, refusal.as_object_mut()) {
            object.insert("manualStep".to_owned(), step.into());
        }
        Some(refusal)
    }
}

/// Decides, before anything is evicted, whether a plan retaining `plan_bytes` can keep its undo,
/// and which retained applies must go for it to fit: spent receipts first, then the oldest
/// whose age is proven. A plan larger than the whole store, or one that does not fit even with
/// every evictable apply gone, is `blocked`.
///
/// # Errors
///
/// The worktree's refusal to read its store (an interrupted transaction, a busy lock).
pub(super) fn outlook(
    root: &Path,
    tree: &Worktree,
    plan_bytes: u64,
) -> Result<Outlook, WorktreeError> {
    let usage = tree.undo_usage()?;
    let receipts = tree.undo_receipts()?;
    let (max_receipts, max_bytes) = limits();
    let mut outlook = Outlook {
        receipts: usage.receipts(),
        bytes: usage.bytes(),
        max_receipts,
        max_bytes,
        plan_bytes,
        evicts: Vec::new(),
        blocked: None,
        manual_step: None,
        damaged: None,
    };
    if max_receipts == 0 || plan_bytes > max_bytes {
        outlook.blocked = Some(format!(
            "this plan can never keep an undo: it retains about {plan_bytes} bytes (a backup of \
             every file it replaces, moves or deletes, plus its receipt), and the undo store \
             holds at most {max_bytes} bytes. Nothing was evicted for it. Split it into smaller \
             plans."
        ));
        return Ok(outlook);
    }
    let ids = receipts
        .iter()
        .map(|receipt| receipt.id().as_str().to_owned())
        .collect::<Vec<_>>();
    let retained = receipts
        .iter()
        .map(weavatrix_worktree::UndoReceipt::retained_bytes)
        .fold(0_u64, u64::saturating_add);
    let per_receipt =
        usage.bytes().saturating_sub(retained) / u64::try_from(receipts.len().max(1)).unwrap_or(1);
    let fits = |count: usize, bytes: u64| {
        count < max_receipts && bytes.saturating_add(plan_bytes) <= max_bytes
    };
    let (mut count, mut bytes) = (usage.receipts(), usage.bytes());
    let order = super::journal::apply_order(root, &ids);
    for id in order.freeable() {
        if fits(count, bytes) {
            break;
        }
        let freed = receipts
            .iter()
            .find(|receipt| receipt.id().as_str() == id)
            .map_or(0, weavatrix_worktree::UndoReceipt::retained_bytes)
            .saturating_add(per_receipt);
        count = count.saturating_sub(1);
        bytes = bytes.saturating_sub(freed);
        let operation = super::journal::ledger(root, &id)
            .and_then(|manifest| {
                manifest
                    .get("operation")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        outlook.evicts.push((id, operation));
    }
    if !fits(count, bytes) {
        outlook.manual_step = Some(super::apply_rollback::FRESH_UNDO_HISTORY);
        outlook.blocked = Some(format!(
            "the undo store is full ({} of {max_receipts} applies, {} of {max_bytes} bytes) and \
             this plan needs about {plan_bytes} more bytes, but no retained apply can be evicted \
             to make room: {}. Nothing was evicted or written.",
            usage.receipts(),
            usage.bytes(),
            unevictable(&order)
        ));
    }
    Ok(outlook)
}

/// Why the retained applies that could make room cannot be evicted, in words.
fn unevictable(order: &super::journal::ApplyOrder) -> String {
    let mut reasons = Vec::new();
    if !order.unordered.is_empty() {
        reasons.push(format!(
            "{} have no proven age (neither .weavatrix/refactor-journal.json nor a content \
             ledger dates them), and evicting a newer one would break rollback order — \
             rollback_last_apply says which",
            order.unordered.len()
        ));
    }
    let refused = order.spent.len() + order.stuck.len();
    if refused > 0 {
        reasons.push(format!(
            "weavatrix-worktree refused to discard {refused} because their retained backups no \
             longer match their receipts (a copied or restored repository, or a damaged backup)"
        ));
    }
    if reasons.is_empty() {
        reasons.push("none is retained".to_owned());
    }
    reasons.join("; ")
}

/// Every repository path a plan replaces, moves away or deletes: the files a commit must be able
/// to replace.
fn replaced(plan: &WorktreePlan) -> Vec<&str> {
    plan.operations
        .iter()
        .filter_map(|operation| match operation {
            WorktreeOperation::Modify(file) => Some(file.path.as_str()),
            WorktreeOperation::Delete(file) => Some(file.path.as_str()),
            WorktreeOperation::Rename(file) => Some(file.from.as_str()),
            WorktreeOperation::Create(_) => None,
        })
        .collect()
}

/// The refusal when another program holds a file the plan replaces open so that it cannot be
/// replaced (Windows): the commit would fail after older applies' undo had been discarded to
/// make room for it. Checked before anything is evicted.
fn held_refusal(root: &Path, plan: &WorktreePlan) -> Option<Value> {
    let held = replaced(plan)
        .into_iter()
        .filter(|path| super::journal::held_elsewhere(root, path))
        .collect::<Vec<_>>();
    if held.is_empty() {
        return None;
    }
    Some(json!({
        "status": "STALE",
        "reason": format!(
            "{} is open in another program that keeps it from being replaced (an editor, a \
             build, a file watcher, a virus scanner). The undo store is full, and making room \
             would discard the undo of older applies for a commit that cannot replace that \
             file, so nothing was evicted and nothing was written. Close that program, then \
             preview the plan again.",
            held.join(", ")
        ),
        "files": held,
    }))
}

/// The retained receipts and their order, read now.
fn order_now(
    root: &Path,
    tree: &Worktree,
) -> Option<(Vec<UndoReceipt>, super::journal::ApplyOrder)> {
    let receipts = tree.undo_receipts().ok()?;
    let ids = receipts
        .iter()
        .map(|receipt| receipt.id().as_str().to_owned())
        .collect::<Vec<_>>();
    let order = super::journal::apply_order(root, &ids);
    Some((receipts, order))
}

/// Discards one retained undo and forgets it — its ledger with it — returning `{undoId,
/// operation}`. When the worktree refuses to discard it (its retained backups no longer match
/// the receipt), it is remembered as stuck, never counted on to make room again, and `None` is
/// returned.
fn evict(root: &Path, tree: &Worktree, receipts: &[UndoReceipt], undo: &str) -> Option<Value> {
    let receipt = receipts
        .iter()
        .find(|receipt| receipt.id().as_str() == undo)?;
    let operation = super::journal::ledger(root, undo)
        .and_then(|manifest| manifest.get("operation").cloned())
        .unwrap_or(Value::Null);
    if tree.discard_undo(receipt.id()).is_err() {
        super::journal::mark_stuck(root, undo);
        return None;
    }
    super::journal::forget_undo(root, undo);
    Some(json!({"undoId": undo, "operation": operation}))
}

/// The first round of making room for `plan` in a full undo store, before anything a user could
/// still undo is discarded: a file the plan replaces held open elsewhere refuses it; receipts
/// whose changes were already undone go (silently: no undo is lost); then the outlook decides —
/// a plan that cannot fit is refused, otherwise the applies it names are evicted, oldest first,
/// into `evicted`. Every receipt tried goes into `tried`.
///
/// # Errors
///
/// The refusal, with nothing a user could undo evicted.
pub(super) fn make_room(
    root: &Path,
    tree: &Worktree,
    plan: &WorktreePlan,
    evicted: &mut Vec<Value>,
    tried: &mut BTreeSet<String>,
) -> Result<(), Value> {
    if let Some(refusal) = held_refusal(root, plan) {
        return Err(refusal);
    }
    if let Some((receipts, order)) = order_now(root, tree) {
        for id in &order.spent {
            tried.insert(id.clone());
            let _ = evict(root, tree, &receipts, id);
        }
    }
    let Ok(outlook) = outlook(root, tree, plan_bytes(root, plan)) else {
        return Ok(());
    };
    if let Some(refusal) = outlook.refusal("INVALID_PLAN") {
        return Err(refusal);
    }
    let receipts = tree.undo_receipts().unwrap_or_default();
    for (id, _) in &outlook.evicts {
        tried.insert(id.clone());
        evicted.extend(evict(root, tree, &receipts, id));
    }
    Ok(())
}

/// Evicts the oldest evictable receipt not tried yet, skipping any the worktree refuses to
/// discard; `None` when none is left.
pub(super) fn evict_next(
    root: &Path,
    tree: &Worktree,
    tried: &mut BTreeSet<String>,
) -> Option<Value> {
    let (receipts, order) = order_now(root, tree)?;
    order
        .evictable()
        .into_iter()
        .filter(|id| !order.spent.contains(id))
        .filter(|id| tried.insert(id.clone()))
        .find_map(|id| evict(root, tree, &receipts, &id))
}

/// The refusal when the store stayed full after every evictable receipt was tried: the
/// outlook's numbers and its reason when it now sees the plan cannot fit, and always the one
/// way out.
pub(super) fn no_room(root: &Path, tree: &Worktree, plan: &WorktreePlan) -> Value {
    outlook(root, tree, plan_bytes(root, plan))
        .ok()
        .and_then(|outlook| outlook.refusal("INVALID_PLAN"))
        .unwrap_or_else(|| {
            json!({
                "status": "INVALID_PLAN",
                "reason": "the undo store is full and no retained apply could be evicted to \
                           make room for this one. Nothing was written.",
                "manualStep": super::apply_rollback::FRESH_UNDO_HISTORY,
            })
        })
}

#[cfg(test)]
mod tests {
    use super::{limits, outlook};
    use blazingly_json::Value;

    #[test]
    fn a_plan_larger_than_the_whole_store_is_blocked_and_evicts_nothing() {
        let root = crate::test_support::fixture_repository("capacity-never", &[("a.rs", "x\n")]);
        let tree = weavatrix_worktree::Worktree::open(&root).expect("worktree");
        let (_, max_bytes) = limits();
        let outlook = outlook(&root, &tree, max_bytes + 1).expect("store readable");
        assert!(outlook.evicts.is_empty());
        let refusal = outlook.refusal("PREVIEW_BLOCKED").expect("blocked");
        assert_eq!(
            refusal.get("status").and_then(Value::as_str),
            Some("PREVIEW_BLOCKED")
        );
        assert_eq!(
            refusal
                .pointer("/undoCapacity/planBytes")
                .and_then(Value::as_u64),
            Some(max_bytes + 1)
        );
        assert!(
            refusal
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| reason.contains("can never keep an undo")),
            "{refusal:?}"
        );
        let fits = super::outlook(&root, &tree, 1).expect("store readable");
        assert!(fits.blocked.is_none() && fits.evicts.is_empty());
    }
}
