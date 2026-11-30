//! An interrupted transaction, recovered by the next write instead of blocking every write.
//!
//! weavatrix-worktree leaves its journal behind when a process dies mid-transaction or a
//! rollback stops half-way (a file another process holds open). From then on it refuses every
//! new transaction and every undo-store read with `RECOVERY_REQUIRED` until `recover()` runs —
//! and nothing called it, so a repository stayed blocked across sessions until `.weavatrix` was
//! deleted by hand. Recovery is the worktree's own, deterministic, and never overwrites a path
//! that matches neither the recorded before nor the recorded after state; this module decides
//! when to run it and says what it did.
//!
//! A writer (`apply_edit_plan` apply, a planner's apply, `rollback_last_apply`) holds this
//! crate's exclusive repository lock, recovers, and then does what it was asked once. A preview
//! holds only the shared lock and never recovers: it says that an interrupted transaction is
//! pending and that the next write recovers it. The journal is read here only to name the
//! transaction and its files; every decision is the worktree's.

use std::path::{Path, PathBuf};

use blazingly_json::{Value, json};
use weavatrix_worktree::{RecoveryAction, Worktree, WorktreeError, WorktreeErrorCode};

/// The journals weavatrix-worktree keeps while a transaction runs, and what each one records.
const JOURNALS: [(&str, Kind); 4] = [
    ("active-v3.jsonl", Kind::Apply),
    ("active-v2.jsonl", Kind::Apply),
    ("active-undo.jsonl", Kind::Rollback),
    ("active.jsonl", Kind::Edit),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Apply,
    Rollback,
    Edit,
}

impl Kind {
    const fn label(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Rollback => "rollback",
            Self::Edit => "edit",
        }
    }
}

/// What an interrupted transaction's journal says, read before recovery so an answer can name
/// it. Every field is best effort: a journal this cannot read is still the worktree's to judge.
#[derive(Debug)]
pub(super) struct Pending {
    kind: Kind,
    journal: String,
    transaction_id: Option<String>,
    operation: Option<String>,
    /// For an interrupted rollback, the apply it was undoing.
    undo_id: Option<String>,
    files: Vec<String>,
}

impl Pending {
    /// The fields an answer reports about the pending transaction.
    pub(super) fn describe(&self) -> Value {
        let mut value = json!({
            "interrupted": self.kind.label(),
            "journal": self.journal,
            "files": self.files,
        });
        for (key, field) in [
            ("transactionId", &self.transaction_id),
            ("operation", &self.operation),
            ("undoId", &self.undo_id),
        ] {
            if let (Some(text), Some(object)) = (field, value.as_object_mut()) {
                object.insert(key.to_owned(), text.as_str().into());
            }
        }
        value
    }

    fn named(&self) -> String {
        match (self.kind, &self.operation, &self.undo_id) {
            (Kind::Rollback, _, Some(undo)) => format!("rollback of apply {undo}"),
            (_, Some(operation), _) if self.restores_by_content() => {
                format!("rollback by content ({operation})")
            }
            (_, Some(operation), _) => format!("{operation} {}", self.kind.label()),
            _ => self.kind.label().to_owned(),
        }
    }

    /// Whether the interrupted transaction was `rollback_last_apply` restoring an apply by
    /// content (a plain worktree transaction named after it), not an apply.
    fn restores_by_content(&self) -> bool {
        self.kind != Kind::Rollback
            && self
                .operation
                .as_deref()
                .is_some_and(|operation| operation.starts_with("rollback_last_apply"))
    }
}

fn worktree_dir(root: &Path) -> PathBuf {
    root.join(".weavatrix").join("worktree")
}

/// The interrupted transaction whose journal weavatrix-worktree left, if any.
pub(super) fn pending(root: &Path) -> Option<Pending> {
    let dir = worktree_dir(root);
    let (name, kind) = JOURNALS.iter().find(|(name, _)| dir.join(name).is_file())?;
    let text = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let mut pending = Pending {
        kind: *kind,
        journal: format!(".weavatrix/worktree/{name}"),
        transaction_id: None,
        operation: None,
        undo_id: None,
        files: Vec::new(),
    };
    for record in text
        .lines()
        .filter_map(|line| blazingly_json::from_str::<Value>(line).ok())
        .filter_map(|line| line.get("record").cloned())
    {
        read_record(&mut pending, &record);
    }
    if let Some(undo) = pending.undo_id.clone() {
        pending.files = receipt_paths(root, &undo)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
    }
    pending.files.sort();
    pending.files.dedup();
    Some(pending)
}

