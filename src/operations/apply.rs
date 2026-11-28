//! The write path: preview, apply, roll back.
//!
//! The transaction itself belongs to `weavatrix-worktree` — journal, atomic replacement, crash
//! recovery and undo are its job, and reimplementing any of that here would be a second, weaker
//! copy of a thing that already works. What this module owns is the contract: which statuses an
//! agent sees, and the rule that a preview is the only way to get permission to write.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::envelope::read_envelope;
use crate::token::TokenStore;
use blazingly_json::{Value, json};
use weavatrix_refactor_plan::{ApplyLimits, EditPlan, apply_edits_with_limits};
use weavatrix_worktree::{
    CreateFile, DeleteFile, RenameFile, TransactionPhase, UndoRetention, Worktree,
    WorktreeDryRunReport, WorktreeError, WorktreeErrorCode, WorktreeLimits, WorktreeOperation,
    WorktreePlan,
};

/// The transaction takes a plan of operations; a text edit plan is the all-`Modify` case of one.
///
/// Going through the retained-apply path rather than the plain one is what makes
/// `rollback_last_apply` possible at all: only that path keeps the previous contents.
///
/// The envelope's extensions map onto the other operations: `renames` (`from`, `to`, `sha256`;
/// text edits on `from` travel with the move), `deletes` (`path`, `sha256`), and `creates`
/// (`path`, `content`) — a new file with exactly that content, at a path that must not exist.
fn as_worktree_plan(plan: &EditPlan) -> Result<WorktreePlan, Value> {
    let renames = extension_array(plan, "renames");
    let deletes = extension_array(plan, "deletes");
    let sources = renames
        .iter()
        .filter_map(|rename| rename.get("from").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    let removed = deletes
        .iter()
        .filter_map(|delete| delete.get("path").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    let mut operations = Vec::new();
    for rename in renames {
        let (Some(from), Some(to), Some(hash)) = (
            rename.get("from").and_then(Value::as_str),
            rename.get("to").and_then(Value::as_str),
            rename.get("sha256").and_then(Value::as_str),
        ) else {
            return Err(invalid_rename());
        };
        let edits = plan
            .files
            .iter()
            .find(|file| file.path == from)
            .map(|file| file.edits.clone())
            .unwrap_or_default();
        operations.push(WorktreeOperation::Rename(
            RenameFile::new(from, to, hash).with_edits(edits),
        ));
    }
    for delete in deletes {
        let (Some(path), Some(hash)) = (
            delete.get("path").and_then(Value::as_str),
            delete.get("sha256").and_then(Value::as_str),
        ) else {
            return Err(invalid_delete());
        };
        operations.push(WorktreeOperation::Delete(DeleteFile::new(path, hash)));
    }
    for (path, content) in creates(plan)? {
        operations.push(WorktreeOperation::Create(CreateFile::new(path, content)));
    }
    operations.extend(plan.files.iter().filter_map(|file| {
        if sources.contains(&file.path) || removed.contains(&file.path) {
            None
        } else {
            Some(WorktreeOperation::Modify(file.clone()))
        }
    }));
    Ok(WorktreePlan::new(plan.operation.clone(), operations))
}

fn invalid_rename() -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": "a rename entry is missing from, to, or sha256",
    })
}

fn invalid_delete() -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": "a delete entry is missing path or sha256",
    })
}

fn invalid_create() -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": "a create entry is missing path or content, or its path is empty",
    })
}

/// The plan's `creates` entries as `(path, content)`, refusing a malformed one.
fn creates(plan: &EditPlan) -> Result<Vec<(&str, &str)>, Value> {
    extension_array(plan, "creates")
        .iter()
        .map(|create| {
            match (
                create.get("path").and_then(Value::as_str),
                create.get("content").and_then(Value::as_str),
            ) {
                (Some(path), Some(content)) if !path.is_empty() => Ok((path, content)),
                _ => Err(invalid_create()),
            }
        })
        .collect()
}