fn read_record(pending: &mut Pending, record: &Value) {
    let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
    match record.get("type").and_then(Value::as_str) {
        Some("header") => {
            pending.transaction_id = text("transaction_id");
            if pending.kind == Kind::Rollback {
                pending.undo_id = text("operation");
            } else {
                pending.operation = text("operation");
            }
        }
        Some("path_intent" | "prepared_file") => {
            pending.files.extend(text("path"));
        }
        Some("operation") => {
            pending.files.extend(text("source_path"));
            pending.files.extend(text("destination_path"));
        }
        _ => {}
    }
}

/// The paths a retained receipt covers, each with the sha256 it must hold for an exact rollback
/// (`None` when the apply left it absent), read best effort from the receipt weavatrix-worktree
/// wrote. Empty when the receipt cannot be read.
pub(super) fn receipt_paths(root: &Path, undo_id: &str) -> Vec<(String, Option<String>)> {
    receipt_states(root, undo_id)
        .into_iter()
        .map(|state| (state.path, state.after))
        .collect()
}

/// One path of a retained receipt: the sha256 it held before the apply and the one the apply
/// left (`None` for absent).
pub(super) struct ReceiptState {
    pub(super) path: String,
    pub(super) before: Option<String>,
    pub(super) after: Option<String>,
}