/// Refuses a create whose path leaves the repository, passes through a symbolic link, or
/// already exists — creating over an existing file would be an overwrite nobody previewed.
fn check_creates(root: &Path, plan: &EditPlan) -> Result<(), Value> {
    for (path, _) in creates(plan)? {
        let parent = confined_parent(root, path, "create path")?;
        if let Some(parent) = parent.as_deref() {
            reject_linked_ancestor(root, parent)?;
        }
        let target = root.join(path);
        if target.exists() || target.is_symlink() {
            return Err(json!({
                "status": "INVALID_PLAN",
                "reason": format!(
                    "{path} already exists; a create never overwrites. Modify it with an edit \
                     instead, or choose a new path."
                ),
            }));
        }
    }
    Ok(())
}

/// Files the plan would leave syntactically broken although they parse today, as
/// `(path, message)`.
///
/// Each modified file's resulting text is computed exactly as the worktree will write it — the
/// same applier, v1 coordinates (1-based lines, 0-based UTF-16 characters, a byte-order mark
/// counting as one), line endings untouched — and checked with
/// [`super::syntax_gate::regression`]. A renamed file is checked under its destination path, a
/// created file against an empty "before", and a deleted file not at all. A file that cannot be
/// read or whose edits do not apply is left to the worktree, which refuses it on its own.
fn syntax_regressions(root: &Path, plan: &EditPlan) -> Vec<(String, String)> {
    let destinations = extension_array(plan, "renames")
        .iter()
        .filter_map(|rename| {
            Some((
                rename.get("from").and_then(Value::as_str)?,
                rename.get("to").and_then(Value::as_str)?,
            ))
        })
        .collect::<BTreeMap<_, _>>();
    let deleted = extension_array(plan, "deletes")
        .iter()
        .filter_map(|delete| delete.get("path").and_then(Value::as_str))
        .collect::<BTreeSet<_>>();
    let limits = WorktreeLimits::default();
    let limits = ApplyLimits {
        max_source_bytes: limits.max_source_bytes_per_file,
        max_edits: limits.max_edits_per_file,
        max_output_bytes: limits.max_output_bytes_per_file,
    };
    let mut found = Vec::new();
    for file in &plan.files {
        // A path that leaves the repository is the worktree's to refuse; it is never read here.
        if deleted.contains(file.path.as_str()) || confined_parent(root, &file.path, "").is_err() {
            continue;
        }
        let Ok(before) = std::fs::read_to_string(root.join(&file.path)) else {
            continue;
        };
        let Ok(applied) = apply_edits_with_limits(&before, &file.edits, limits) else {
            continue;
        };
        let checked = destinations
            .get(file.path.as_str())
            .copied()
            .unwrap_or(&file.path);
        if let Some(message) = regression_message(checked, &before, &applied.text) {
            found.push((checked.to_owned(), message));
        }
    }
    for (path, content) in creates(plan).unwrap_or_default() {
        if let Some(message) = regression_message(path, "", content) {
            found.push((path.to_owned(), message));
        }
    }
    found
}

/// The `PREVIEW_BLOCKED` refusal for a plan that would break a file that parses today, or
/// `None` when it breaks none.
///
/// For a producing tool that previews and issues its own confirmation (rather than going
/// through `apply_edit_plan`): call it after the worktree dry run passes and before issuing a
/// token. The refusal carries `syntaxRegressions: [{path, message}]`. `None` is not a proof the
/// result parses — only that no check that ran saw it break; see `syntax_gate::check_kind`.
pub(super) fn syntax_preview_refusal(root: &Path, plan: &EditPlan) -> Option<Value> {
    let regressions = syntax_regressions(root, plan);
    (!regressions.is_empty()).then(|| syntax_refusal("PREVIEW_BLOCKED", &regressions))
}

fn regression_message(path: &str, before: &str, after: &str) -> Option<String> {
    super::syntax_gate::regression(path, before, after).map(|refusal| {
        refusal
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the file no longer parses")
            .to_owned()
    })
}