/// The sha256 a receipt's slot evidence records, `None` for an absent slot.
fn slot_hash(slot: &Value) -> Option<String> {
    (slot.get("state").and_then(Value::as_str) == Some("present"))
        .then(|| {
            slot.get("evidence")
                .and_then(|evidence| evidence.get("sha256"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .flatten()
}

/// Every path a retained receipt covers with its state before and after the apply, read best
/// effort from the receipt weavatrix-worktree wrote. Empty when the receipt cannot be read.
pub(super) fn receipt_states(root: &Path, undo_id: &str) -> Vec<ReceiptState> {
    if undo_id.len() != 32 || !undo_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Vec::new();
    }
    let path = worktree_dir(root).join(format!("undo-{undo_id}.json"));
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(receipt) = blazingly_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    receipt
        .get("body")
        .and_then(|body| body.get("paths"))
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .filter_map(|entry| {
                    Some(ReceiptState {
                        path: entry.get("path").and_then(Value::as_str)?.to_owned(),
                        before: slot_hash(entry.get("before")?),
                        after: slot_hash(entry.get("after")?),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a worktree failure means an interrupted transaction must be recovered first.
pub(super) fn needs_recovery(error: &WorktreeError) -> bool {
    error.recovery_required()
        || matches!(
            error.code(),
            WorktreeErrorCode::RecoveryRequired | WorktreeErrorCode::JournalCorrupt
        )
}

/// What reading the undo store said about the repository.
pub(super) enum Probe {
    /// No transaction is pending.
    Clear,
    /// An interrupted transaction must be recovered first.
    Pending,
    /// No transaction is pending, but a retained undo receipt is damaged: recovery cannot mend
    /// it, and nothing can be retained or rolled back until it is moved aside. The complete
    /// refusal, naming the receipt and the one safe step.
    Damaged(Value),
    /// The store could not be read for another reason.
    Unreadable(WorktreeError),
}

/// Reads the undo store, which also tells whether a transaction is pending.
///
/// weavatrix-worktree reports a damaged receipt as needing recovery, but with no journal left
/// there is nothing to recover: that store is `Damaged`, never `Pending`, so no answer claims an
/// interrupted transaction that does not exist.
///
/// weavatrix-worktree takes its own short lock to read the store. Two previews of one repository
/// hold this crate's shared lock together and can meet on it; the read is retried briefly
/// rather than reported as a busy repository.
pub(super) fn probe(root: &Path, tree: &Worktree) -> Probe {
    let mut attempts = 0;
    loop {
        match tree.undo_usage() {
            Ok(_) => return Probe::Clear,
            Err(error) if needs_recovery(&error) => {
                return if error.code() == WorktreeErrorCode::UndoCorrupt && pending(root).is_none()
                {
                    Probe::Damaged(damaged_store(root, &error))
                } else {
                    Probe::Pending
                };
            }
            Err(error) if error.code() == WorktreeErrorCode::RootBusy && attempts < 20 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(error) => return Probe::Unreadable(error),
        }
    }
}

/// The retained undo receipts that cannot be read back: not JSON, or not naming their own id.
/// weavatrix-worktree also checks a checksum; a receipt that fails only that is not named here.
fn damaged_receipts(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(worktree_dir(root)) else {
        return Vec::new();
    };
    let mut damaged = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name
                .strip_prefix("undo-")?
                .strip_suffix(".json")?
                .to_owned();
            let intact = std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| blazingly_json::from_str::<Value>(&text).ok())
                .is_some_and(|receipt| {
                    receipt
                        .pointer("/body/transaction_id")
                        .and_then(Value::as_str)
                        == Some(id.as_str())
                });
            (!intact).then_some(id)
        })
        .collect::<Vec<_>>();
    damaged.sort();
    damaged
}

/// `ROLLBACK_INCOMPLETE` for an undo store holding a damaged receipt and no pending transaction:
/// the receipt named, and the one safe step — moving it and its backups aside costs the undo of
/// that one apply and nothing else.
pub(super) fn damaged_store(root: &Path, error: &WorktreeError) -> Value {
    let damaged = damaged_receipts(root);
    let files = damaged
        .iter()
        .map(|id| format!(".weavatrix/worktree/undo-{id}.json"))
        .collect::<Vec<_>>();
    let step = if damaged.is_empty() {
        super::apply_rollback::FRESH_UNDO_HISTORY.to_owned()
    } else {
        let backups = damaged
            .iter()
            .map(|id| format!(".weavatrix/worktree/.weavatrix-{id}-*.backup"))
            .collect::<Vec<_>>();
        format!(
            "while no tool is running, move {} and {} out of the repository (keep the copy). \
             That apply stays applied and only its undo goes; every other retained apply keeps \
             its undo. Then call the tool again.",
            files.join(", "),
            backups.join(", ")
        )
    };
    json!({
        "status": "ROLLBACK_INCOMPLETE",
        "reason": format!(
            "the undo store holds a damaged undo receipt{} ({}); no transaction is pending, so \
             there is nothing to recover, and nothing can be retained or rolled back until it is \
             moved aside. Nothing was written.",
            if files.is_empty() {
                String::new()
            } else {
                format!(" ({})", files.join(", "))
            },
            error.message()
        ),
        "detail": error.to_string(),
        "files": files,
        "manualStep": step,
    })
}

/// What a recovery did.
pub(super) struct Recovery {
    /// The answer's `recovered` member: transaction, action, files, and a sentence.
    pub(super) value: Value,
    /// The apply whose interrupted rollback recovery completed: that rollback has now happened.
    pub(super) completed_rollback: Option<String>,
    /// Whether recovery restored the files an interrupted apply had changed: that apply is
    /// undone, which is what a `rollback_last_apply` asking for it wanted.
    pub(super) undid_apply: bool,
}

/// Recovers the interrupted transaction, under this crate's exclusive repository lock (the
/// caller holds it), and brings the apply order up to date with what recovery left.
///
/// `Ok(None)` when nothing was pending after all.
///
/// # Errors
///
/// `ROLLBACK_INCOMPLETE` when recovery stopped: the worktree's reason, the files involved, and
/// the one manual step that is safe to take.
pub(super) fn recover(root: &Path, tree: &Worktree) -> Result<Option<Recovery>, Value> {
    let pending = pending(root);
    let report = match tree.recover() {
        Ok(report) => report,
        Err(error) => return Err(recovery_failed(&error, pending.as_ref())),
    };
    if report.action() == RecoveryAction::NoPendingTransaction && pending.is_none() {
        return Ok(None);
    }
    let retained = tree
        .undo_receipts()
        .map(|receipts| {
            receipts
                .iter()
                .map(|receipt| receipt.id().as_str().to_owned())
                .collect::<Vec<_>>()
        })
        .ok();
    if let Some(retained) = &retained {
        reconcile(root, retained, report.action(), report.transaction_id());
    }
    let completed_rollback = pending
        .as_ref()
        .filter(|pending| {
            pending.kind == Kind::Rollback && report.action() == RecoveryAction::RolledBack
        })
        .and_then(|pending| pending.undo_id.clone())
        .filter(|undo| {
            retained
                .as_ref()
                .is_some_and(|retained| !retained.contains(undo))
        });
    let undid_apply = report.action() == RecoveryAction::RolledBack
        && pending.as_ref().is_some_and(|pending| {
            pending.kind != Kind::Rollback && !pending.restores_by_content()
        });
    let mut files = pending
        .as_ref()
        .map(|pending| pending.files.clone())
        .unwrap_or_default();
    files.extend(report.files().iter().map(|file| file.path().to_owned()));
    files.sort();
    files.dedup();
    let mut value = pending
        .as_ref()
        .map_or_else(|| json!({}), Pending::describe);
    if let Some(object) = value.as_object_mut() {
        if let Some(id) = report.transaction_id() {
            object.insert("transactionId".to_owned(), id.into());
        }
        object.insert("action".to_owned(), report.action().as_str().into());
        object.insert("files".to_owned(), files.into());
        object.insert(
            "summary".to_owned(),
            summary(pending.as_ref(), report.action()).into(),
        );
    }
    Ok(Some(Recovery {
        value,
        completed_rollback,
        undid_apply,
    }))
}

/// Forgets every recorded apply recovery consumed — an interrupted rollback it completed — and
/// removes the directories that apply created once they are empty. A retained commit whose
/// cleanup recovery finished is recorded as the newest apply.
fn reconcile(root: &Path, retained: &[String], action: RecoveryAction, transaction: Option<&str>) {
    for recorded in super::journal::recorded_undos(root) {
        if !retained.contains(&recorded) {
            let dirs = super::journal::forget_undo(root, &recorded);
            super::journal::prune_empty(root, &dirs);
        }
    }
    if action == RecoveryAction::FinishedCommitCleanup
        && let Some(id) = transaction.filter(|id| retained.iter().any(|kept| kept == id))
        && !super::journal::recorded_undos(root)
            .iter()
            .any(|recorded| recorded == id)
    {
        super::journal::note_apply(root, id, &[]);
    }
}

fn summary(pending: Option<&Pending>, action: RecoveryAction) -> String {
    let named = pending.map_or_else(|| "transaction".to_owned(), Pending::named);
    let transaction = pending
        .and_then(|pending| pending.transaction_id.as_deref())
        .map(|id| format!(" (transaction {id})"))
        .unwrap_or_default();
    let rollback = pending.is_some_and(|pending| pending.kind == Kind::Rollback);
    if action == RecoveryAction::RolledBack && pending.is_some_and(Pending::restores_by_content) {
        return format!(
            "an interrupted {named}{transaction} had restored part of the files; they were put \
             back to the content the apply left, so the rollback can run again whole"
        );
    }
    match (action, rollback) {
        (RecoveryAction::RolledBack, true) => format!(
            "an interrupted {named}{transaction} was completed: its files are back to their \
             content before that apply"
        ),
        (RecoveryAction::DiscardedStaging, true) => format!(
            "an interrupted {named}{transaction} had not changed any file and was abandoned; \
             that apply can still be rolled back"
        ),
        (RecoveryAction::RolledBack, false) => format!(
            "an interrupted {named}{transaction} had changed files; they were restored to \
             their content before it"
        ),
        (RecoveryAction::DiscardedStaging, false) => format!(
            "an interrupted {named}{transaction} had not changed any file; its staged copies \
             were discarded"
        ),
        (RecoveryAction::FinishedCommitCleanup, _) => format!(
            "an interrupted {named}{transaction} had finished writing; its cleanup was \
             completed and it stays applied"
        ),
        (RecoveryAction::NoPendingTransaction, _) => {
            "no interrupted transaction was pending".to_owned()
        }
    }
}

/// The I/O error behind a worktree failure, if one is.
fn io_cause(error: &WorktreeError) -> Option<&std::io::Error> {
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return Some(io);
        }
        source = cause.source();
    }
    None
}

/// Whether a failure is another program holding a file: a sharing or lock violation, or access
/// denied while replacing a file that is open elsewhere.
fn held_open(error: &WorktreeError) -> bool {
    io_cause(error).is_some_and(|io| {
        io.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(io.raw_os_error(), Some(5 | 32 | 33))
    })
}

/// The one manual step that is safe when recovery stopped.
fn manual_step(error: &WorktreeError, files: &[String], pending: Option<&Pending>) -> String {
    if error.code() == WorktreeErrorCode::UndoCorrupt {
        // The receipt of the interrupted transaction itself: created, then the process stopped
        // before it was written. Until the journal finishes as committed it is transitional —
        // recovery removes it for every other outcome — so moving it aside loses nothing.
        let receipt = pending
            .and_then(|pending| pending.transaction_id.as_deref())
            .map_or_else(
                || "the damaged .weavatrix/worktree/undo-<id>.json".to_owned(),
                |id| format!(".weavatrix/worktree/undo-{id}.json"),
            );
        return format!(
            "the undo receipt of the interrupted transaction, {receipt}, is damaged — the \
             process stopped while it was being written. While no tool is running, move that \
             one file out of the repository (keep the copy), then call rollback_last_apply \
             again: recovery then finishes the transaction. Do not delete .weavatrix: it holds \
             the backups recovery restores from."
        );
    }
    let named = error
        .path()
        .map(str::to_owned)
        .or_else(|| files.first().cloned())
        .unwrap_or_else(|| "the files listed".to_owned());
    if held_open(error) {
        return format!(
            "close the program that has {named} open (an editor, a build, a file watcher, a \
             virus scanner), then call rollback_last_apply again; recovery resumes where it \
             stopped."
        );
    }
    if error.code() == WorktreeErrorCode::JournalCorrupt {
        return "the transaction journal is damaged, so recovery cannot tell which files it \
                changed. Check that the files listed hold the content you want, then move the \
                journal named in `pending.journal` out of .weavatrix (keep the copy) and call \
                rollback_last_apply again."
            .to_owned();
    }
    format!(
        "{named} was changed by something else while the transaction was interrupted. Give it \
         back the content it had before that transaction (or the content the transaction wrote), \
         then call rollback_last_apply again. Do not delete .weavatrix: it holds the backups \
         recovery restores from."
    )
}

/// `ROLLBACK_INCOMPLETE` for a recovery that stopped.
fn recovery_failed(error: &WorktreeError, pending: Option<&Pending>) -> Value {
    let mut files = pending
        .map(|pending| pending.files.clone())
        .unwrap_or_default();
    if let Some(path) = error.path()
        && !files.iter().any(|file| file == path)
    {
        files.insert(0, path.to_owned());
    }
    let named = pending.map_or_else(|| "transaction".to_owned(), Pending::named);
    let mut answer = json!({
        "status": "ROLLBACK_INCOMPLETE",
        "reason": format!(
            "an interrupted {named} must be recovered before anything else is written, and \
             recovery stopped: {}. Nothing else was written.",
            error.message()
        ),
        "detail": error.to_string(),
        "files": files,
        "manualStep": manual_step(error, &files, pending),
    });
    if let (Some(pending), Some(object)) = (pending, answer.as_object_mut()) {
        object.insert("pending".to_owned(), pending.describe());
    }
    answer
}

/// Recovers a pending transaction before a write spends its confirmation.
///
/// `Ok(Some(recovered))` when recovery ran (the caller reports it), `Ok(None)` when nothing was
/// pending.
///
/// # Errors
///
/// `ROLLBACK_INCOMPLETE` when recovery stopped, or `REPO_BUSY` when another process holds
/// weavatrix-worktree's own lock. Either way the confirmation is not spent.
pub(super) fn before_write(root: &Path, tree: &Worktree) -> Result<Option<Recovery>, Value> {
    match probe(root, tree) {
        Probe::Pending => recover(root, tree),
        Probe::Damaged(refusal) => Err(refusal),
        Probe::Unreadable(error) if error.code() == WorktreeErrorCode::RootBusy => Err(json!({
            "status": "REPO_BUSY",
            "reason": format!(
                "another process holds this repository's transaction lock: {error}. Retry; \
                 the confirmation is not spent."
            ),
        })),
        Probe::Clear | Probe::Unreadable(_) => Ok(None),
    }
}

/// The note a preview carries when a transaction is pending: it is never reported as a busy
/// repository, because it is not one.
pub(super) fn pending_note(root: &Path) -> Value {
    let mut note = pending(root).map_or_else(|| json!({}), |pending| pending.describe());
    if let Some(object) = note.as_object_mut() {
        object.insert(
            "note".to_owned(),
            "an interrupted transaction is pending. This preview reads the files as they are \
             now; the next apply_edit_plan apply or rollback_last_apply recovers it first — \
             restoring the files it had changed, if any — and then does what it was asked. If \
             recovery changes a file this plan touches, that apply answers STALE."
                .into(),
        );
    }
    note
}

/// Adds what recovery did to an answer, as `recovered`.
pub(super) fn attach(answer: &mut Value, recovered: Option<&Value>) {
    if let (Some(recovered), Some(object)) = (recovered, answer.as_object_mut()) {
        object.insert("recovered".to_owned(), recovered.clone());
    }
}