/// The refusal for a plan that breaks files, under the status the caller's phase uses.
fn syntax_refusal(status: &str, regressions: &[(String, String)]) -> Value {
    let listed = regressions
        .iter()
        .map(|(path, message)| format!("{path}: {message}"))
        .collect::<Vec<_>>()
        .join("; ");
    json!({
        "status": status,
        "reason": format!(
            "the plan would leave {} file(s) that parse today unparseable, so nothing can be \
             applied: {listed}. The producing tool's plan is wrong; do not apply it by hand.",
            regressions.len()
        ),
        "syntaxRegressions": regressions
            .iter()
            .map(|(path, message)| json!({"path": path, "message": message}))
            .collect::<Vec<_>>(),
    })
}

enum PreviewError {
    Tree(WorktreeError),
    Plan(Value),
}

fn extension_array<'plan>(plan: &'plan EditPlan, key: &str) -> &'plan [Value] {
    plan.extensions
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn moves_paths(plan: &EditPlan) -> bool {
    ["renames", "deletes", "creates"]
        .iter()
        .any(|key| plan.extensions.contains_key(*key))
}

fn worktree(root: &std::path::Path) -> Result<Worktree, Value> {
    Worktree::open(root).map_err(|error| {
        json!({
            "status": "REPO_BUSY",
            "reason": format!("the repository could not be opened for writing: {error}"),
        })
    })
}

/// Turns a transaction failure into the contract status that describes it.
///
/// Matched on the error's own code rather than on its prose. Sniffing a message for "hash" is
/// how a stale file gets reported as an invalid plan the day someone rewords the error, and the
/// difference matters: a stale tree is fixed by previewing again, an invalid plan never is.
fn failure(error: &WorktreeError) -> Value {
    use WorktreeErrorCode as Code;
    let status = match error.code() {
        Code::SourceHashMismatch | Code::ConcurrentModification => "STALE",
        Code::RootBusy | Code::RecoveryRequired => "REPO_BUSY",
        Code::RollbackFailed | Code::JournalCorrupt => "ROLLBACK_INCOMPLETE",
        _ => "INVALID_PLAN",
    };
    json!({"status": status, "reason": error.to_string()})
}

/// Whether a failure means the working tree moved under the plan.
fn is_stale(error: &WorktreeError) -> bool {
    matches!(
        error.code(),
        WorktreeErrorCode::SourceHashMismatch | WorktreeErrorCode::ConcurrentModification
    )
}

/// Applies a plan that a producing operation has just recomputed from the current graph.
///
/// The caller never supplies this plan. It repeats the operation arguments and presents the
/// preview token; consuming that token against the recomputed envelope proves the apply still
/// names exactly what was previewed.
pub(super) fn apply_generated_plan(
    root: &std::path::Path,
    tokens: &TokenStore,
    plan_value: &Value,
    confirm_token: Option<&str>,
    write_allowed: bool,
) -> Value {
    if !write_allowed {
        return json!({
            "status": "WRITE_GATE_CLOSED",
            "reason": "the server was started without source edits enabled",
        });
    }
    let plan = match read_envelope(plan_value) {
        Ok(plan) => plan,
        Err(error) => {
            return json!({
                "status": error.code,
                "reason": error.reason,
            });
        }
    };
    let _lock = match super::journal::acquire(root, true) {
        Ok(lock) => lock,
        Err(refusal) => return refusal,
    };
    if let Some(refusal) = tokens.consume(confirm_token, &plan, root) {
        return refusal;
    }
    let tree = match worktree(root) {
        Ok(tree) => tree,
        Err(refusal) => return refusal,
    };
    write_plan(root, &tree, &plan)
}

/// `apply_edit_plan`: preview verifies, apply writes.
///
/// An apply may present the confirmation alone. The preview already carried the plan to the
/// agent; making it echo the plan back is paying for the same bytes twice, the second time as
/// completion tokens. The token names exactly one previewed plan, so the server supplies it.
pub(super) fn apply_edit_plan(
    root: &std::path::Path,
    tokens: &TokenStore,
    arguments: &Value,
    write_allowed: bool,
) -> Value {
    let apply = arguments.get("mode").and_then(Value::as_str) == Some("apply");
    let presented = arguments.get("confirm_token").and_then(Value::as_str);
    // Taken before the token is spent. A busy repository can be retried with the same token.
    // A shared lock covers preview, so it does not read a file another process is writing.
    let _lock = match super::journal::acquire(root, write_allowed && apply) {
        Ok(lock) => lock,
        Err(refusal) => return refusal,
    };
    if apply && arguments.get("plan").is_none() {
        if !write_allowed {
            return json!({
                "status": "WRITE_GATE_CLOSED",
                "reason": "the server was started without source edits enabled",
            });
        }
        let plan = match tokens.consume_for_plan(presented, root) {
            Ok(plan) => plan,
            Err(refusal) => return refusal,
        };
        let tree = match worktree(root) {
            Ok(tree) => tree,
            Err(refusal) => return refusal,
        };
        return write_plan(root, &tree, &plan);
    }
    let Some(plan_value) = arguments.get("plan") else {
        return super::invalid_args("apply_edit_plan", &["plan"]);
    };
    let plan = match read_envelope(plan_value) {
        Ok(plan) => plan,
        Err(error) => {
            return json!({
                "status": error.code,
                "reason": error.reason,
            });
        }
    };
    let tree = match worktree(root) {
        Ok(tree) => tree,
        Err(refusal) => return refusal,
    };

    if !apply {
        return preview_answer(root, tokens, &tree, &plan);
    }

    // Gate two is the environment, checked by the host before this runs. Gate three is the token.
    if !write_allowed {
        return json!({
            "status": "WRITE_GATE_CLOSED",
            "reason": "the server was started without source edits enabled",
        });
    }
    if let Some(refusal) = tokens.consume(presented, &plan, root) {
        return refusal;
    }
    write_plan(root, &tree, &plan)
}

/// The preview half of `apply_edit_plan`, including a plan the worktree was never asked to read.
///
/// A plan the worktree accepts is still refused when it would break the syntax of a file that
/// parses today: `PREVIEW_BLOCKED` with `syntaxRegressions`, and no token is issued.
fn preview_answer(root: &Path, tokens: &TokenStore, tree: &Worktree, plan: &EditPlan) -> Value {
    if let Err(refusal) = check_creates(root, plan) {
        return refusal;
    }
    match preview_plan(tree, plan) {
        Ok((files, total_edits)) => {
            let regressions = syntax_regressions(root, plan);
            if !regressions.is_empty() {
                return syntax_refusal("PREVIEW_BLOCKED", &regressions);
            }
            let token = tokens.issue(plan, root);
            json!({
                "status": "PREVIEW_OK",
                "files": files,
                "totalEdits": total_edits,
                "confirmToken": token.value,
                "expiresAt": token.expires_at,
                "next": "call apply_edit_plan again with the same plan, mode=\"apply\", and this \
                         confirm_token. The token is single-use and bound to this exact plan \
                         and repository.",
            })
        }
        Err(PreviewError::Plan(refusal)) => refusal,
        // At preview time a moved tree is not an error state to recover from, it is the
        // answer: this plan cannot be applied, produce a fresh one.
        Err(PreviewError::Tree(error)) if is_stale(&error) => json!({
            "status": "PREVIEW_BLOCKED",
            "reason": format!(
                "the plan does not match the working tree, so nothing can be applied. \
                 Re-run the producing tool for a fresh plan: {error}"
            ),
        }),
        Err(PreviewError::Tree(error)) => failure(&error),
    }
}

/// Writes a plan whose gates have all been passed, retaining the previous contents.
///
/// `weavatrix-worktree` 0.2.1 opens every destination parent during validate, and a rename or
/// create into a directory that does not exist yet fails before the transaction starts. Those
/// parents are created here, after the write gates, and only as real directories under the
/// repository. Their paths are recorded with the undo id so rollback can remove them once they
/// are empty.
///
/// The syntax regression gate runs again here, whatever produced the plan — a supplied plan, a
/// token-stored one, or one a producing tool recomputed — so no write can break a file that
/// parses, even if the tree moved between preview and apply.
fn write_plan(root: &Path, tree: &Worktree, plan: &EditPlan) -> Value {
    let _lock = match super::journal::acquire(root, true) {
        Ok(lock) => lock,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = check_creates(root, plan) {
        return refusal;
    }
    let regressions = syntax_regressions(root, plan);
    if !regressions.is_empty() {
        return syntax_refusal("INVALID_PLAN", &regressions);
    }
    let created = match ensure_destination_parents(root, plan) {
        Ok(created) => created,
        Err(refusal) => return refusal,
    };
    let operations = match as_worktree_plan(plan) {
        Ok(operations) => operations,
        Err(refusal) => {
            super::journal::prune_empty(root, &created);
            return refusal;
        }
    };
    match apply_retained_evicting(root, tree, &operations) {
        Ok(report) => {
            let undo_id = report.undo_id().to_string();
            super::journal::note_apply(root, &undo_id, &created);
            let new_files = creates(plan)
                .unwrap_or_default()
                .into_iter()
                .map(|(path, _)| path.to_owned())
                .collect::<Vec<_>>();
            let mut files = plan
                .files
                .iter()
                .map(|file| file.path.clone())
                .collect::<Vec<_>>();
            files.extend(new_files.iter().cloned());
            let mut answer = json!({
                "status": "APPLIED",
                "transactionId": report.apply().transaction_id(),
                "undoId": undo_id,
                "files": files,
                "totalEdits": plan.files.iter().map(|file| file.edits.len()).sum::<usize>(),
                "next": "the previous contents are retained; rollback_last_apply restores them.",
            });
            if !new_files.is_empty()
                && let Some(object) = answer.as_object_mut()
            {
                object.insert("created".to_owned(), new_files.into());
            }
            answer
        }
        Err(error) => {
            super::journal::prune_empty(root, &created);
            failure(&error)
        }
    }
}

/// Commits with a retained undo, evicting the oldest retained apply while the store is full.
///
/// `weavatrix-worktree` refuses a retained commit once its undo store holds its receipt or byte
/// budget, and it does so at commit time, after a preview already said the plan was fine. Only
/// the newest applies can be rolled back, newest first, so the oldest receipt (by this crate's
/// journal) is discarded to make room. The refusal is raised before any target changes, which is
/// what makes the retry safe; when nothing can be evicted the refusal stands.
fn apply_retained_evicting(
    root: &Path,
    tree: &Worktree,
    operations: &WorktreePlan,
) -> Result<weavatrix_worktree::RetainedApplyReport, WorktreeError> {
    let retention = UndoRetention::default();
    let mut attempts = retention.max_receipts().saturating_add(1);
    loop {
        match tree.apply_plan_retained(operations, retention) {
            Err(error)
                if error.code() == WorktreeErrorCode::UndoStoreFull
                    && attempts > 0
                    && evict_oldest_undo(root, tree) =>
            {
                attempts -= 1;
            }
            other => return other,
        }
    }
}

/// Discards the oldest retained undo that the journal can date. A receipt the journal does not
/// name has no known age, so it is never chosen.
fn evict_oldest_undo(root: &Path, tree: &Worktree) -> bool {
    let Ok(receipts) = tree.undo_receipts() else {
        return false;
    };
    let ids = receipts
        .iter()
        .map(|receipt| receipt.id().to_string())
        .collect::<Vec<_>>();
    let Some(oldest) = super::journal::oldest_undo(root, &ids) else {
        return false;
    };
    let Some(receipt) = receipts
        .iter()
        .find(|receipt| receipt.id().to_string() == oldest)
    else {
        return false;
    };
    if tree.discard_undo(receipt.id()).is_err() {
        return false;
    }
    super::journal::forget_undo(root, &oldest);
    true
}

fn preview_plan(tree: &Worktree, plan: &EditPlan) -> Result<(Vec<Value>, usize), PreviewError> {
    if moves_paths(plan) {
        return preview_moves(tree, plan);
    }
    tree.dry_run(plan)
        .map(|report| {
            (
                report
                    .files()
                    .iter()
                    .map(|file| {
                        json!({
                            "path": file.path(),
                            "status": if file.changed() { "READY" } else { "NO_CHANGE" },
                        })
                    })
                    .collect(),
                report.total_edits(),
            )
        })
        .map_err(PreviewError::Tree)
}

fn preview_moves(tree: &Worktree, plan: &EditPlan) -> Result<(Vec<Value>, usize), PreviewError> {
    let operations = as_worktree_plan(plan).map_err(PreviewError::Plan)?;
    match tree.dry_run_plan(&operations) {
        Ok(report) => Ok(operation_ready(&report)),
        Err(error) if destination_parent_missing(&error, plan) => {
            preview_edits(tree, plan).map_err(PreviewError::Tree)
        }
        Err(error) => Err(PreviewError::Tree(error)),
    }
}

fn operation_ready(report: &WorktreeDryRunReport) -> (Vec<Value>, usize) {
    (
        report
            .files()
            .iter()
            .map(|file| {
                json!({
                    "path": file.destination_path().or_else(|| file.source_path()).unwrap_or(""),
                    "status": "READY",
                })
            })
            .collect(),
        report.total_edits(),
    )
}

/// The destination file is allowed to be absent. A missing parent directory is not, until apply
/// creates it, so preview checks the text edits and reports the destination as ready.
fn preview_edits(tree: &Worktree, plan: &EditPlan) -> Result<(Vec<Value>, usize), WorktreeError> {
    let (mut files, total) = if plan.files.is_empty() {
        (Vec::new(), 0)
    } else {
        let report = tree.dry_run(plan)?;
        let files = report
            .files()
            .iter()
            .map(|file| {
                json!({
                    "path": file.path(),
                    "status": if file.changed() { "READY" } else { "NO_CHANGE" },
                })
            })
            .collect();
        (files, report.total_edits())
    };
    for rename in extension_array(plan, "renames") {
        if let Some(to) = rename.get("to").and_then(Value::as_str) {
            files.push(json!({"path": to, "status": "READY"}));
        }
    }
    for create in extension_array(plan, "creates") {
        if let Some(path) = create.get("path").and_then(Value::as_str) {
            files.push(json!({"path": path, "status": "READY"}));
        }
    }
    Ok((files, total))
}

fn destination_parent_missing(error: &WorktreeError, plan: &EditPlan) -> bool {
    if error.code() != WorktreeErrorCode::PathMissing || error.phase() != TransactionPhase::Validate
    {
        return false;
    }
    let Some(path) = error.path() else {
        return false;
    };
    extension_array(plan, "renames")
        .iter()
        .any(|rename| rename.get("to").and_then(Value::as_str) == Some(path))
        || extension_array(plan, "creates")
            .iter()
            .any(|create| create.get("path").and_then(Value::as_str) == Some(path))
}

/// Every path a rename or create will write that may need a parent directory made.
fn destinations(plan: &EditPlan) -> Result<Vec<(&str, &'static str)>, Value> {
    let mut found = Vec::new();
    for rename in extension_array(plan, "renames") {
        let Some(to) = rename.get("to").and_then(Value::as_str) else {
            return Err(invalid_rename());
        };
        found.push((to, "rename destination"));
    }
    for (path, _) in creates(plan)? {
        found.push((path, "create path"));
    }
    Ok(found)
}

fn ensure_destination_parents(root: &Path, plan: &EditPlan) -> Result<Vec<String>, Value> {
    let mut created = Vec::new();
    for (to, what) in destinations(plan)? {
        let Some(parent) = confined_parent(root, to, what)? else {
            continue;
        };
        reject_linked_ancestor(root, &parent)?;
        created.extend(missing_dirs(root, &parent));
        if let Err(error) = std::fs::create_dir_all(&parent) {
            super::journal::prune_empty(root, &created);
            return Err(json!({
                "status": "INVALID_PLAN",
                "reason": format!("could not create the parent of {to}: {error}"),
            }));
        }
    }
    created.sort();
    created.dedup();
    Ok(created)
}

/// Repository-relative directories under `parent` that do not exist yet, shallowest first.
fn missing_dirs(root: &Path, parent: &Path) -> Vec<String> {
    let Ok(relative) = parent.strip_prefix(root) else {
        return Vec::new();
    };
    let mut created = Vec::new();
    let mut cursor = root.to_path_buf();
    let mut missing = false;
    for component in relative.components() {
        cursor.push(component);
        if !missing && !cursor.exists() {
            missing = true;
        }
        if !missing {
            continue;
        }
        let Ok(created_relative) = cursor.strip_prefix(root) else {
            continue;
        };
        let text = created_relative.to_string_lossy().replace('\\', "/");
        if !text.is_empty() {
            created.push(text);
        }
    }
    created
}

fn confined_parent(root: &Path, to: &str, what: &str) -> Result<Option<PathBuf>, Value> {
    let relative = Path::new(to);
    let escapes = relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        });
    if escapes {
        return Err(json!({
            "status": "INVALID_PLAN",
            "reason": format!("{what} {to} escapes the repository"),
        }));
    }
    Ok(relative.parent().and_then(|parent| {
        if parent.as_os_str().is_empty() {
            None
        } else {
            Some(root.join(parent))
        }
    }))
}

fn reject_linked_ancestor(root: &Path, parent: &Path) -> Result<(), Value> {
    let relative = parent.strip_prefix(root).map_err(|_| {
        json!({
            "status": "INVALID_PLAN",
            "reason": "rename destination parent is outside the repository",
        })
    })?;
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        if cursor.is_symlink() {
            return Err(json!({
                "status": "INVALID_PLAN",
                "reason": format!("{} is a symbolic link", cursor.display()),
            }));
        }
        if !cursor.exists() {
            break;
        }
    }
    Ok(())
}

/// `rollback_last_apply`: restores the most recent retained transaction.
pub(super) fn rollback_last_apply(root: &std::path::Path, write_allowed: bool) -> Value {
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
    let tree = match worktree(root) {
        Ok(tree) => tree,
        Err(refusal) => return refusal,
    };
    let receipts = match tree.undo_receipts() {
        Ok(receipts) => receipts,
        Err(error) => return failure(&error),
    };
    let ids = receipts
        .iter()
        .map(|receipt| receipt.id().as_str().to_owned())
        .collect::<Vec<_>>();
    let Some(latest) = super::journal::latest_undo(root, &ids) else {
        return json!({
            "status": "NO_CHANGE",
            "reason": "no retained apply exists for this repository; there is nothing to roll back",
        });
    };
    let Some(receipt) = receipts
        .iter()
        .find(|receipt| receipt.id().as_str() == latest)
    else {
        return json!({
            "status": "NO_CHANGE",
            "reason": "no retained apply exists for this repository; there is nothing to roll back",
        });
    };
    match tree.rollback_undo(receipt.id()) {
        Ok(report) => {
            let dirs = super::journal::forget_undo(root, receipt.id().as_str());
            super::journal::prune_empty(root, &dirs);
            json!({
                "status": "ROLLED_BACK",
                "restored": report.restored_paths(),
                "rollbackTransactionId": report.rollback_transaction_id(),
                "next": "run verified_change phase=verify if the refactor is being retried.",
            })
        }
        Err(error) => {
            let text = error.to_string();
            json!({
                "status": "ROLLBACK_INCOMPLETE",
                "reason": format!(
                    "the retained contents are kept and the rollback can be retried: {text}"
                ),
            })
        }
    }
}
