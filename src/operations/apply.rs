//! The write path: preview, apply, roll back.
//!
//! The transaction itself belongs to `weavatrix-worktree` — journal, atomic replacement, crash
//! recovery and undo are its job, and reimplementing any of that here would be a second, weaker
//! copy of a thing that already works. What this module owns is the contract: which statuses an
//! agent sees, and the rule that a preview is the only way to get permission to write.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use super::apply_failure::describe;
use super::apply_notes::PlanNotes;
use super::syntax_gate::CheckKind;
use crate::envelope::read_envelope;
use crate::token::TokenStore;
use blazingly_json::{Value, json};
use weavatrix_refactor_plan::{ApplyLimits, EditPlan, apply_edits_with_limits};
use weavatrix_worktree::{
    CreateFile, DeleteFile, OperationKind, RenameFile, TransactionPhase, UndoRetention, Worktree,
    WorktreeApplyReport, WorktreeDryRunReport, WorktreeError, WorktreeErrorCode, WorktreeLimits,
    WorktreeOperation, WorktreePlan,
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
    for (index, rename) in renames.iter().enumerate() {
        let (Some(from), Some(to), Some(hash)) = (
            rename.get("from").and_then(Value::as_str),
            rename.get("to").and_then(Value::as_str),
            rename.get("sha256").and_then(Value::as_str),
        ) else {
            return Err(invalid_rename(index, rename));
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
    for (index, delete) in deletes.iter().enumerate() {
        let (Some(path), Some(hash)) = (
            delete.get("path").and_then(Value::as_str),
            delete.get("sha256").and_then(Value::as_str),
        ) else {
            return Err(invalid_delete(index, delete));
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

/// The fields of a path entry that are absent or not strings, by name.
fn missing_fields(entry: &Value, fields: &[&str]) -> String {
    let missing = fields
        .iter()
        .filter(|field| entry.get(**field).and_then(Value::as_str).is_none())
        .copied()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        fields.join(", ")
    } else {
        missing.join(" and ")
    }
}

fn invalid_rename(index: usize, entry: &Value) -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": format!(
            "renames[{index}] is missing {}: a rename entry needs from, to, and sha256 as strings",
            missing_fields(entry, &["from", "to", "sha256"])
        ),
    })
}

fn invalid_delete(index: usize, entry: &Value) -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": format!(
            "deletes[{index}] is missing {}: a delete entry needs path and sha256 as strings",
            missing_fields(entry, &["path", "sha256"])
        ),
    })
}

fn invalid_create(index: usize, entry: &Value) -> Value {
    let missing = missing_fields(entry, &["path", "content"]);
    json!({
        "status": "INVALID_PLAN",
        "reason": if entry.get("path").and_then(Value::as_str) == Some("") {
            format!("creates[{index}] has an empty path")
        } else {
            format!(
                "creates[{index}] is missing {missing}: a create entry needs path and content as \
                 strings"
            )
        },
    })
}

/// The plan's `creates` entries as `(path, content)`, refusing a malformed one.
fn creates(plan: &EditPlan) -> Result<Vec<(&str, &str)>, Value> {
    extension_array(plan, "creates")
        .iter()
        .enumerate()
        .map(|(index, create)| {
            match (
                create.get("path").and_then(Value::as_str),
                create.get("content").and_then(Value::as_str),
            ) {
                (Some(path), Some(content)) if !path.is_empty() => Ok((path, content)),
                _ => Err(invalid_create(index, create)),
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

/// What the syntax gate found over every file a plan writes.
#[derive(Default)]
struct SyntaxReview {
    /// Files the plan would leave broken although they passed a check before, as
    /// `(path, message)`.
    regressions: Vec<(String, String)>,
    /// One `{path, gate, reason?}` per written file: which check judged it.
    gates: Vec<Value>,
    /// Files only the lexical check judged.
    lexical: Vec<String>,
    /// Files no check judged.
    unchecked: Vec<String>,
}

impl SyntaxReview {
    fn add(&mut self, path: &str, examination: super::syntax_gate::Examination) {
        let mut gate = json!({"path": path, "gate": examination.gate.label()});
        if let (Some(reason), Some(object)) = (&examination.reason, gate.as_object_mut()) {
            object.insert("reason".to_owned(), reason.as_str().into());
        }
        self.gates.push(gate);
        match examination.gate {
            CheckKind::Parsed => {}
            CheckKind::Lexical => self.lexical.push(path.to_owned()),
            CheckKind::None => self.unchecked.push(path.to_owned()),
        }
        if let Some(message) = examination.regression {
            self.regressions.push((path.to_owned(), message));
        }
    }

    /// One warning naming the files only the lexical check judged, one naming the files no
    /// check judged. An answer never implies a parse that did not happen.
    fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if !self.lexical.is_empty() {
            warnings.push(format!(
                "only the lexical syntax check ran on {}: literals, brackets and statement shape \
                 were checked, the result was not parsed. Build or test before relying on it.",
                listed(&self.lexical)
            ));
        }
        if !self.unchecked.is_empty() {
            warnings.push(format!(
                "no syntax check judged {}; syntaxGate says why",
                listed(&self.unchecked)
            ));
        }
        warnings
    }
}

/// Up to ten paths, then a count of the rest.
fn listed(paths: &[String]) -> String {
    const SHOWN: usize = 10;
    let mut text = paths
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > SHOWN {
        use std::fmt::Write as _;
        let _ = write!(text, " and {} more", paths.len() - SHOWN);
    }
    text
}

/// Files the plan would leave syntactically broken although they pass their check today, as
/// `(path, message)`.
fn syntax_regressions(root: &Path, plan: &EditPlan) -> Vec<(String, String)> {
    syntax_review(root, plan).regressions
}

/// The syntax gate over every file the plan writes.
///
/// Each modified file's resulting text is computed exactly as the worktree will write it — the
/// same applier, v1 coordinates (1-based lines, 0-based UTF-16 characters, a byte-order mark
/// counting as one) — and examined with [`super::syntax_gate::examine`]. A renamed file is
/// checked under its destination path (one moved without edits too, since its language may
/// change with its extension), a created file on its content alone, and a deleted file not at
/// all. A file that cannot be read or whose edits do not apply is left to the worktree, which
/// refuses it on its own.
fn syntax_review(root: &Path, plan: &EditPlan) -> SyntaxReview {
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
    let mut review = SyntaxReview::default();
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
        review.add(
            checked,
            super::syntax_gate::examine(checked, Some(&before), &applied.text),
        );
    }
    for (from, to) in destinations {
        let edited = plan.files.iter().any(|file| file.path == from);
        if edited || confined_parent(root, from, "").is_err() {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(root.join(from)) {
            review.add(to, super::syntax_gate::examine(to, Some(&text), &text));
        }
    }
    for (path, content) in creates(plan).unwrap_or_default() {
        review.add(path, super::syntax_gate::examine(path, None, content));
    }
    review
}

/// The `PREVIEW_BLOCKED` refusal for a plan that would break a file that passes its syntax
/// check today, or `None` when it breaks none.
///
/// For a producing tool that previews and issues its own confirmation (rather than going
/// through `apply_edit_plan`): call it after the worktree dry run passes and before issuing a
/// token. The refusal carries `syntaxRegressions: [{path, message}]`. `None` is not a proof the
/// result parses — only that no check that ran saw it break; see `syntax_gate::check_kind`.
/// The plan is judged with its line endings as apply will write them. A plan that names tool
/// state (`.git`, `.weavatrix`) is refused first, as `INVALID_PLAN` naming the path.
pub(super) fn syntax_preview_refusal(root: &Path, plan: &EditPlan) -> Option<Value> {
    if let Err(refusal) = super::apply_paths::reserved(plan) {
        return Some(refusal);
    }
    let (normalized, _) = super::apply_eol::normalize(root, plan);
    let regressions = syntax_regressions(root, &normalized);
    (!regressions.is_empty()).then(|| syntax_refusal("PREVIEW_BLOCKED", &regressions))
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
            "the plan would break {} file(s) that pass their syntax check today (syntaxGate \
             names the check), so nothing can be applied: {listed}. The producing tool's plan \
             is wrong; do not apply it by hand.",
            regressions.len()
        ),
        "syntaxRegressions": regressions
            .iter()
            .map(|(path, message)| json!({"path": path, "message": message}))
            .collect::<Vec<_>>(),
    })
}

enum PreviewError {
    /// The worktree refused; `true` when it ran the plan in its operation form.
    Tree(WorktreeError, bool),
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

pub(super) fn worktree(root: &std::path::Path) -> Result<Worktree, Value> {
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
pub(super) fn failure(error: &WorktreeError) -> Value {
    json!({"status": failure_status(error), "reason": error.to_string()})
}

/// `REPO_BUSY` is kept for a lock another process really holds. An interrupted transaction is
/// recovered before this is reached; one still unresolved after that is `ROLLBACK_INCOMPLETE`.
fn failure_status(error: &WorktreeError) -> &'static str {
    use WorktreeErrorCode as Code;
    match error.code() {
        Code::SourceHashMismatch | Code::ConcurrentModification => "STALE",
        Code::RootBusy => "REPO_BUSY",
        Code::RecoveryRequired | Code::RollbackFailed | Code::JournalCorrupt => {
            "ROLLBACK_INCOMPLETE"
        }
        _ if error.recovery_required() => "ROLLBACK_INCOMPLETE",
        _ => "INVALID_PLAN",
    }
}

/// [`failure`] for a plan: the reason names the file, the edit and the cause in words, and the
/// refusal carries them as fields. `moves` says the plan ran in its operation form.
fn plan_failure(error: &WorktreeError, plan: &EditPlan, moves: bool) -> Value {
    let described = describe(error, plan, moves);
    let mut answer = json!({
        "status": failure_status(error),
        "reason": format!("{}. Nothing was written.", described.reason),
        "detail": error.to_string(),
    });
    described.attach(&mut answer);
    answer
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
    let tree = match worktree(root) {
        Ok(tree) => tree,
        Err(refusal) => return refusal,
    };
    // An interrupted transaction is recovered before the token is spent, so a recovery that
    // stops leaves the confirmation usable once the cause is gone.
    let recovered = match super::apply_recovery::before_write(root, &tree) {
        Ok(recovery) => recovery.map(|recovery| recovery.value),
        Err(refusal) => return refusal,
    };
    // The recomputed plan carries no notes; what the preview said it left open rides beside
    // the token the producing tool issued.
    let previewed = tokens.notes(confirm_token);
    if let Some(mut refusal) = tokens.consume(confirm_token, &plan, root) {
        super::apply_recovery::attach(&mut refusal, recovered.as_ref());
        return refusal;
    }
    let notes = if previewed.is_null() {
        PlanNotes::read(plan_value)
    } else {
        PlanNotes::read(&previewed)
    };
    write_plan(root, &tree, &plan, &notes, recovered.as_ref())
}

/// Writes a plan a producing tool recomputed and whose confirmation it has already consumed,
/// through the same writer as every other apply: the syntax gate (`syntaxGate` and its
/// warnings), line endings, a retained undo, and the notes the previewed plan carried
/// (`previewed`, as stored beside its token). `tree` is the worktree the caller opened, and
/// `recovered` what recovering an interrupted transaction did before the confirmation was spent;
/// the answer repeats it.
pub(super) fn write_confirmed(
    root: &Path,
    tree: &Worktree,
    plan: &EditPlan,
    previewed: &Value,
    recovered: Option<&Value>,
) -> Value {
    write_plan(root, tree, plan, &PlanNotes::read(previewed), recovered)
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
        let tree = match worktree(root) {
            Ok(tree) => tree,
            Err(refusal) => return refusal,
        };
        let recovered = match super::apply_recovery::before_write(root, &tree) {
            Ok(recovery) => recovery.map(|recovery| recovery.value),
            Err(refusal) => return refusal,
        };
        let (plan, notes) = match tokens.consume_for_plan_with_notes(presented, root) {
            Ok(issued) => issued,
            Err(mut refusal) => {
                super::apply_recovery::attach(&mut refusal, recovered.as_ref());
                return refusal;
            }
        };
        return write_plan(
            root,
            &tree,
            &plan,
            &PlanNotes::read(&notes),
            recovered.as_ref(),
        );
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
        return preview_answer(
            root,
            tokens,
            &tree,
            &plan,
            (&PlanNotes::read(plan_value), PlanNotes::carried(plan_value)),
        );
    }

    // Gate two is the environment, checked by the host before this runs. Gate three is the token.
    if !write_allowed {
        return json!({
            "status": "WRITE_GATE_CLOSED",
            "reason": "the server was started without source edits enabled",
        });
    }
    let recovered = match super::apply_recovery::before_write(root, &tree) {
        Ok(recovery) => recovery.map(|recovery| recovery.value),
        Err(refusal) => return refusal,
    };
    // What the preview said the plan left open is the authority; the notes ride beside the
    // token because they are not part of what it fingerprints.
    let previewed = tokens.notes(presented);
    if let Some(mut refusal) = tokens.consume(presented, &plan, root) {
        super::apply_recovery::attach(&mut refusal, recovered.as_ref());
        return refusal;
    }
    let notes = if previewed.is_null() {
        PlanNotes::read(plan_value)
    } else {
        PlanNotes::read(&previewed)
    };
    write_plan(root, &tree, &plan, &notes, recovered.as_ref())
}

/// The preview half of `apply_edit_plan`, including a plan the worktree was never asked to read.
///
/// A plan the worktree accepts is still refused when it would break the syntax of a file that
/// parses today: `PREVIEW_BLOCKED` with `syntaxRegressions`, and no token is issued. The plan is
/// previewed as apply will write it, with inserted line breaks in each file's own line ending.
/// `notes` is what the plan said it left open, read and as carried beside the token.
///
/// An interrupted transaction is never reported as a busy repository: the preview holds only
/// the shared lock and does not recover it, so it says it is pending (`pendingRecovery`, and the
/// `INTERRUPTED_TRANSACTION_PENDING` warning) and that the next write recovers it.
///
/// The undo store is read too: a plan that can never keep an undo is `PREVIEW_BLOCKED` with the
/// numbers, and one that will push the oldest retained applies out says which, before apply.
fn preview_answer(
    root: &Path,
    tokens: &TokenStore,
    tree: &Worktree,
    plan: &EditPlan,
    notes: (&PlanNotes, Value),
) -> Value {
    let (capacity, pending) = store_outlook(root, tree, plan);
    let mut answer = preview_checked(root, tokens, tree, plan, notes, capacity.as_ref());
    if pending {
        record_pending(root, &mut answer);
    }
    answer
}

/// What a preview reads from the undo store before it issues a confirmation: the capacity
/// outlook of `plan` when the store is clear, and whether an interrupted transaction is pending
/// (the store cannot be read then, so there is no outlook).
///
/// Every tool that issues a confirmation reads it — `apply_edit_plan`, `rename_symbol`,
/// `rename_related_symbols` — so none of them hands out a token for a plan that can never keep
/// an undo, and none of them is silent about a pending recovery.
pub(super) fn store_outlook(
    root: &Path,
    tree: &Worktree,
    plan: &EditPlan,
) -> (Option<super::apply_capacity::Outlook>, bool) {
    match super::apply_recovery::probe(root, tree) {
        super::apply_recovery::Probe::Clear => (capacity_outlook(root, tree, plan), false),
        super::apply_recovery::Probe::Pending => (None, true),
        super::apply_recovery::Probe::Damaged(refusal) => (
            Some(super::apply_capacity::Outlook::damaged(refusal)),
            false,
        ),
        super::apply_recovery::Probe::Unreadable(_) => (None, false),
    }
}

/// Adds to a preview that an interrupted transaction is pending: `pendingRecovery` names it and
/// the `INTERRUPTED_TRANSACTION_PENDING` warning says the next write recovers it. A preview holds
/// only the shared lock and does not recover; it never calls the repository busy for this.
pub(super) fn record_pending(root: &Path, answer: &mut Value) {
    let note = super::apply_recovery::pending_note(root);
    push_warning(
        answer,
        "INTERRUPTED_TRANSACTION_PENDING: an interrupted transaction is pending; the next \
         apply_edit_plan apply, planner apply or rollback_last_apply recovers it first \
         (pendingRecovery names it)",
    );
    if let Some(object) = answer.as_object_mut() {
        object.insert("pendingRecovery".to_owned(), note);
    }
}

/// Appends one warning to an answer's `warnings`, creating the list when it has none.
pub(super) fn push_warning(answer: &mut Value, warning: &str) {
    let Some(object) = answer.as_object_mut() else {
        return;
    };
    match object.get_mut("warnings").and_then(Value::as_array_mut) {
        Some(warnings) => warnings.push(warning.into()),
        None => {
            object.insert("warnings".to_owned(), json!([warning]));
        }
    }
}

/// What committing `plan` would do to the undo store; `None` when the store cannot be read or
/// the plan has no operation form (its own refusal comes first).
pub(super) fn capacity_outlook(
    root: &Path,
    tree: &Worktree,
    plan: &EditPlan,
) -> Option<super::apply_capacity::Outlook> {
    let operations = as_worktree_plan(plan).ok()?;
    let bytes = super::apply_capacity::plan_bytes(root, &operations);
    super::apply_capacity::outlook(root, tree, bytes).ok()
}

/// The members a planner's preview carries when the undo store refuses its plan: why, the
/// numbers when there are any, and the one way out when the refusal has one.
pub(super) fn planner_store_refusal(refusal: &Value) -> Value {
    let mut blocked = json!({
        "previewed": false,
        "previewBlocked": refusal.get("reason").cloned().unwrap_or_default(),
    });
    if let Some(object) = blocked.as_object_mut() {
        for key in ["undoCapacity", "manualStep"] {
            if let Some(value) = refusal.get(key) {
                object.insert(key.to_owned(), value.clone());
            }
        }
    }
    blocked
}

/// Adds the eviction a passing preview foretells: `undoEviction` and its warning.
pub(super) fn record_eviction(
    answer: &mut Value,
    capacity: Option<&super::apply_capacity::Outlook>,
) {
    let Some((note, warning)) = capacity.and_then(super::apply_capacity::Outlook::eviction_note)
    else {
        return;
    };
    if let Some(object) = answer.as_object_mut() {
        object.insert("undoEviction".to_owned(), note);
    }
    push_warning(answer, &warning);
}

/// [`preview_answer`] for a repository with no transaction pending, or with one it reports.
fn preview_checked(
    root: &Path,
    tokens: &TokenStore,
    tree: &Worktree,
    plan: &EditPlan,
    notes: (&PlanNotes, Value),
    capacity: Option<&super::apply_capacity::Outlook>,
) -> Value {
    let (notes, carried) = notes;
    if let Err(refusal) = super::apply_paths::reserved(plan)
        .and_then(|()| check_creates(root, plan))
        .and_then(|()| super::apply_paths::case_variants(root, plan, "PREVIEW_BLOCKED"))
    {
        return refusal;
    }
    let (normalized, converted) = super::apply_eol::normalize(root, plan);
    let (files, total_edits, directories) = match preview_plan(root, tree, &normalized) {
        Ok(previewed) => previewed,
        Err(error) => return preview_refusal(error, &normalized),
    };
    let review = syntax_review(root, &normalized);
    if !review.regressions.is_empty() {
        let mut refusal = syntax_refusal("PREVIEW_BLOCKED", &review.regressions);
        refusal["syntaxGate"] = Value::Array(review.gates);
        return refusal;
    }
    if let Some(refusal) = capacity.and_then(|outlook| outlook.refusal("PREVIEW_BLOCKED")) {
        return refusal;
    }
    let token = tokens.issue_with_notes(plan, root, carried);
    let next = "call apply_edit_plan again with mode=\"apply\" and this confirm_token (the plan \
                may be sent again or left out). The token is single-use and bound to this exact \
                plan and repository.";
    let mut answer = json!({
        "status": "PREVIEW_OK",
        "files": files,
        "totalEdits": total_edits,
        "confirmToken": token.value,
        "expiresAt": token.expires_at,
        "next": notes.preview_next(next),
    });
    if !directories.is_empty() {
        answer["createsDirectories"] = directories.into();
    }
    record_findings(&mut answer, review, &converted, notes);
    record_eviction(&mut answer, capacity);
    answer
}

/// The refusal for a plan the preview could not pass.
fn preview_refusal(error: PreviewError, plan: &EditPlan) -> Value {
    match error {
        PreviewError::Plan(refusal) => refusal,
        // At preview time a moved tree is not an error state to recover from, it is the
        // answer: this plan cannot be applied, produce a fresh one.
        PreviewError::Tree(error, moves) if is_stale(&error) => {
            let described = describe(&error, plan, moves);
            let mut answer = json!({
                "status": "PREVIEW_BLOCKED",
                "reason": format!(
                    "the plan does not match the working tree, so nothing can be applied: {}. \
                     Re-run the producing tool for a fresh plan.",
                    described.reason
                ),
                "detail": error.to_string(),
            });
            described.attach(&mut answer);
            answer
        }
        PreviewError::Tree(error, moves) => plan_failure(&error, plan, moves),
    }
}

/// Adds what the applier found to an answer — `syntaxGate`, `lineEndings` — and repeats the
/// plan's notes, the applier's own warnings after the plan's.
fn record_findings(
    answer: &mut Value,
    review: SyntaxReview,
    converted: &[super::apply_eol::Converted],
    notes: &PlanNotes,
) {
    let mut own = review.warnings();
    let (line_endings, eol_warnings) = super::apply_eol::report(converted);
    own.extend(eol_warnings);
    if let Some(object) = answer.as_object_mut() {
        object.insert("syntaxGate".to_owned(), Value::Array(review.gates));
        if !line_endings.is_empty() {
            object.insert("lineEndings".to_owned(), Value::Array(line_endings));
        }
    }
    notes.record(answer, own);
}

/// Writes a plan whose gates have all been passed, retaining the previous contents.
///
/// `weavatrix-worktree` 0.2.1 opens every destination parent during validate, and a rename or
/// create into a directory that does not exist yet fails before the transaction starts. Those
/// parents are created here, after the write gates and after the checks the worktree cannot make
/// yet, and only as real directories under the repository. Their paths are recorded with the
/// undo id so rollback can remove them once they are empty.
///
/// The syntax regression gate runs again here, whatever produced the plan — a supplied plan, a
/// token-stored one, or one a producing tool recomputed — so no write can break a file that
/// parses, even if the tree moved between preview and apply. Inserted line breaks are written in
/// each file's own line ending.
///
/// `recovered` is what recovering an interrupted transaction did before the confirmation was
/// spent; the answer repeats it, whatever it says.
fn write_plan(
    root: &Path,
    tree: &Worktree,
    plan: &EditPlan,
    notes: &PlanNotes,
    recovered: Option<&Value>,
) -> Value {
    let mut answer = write_checked(root, tree, plan, notes, recovered);
    if answer.get("recovered").is_none() {
        super::apply_recovery::attach(&mut answer, recovered);
    }
    answer
}

/// [`write_plan`] without the report of an earlier recovery.
fn write_checked(
    root: &Path,
    tree: &Worktree,
    plan: &EditPlan,
    notes: &PlanNotes,
    earlier: Option<&Value>,
) -> Value {
    let _lock = match super::journal::acquire(root, true) {
        Ok(lock) => lock,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = super::apply_paths::reserved(plan)
        .and_then(|()| check_creates(root, plan))
        .and_then(|()| super::apply_paths::case_variants(root, plan, "STALE"))
    {
        return refusal;
    }
    let (plan, converted) = super::apply_eol::normalize(root, plan);
    if !super::apply_paths::planned_directories(root, &plan).is_empty()
        && let Err(refusal) = super::apply_paths::check(root, &plan, "STALE")
    {
        return refusal;
    }
    let review = syntax_review(root, &plan);
    if !review.regressions.is_empty() {
        return syntax_refusal("INVALID_PLAN", &review.regressions);
    }
    let created = match ensure_destination_parents(root, &plan) {
        Ok(created) => created,
        Err(refusal) => return refusal,
    };
    let operations = match as_worktree_plan(&plan) {
        Ok(operations) => operations,
        Err(refusal) => {
            super::journal::prune_empty(root, &created);
            return refusal;
        }
    };
    match commit_retained(root, tree, &operations, &created) {
        Ok(committed) => {
            let mut answer = applied_answer(&plan, &committed.report, &created, notes);
            record_findings(&mut answer, review, &converted, notes);
            committed.record(&mut answer, earlier);
            answer
        }
        Err(failure) => {
            super::journal::prune_empty(root, &created);
            failure.answer(|error| plan_failure(error, &plan, true), earlier)
        }
    }
}

/// A retained commit, and what had to happen for it.
pub(super) struct Committed {
    pub(super) report: weavatrix_worktree::RetainedApplyReport,
    /// What recovering an interrupted transaction did during the commit.
    recovered: Option<Value>,
    /// Retained applies evicted to make room, oldest first: `{undoId, operation}`.
    evicted: Vec<Value>,
}

impl Committed {
    /// Adds to an `APPLIED` answer what happened around the commit: `recovered` (this commit's
    /// recovery and an `earlier` one) and `evicted`, with a warning naming the applies that can
    /// no longer be rolled back.
    pub(super) fn record(&self, answer: &mut Value, earlier: Option<&Value>) {
        attach_recoveries(answer, earlier, self.recovered.as_ref());
        record_evicted(answer, &self.evicted);
    }
}

/// Adds `evicted` and the `UNDO_EVICTED` warning to an answer — an `APPLIED` one, or a failure
/// whose commit failed after room was made: the undo of those applies is gone either way, and a
/// failure that says only "Nothing was written" must not hide it.
fn record_evicted(answer: &mut Value, evicted: &[Value]) {
    if evicted.is_empty() {
        return;
    }
    let named = evicted
        .iter()
        .filter_map(|entry| entry.get("undoId").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(", ");
    let applied = answer.get("status").and_then(Value::as_str) == Some("APPLIED");
    if let Some(object) = answer.as_object_mut() {
        object.insert("evicted".to_owned(), Value::Array(evicted.to_vec()));
        if !applied && let Some(reason) = object.get("reason").and_then(Value::as_str) {
            let reason = format!(
                "{reason} The source files are unchanged, but to make room in the full undo \
                 store the undo of {} older apply(es) was discarded first (evicted).",
                evicted.len()
            );
            object.insert("reason".to_owned(), reason.into());
        }
    }
    push_warning(
        answer,
        &format!(
            "UNDO_EVICTED: the undo store was full, so the undo of the {} oldest retained \
             apply(es) was discarded to make room: {named}. They stay applied; \
             rollback_last_apply can no longer undo them.",
            evicted.len()
        ),
    );
}

/// How a retained commit failed before the apply order was recorded, with what was evicted
/// for it first.
enum RetainFailure {
    Tree(Box<WorktreeError>, Vec<Value>),
    /// The plan cannot keep an undo, or a file it replaces is held open elsewhere.
    Refused(Value, Vec<Value>),
}

/// A retained commit that did not happen.
pub(super) enum CommitFailure {
    /// weavatrix-worktree refused, after any recovery it asked for (`Option`) ran; the
    /// retained applies evicted for it first.
    Tree(Box<WorktreeError>, Option<Value>, Vec<Value>),
    /// A complete refusal: a recovery that stopped, or no room; the applies evicted first.
    Refused(Value, Vec<Value>),
}

impl CommitFailure {
    /// The refusal, `describe` turning a worktree failure into its answer.
    pub(super) fn answer(
        self,
        describe: impl FnOnce(&WorktreeError) -> Value,
        earlier: Option<&Value>,
    ) -> Value {
        match self {
            Self::Tree(error, recovered, evicted) => {
                let mut answer = describe(error.as_ref());
                attach_recoveries(&mut answer, earlier, recovered.as_ref());
                record_evicted(&mut answer, &evicted);
                answer
            }
            Self::Refused(mut refusal, evicted) => {
                attach_recoveries(&mut refusal, earlier, None);
                record_evicted(&mut refusal, &evicted);
                refusal
            }
        }
    }
}

/// `recovered`: one recovery as an object, two (one before the confirmation was spent, one
/// during the commit) as a list.
fn attach_recoveries(answer: &mut Value, earlier: Option<&Value>, during: Option<&Value>) {
    let value = match (earlier, during) {
        (Some(earlier), Some(during)) => json!([earlier, during]),
        (Some(one), None) | (None, Some(one)) => one.clone(),
        (None, None) => return,
    };
    if let Some(object) = answer.as_object_mut() {
        object.insert("recovered".to_owned(), value);
    }
}

/// Commits `operations` keeping an undo receipt, and records the apply's place in the order.
///
/// Every writer goes through here. When weavatrix-worktree says an interrupted transaction must
/// be recovered, it is recovered under the exclusive repository lock the caller holds; a
/// journal that was pending before this commit began is followed by the commit once more, while
/// one this commit left (a failure it could not roll back itself) is recovered and the failure
/// reported. `dirs` are the directories made for the plan's destinations.
///
/// # Errors
///
/// [`CommitFailure`]: the worktree's refusal, or a recovery that stopped.
pub(super) fn commit_retained(
    root: &Path,
    tree: &Worktree,
    operations: &WorktreePlan,
    dirs: &[String],
) -> Result<Committed, CommitFailure> {
    let (result, recovered) = match retain(root, tree, operations, dirs) {
        Err(RetainFailure::Tree(error, evicted))
            if super::apply_recovery::needs_recovery(&error) =>
        {
            match super::apply_recovery::recover(root, tree) {
                Err(refusal) => return Err(CommitFailure::Refused(refusal, evicted)),
                Ok(recovery) => {
                    let recovered = recovery.map(|recovery| recovery.value);
                    if error.phase() == TransactionPhase::Lock && evicted.is_empty() {
                        (retain(root, tree, operations, dirs), recovered)
                    } else {
                        (Err(RetainFailure::Tree(error, evicted)), recovered)
                    }
                }
            }
        }
        other => (other, None),
    };
    match result {
        Ok((report, evicted)) => {
            // Recorded before the commit; repeated so the order is right whatever happened
            // to the file between (it rewrites nothing that is already there).
            super::journal::note_apply(root, report.undo_id().as_str(), dirs);
            Ok(Committed {
                report,
                recovered,
                evicted,
            })
        }
        Err(RetainFailure::Tree(error, evicted)) => {
            Err(CommitFailure::Tree(error, recovered, evicted))
        }
        Err(RetainFailure::Refused(mut refusal, evicted)) => {
            super::apply_recovery::attach(&mut refusal, recovered.as_ref());
            Err(CommitFailure::Refused(refusal, evicted))
        }
    }
}

/// Commits with a retained undo, evicting the oldest retained applies when the store is full.
///
/// weavatrix-worktree refuses a retained commit once its undo store holds its receipt or byte
/// budget, at commit time and before any target changes, which is what makes a retry safe.
/// Before anything is evicted for it, [`super::apply_capacity::make_room`] checks that no file
/// the plan replaces is held open elsewhere (the commit would fail after history was evicted),
/// drops receipts whose changes were already undone, and decides whether the plan can keep an
/// undo at all: one larger than the whole store, or one that does not fit even with every
/// evictable apply gone, is refused and evicts nothing. Otherwise the applies it names go,
/// oldest first, then one more at a time should its estimate fall short. A receipt the worktree
/// refuses to discard is skipped (and remembered), never retried in a loop; when none is left
/// the answer says so, with the one way out.
fn retain(
    root: &Path,
    tree: &Worktree,
    operations: &WorktreePlan,
    dirs: &[String],
) -> Result<(weavatrix_worktree::RetainedApplyReport, Vec<Value>), RetainFailure> {
    let retention = UndoRetention::default();
    let mut evicted = Vec::new();
    let mut tried = BTreeSet::new();
    let mut planned = false;
    let mut attempts = super::apply_capacity::limits().0.saturating_add(1);
    loop {
        let error = match commit_recorded(root, tree, operations, dirs, retention) {
            Ok(report) => return Ok((report, evicted)),
            Err(error) => error,
        };
        if error.code() != WorktreeErrorCode::UndoStoreFull || attempts == 0 {
            return Err(RetainFailure::Tree(Box::new(error), evicted));
        }
        attempts -= 1;
        if !planned {
            planned = true;
            if let Err(refusal) =
                super::apply_capacity::make_room(root, tree, operations, &mut evicted, &mut tried)
            {
                return Err(RetainFailure::Refused(refusal, evicted));
            }
            continue;
        }
        let Some(entry) = super::apply_capacity::evict_next(root, tree, &mut tried) else {
            let refusal = super::apply_capacity::no_room(root, tree, operations);
            return Err(RetainFailure::Refused(refusal, evicted));
        };
        evicted.push(entry);
    }
}

/// Prepares `operations`, records the apply's place in the order and its content ledger under
/// the transaction's id — which is the undo id the retained commit will carry — and returns the
/// prepared transaction for the commit.
///
/// Everything this crate keeps about an apply is written before the commit, so a process
/// killed at any point after the commit leaves the order and the ledger in place; nothing is
/// decided later from the apply-order file alone. A commit that does not happen drops them
/// again: [`commit_recorded`] when it fails cleanly, recovery's reconcile when it was
/// interrupted.
fn begin_recorded(
    root: &Path,
    tree: &Worktree,
    operations: &WorktreePlan,
    dirs: &[String],
) -> Result<weavatrix_worktree::PreparedWorktreeTransaction, WorktreeError> {
    let prepared = tree.prepare_plan(operations)?;
    let undo = prepared.transaction_id().to_owned();
    // The bytes each path holds now, under the worktree's lock: the apply replaces them.
    let capture = super::apply_ledger::capture(root, operations);
    super::apply_ledger::record(
        root,
        &undo,
        prepared.preview().operation(),
        prepared.preview().files(),
        capture,
        dirs,
    );
    super::journal::note_apply(root, &undo, dirs);
    Ok(prepared)
}

/// One retained commit with its bookkeeping written first ([`begin_recorded`]).
fn commit_recorded(
    root: &Path,
    tree: &Worktree,
    operations: &WorktreePlan,
    dirs: &[String],
    retention: UndoRetention,
) -> Result<weavatrix_worktree::RetainedApplyReport, WorktreeError> {
    let prepared = begin_recorded(root, tree, operations, dirs)?;
    let undo = prepared.transaction_id().to_owned();
    prepared.commit_retained(retention).inspect_err(|error| {
        // A refusal that needs no recovery left no receipt: the apply never happened. Its
        // directories are the caller's to remove.
        if !super::apply_recovery::needs_recovery(error) {
            super::journal::forget_undo(root, &undo);
        }
    })
}

/// The `APPLIED` answer: what was written, how to undo it, and the directories made for it.
fn applied_answer(
    plan: &EditPlan,
    report: &weavatrix_worktree::RetainedApplyReport,
    created_directories: &[String],
    notes: &PlanNotes,
) -> Value {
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
    let restore = "the previous contents are retained; rollback_last_apply restores them.";
    let mut answer = json!({
        "status": "APPLIED",
        "transactionId": report.apply().transaction_id(),
        "undoId": report.undo_id().to_string(),
        "files": files,
        "totalEdits": plan.files.iter().map(|file| file.edits.len()).sum::<usize>(),
        "next": notes.applied_next(restore),
    });
    if let Some(object) = answer.as_object_mut() {
        if !new_files.is_empty() {
            object.insert("created".to_owned(), new_files.into());
        }
        if !created_directories.is_empty() {
            object.insert(
                "createdDirectories".to_owned(),
                created_directories.to_vec().into(),
            );
        }
    }
    record_path_changes(&mut answer, report.apply());
    answer
}

/// Names what a transaction did to paths, read from the worktree's own report rather than the
/// plan: `renamed` (`{from, to}`), `created` and `deleted`, and one `pathChanges` sentence.
///
/// A plan that only moves, creates or deletes files has no text edits to count; without these an
/// `APPLIED` for it said "0 edits" and nothing about which file went where.
pub(super) fn record_path_changes(answer: &mut Value, report: &WorktreeApplyReport) {
    let mut renamed = Vec::new();
    let mut created = Vec::new();
    let mut deleted = Vec::new();
    let mut sentence = Vec::new();
    for change in report.files() {
        match (
            change.kind(),
            change.source_path(),
            change.destination_path(),
        ) {
            (OperationKind::Rename, Some(from), Some(to)) => {
                renamed.push(json!({"from": from, "to": to}));
                sentence.push(format!("renamed {from} -> {to}"));
            }
            (OperationKind::Create, _, Some(path)) => {
                created.push(Value::from(path));
                sentence.push(format!("created {path}"));
            }
            (OperationKind::Delete, Some(path), _) => {
                deleted.push(Value::from(path));
                sentence.push(format!("deleted {path}"));
            }
            _ => {}
        }
    }
    let Some(object) = answer.as_object_mut() else {
        return;
    };
    for (key, list) in [
        ("renamed", renamed),
        ("created", created),
        ("deleted", deleted),
    ] {
        if !list.is_empty() {
            object.insert(key.to_owned(), Value::Array(list));
        }
    }
    if !sentence.is_empty() {
        object.insert("pathChanges".to_owned(), sentence.join("; ").into());
    }
}

/// What a passing preview reports: the files, the edit count, and the directories apply will
/// create.
type Previewed = (Vec<Value>, usize, Vec<String>);

fn preview_plan(root: &Path, tree: &Worktree, plan: &EditPlan) -> Result<Previewed, PreviewError> {
    if moves_paths(plan) {
        return preview_moves(root, tree, plan);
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
                Vec::new(),
            )
        })
        .map_err(|error| PreviewError::Tree(error, false))
}

/// A plan that moves, deletes or creates paths. When a destination's directory does not exist
/// yet the worktree cannot dry-run the plan at all, so the checks it would have made — source
/// and delete hashes, existence, the destination chain — are made by
/// [`super::apply_paths::check`], the worktree's own source rules by [`probe_sources`], and the
/// text edits are dry-run on their own.
fn preview_moves(root: &Path, tree: &Worktree, plan: &EditPlan) -> Result<Previewed, PreviewError> {
    let operations = as_worktree_plan(plan).map_err(PreviewError::Plan)?;
    match tree.dry_run_plan(&operations) {
        Ok(report) => {
            let (files, total) = operation_ready(&report);
            Ok((files, total, Vec::new()))
        }
        Err(error) if destination_parent_missing(&error, plan) => {
            super::apply_paths::check(root, plan, "PREVIEW_BLOCKED").map_err(PreviewError::Plan)?;
            probe_sources(root, tree, plan)?;
            let (files, total) =
                preview_edits(tree, plan).map_err(|error| PreviewError::Tree(error, false))?;
            Ok((
                files,
                total,
                super::apply_paths::planned_directories(root, plan),
            ))
        }
        Err(error) => Err(PreviewError::Tree(error, true)),
    }
}

/// Dry-runs the plan with each destination in a new directory standing in an existing one, so
/// the worktree checks every source — read-only, hard-linked, its filesystem, its hash — as it
/// will at apply. A preview that passed must not be followed by an apply that fails on a source.
/// A refusal that names a stand-in is about the stand-in, not the plan: the planned
/// destinations were checked by [`super::apply_paths::check`].
fn probe_sources(root: &Path, tree: &Worktree, plan: &EditPlan) -> Result<(), PreviewError> {
    let Some((probe, stand_ins)) = super::apply_paths::rerooted(root, plan) else {
        return Ok(());
    };
    let operations = as_worktree_plan(&probe).map_err(PreviewError::Plan)?;
    match tree.dry_run_plan(&operations) {
        Err(error)
            if !error
                .path()
                .is_some_and(|path| stand_ins.contains_key(path)) =>
        {
            Err(PreviewError::Tree(error, true))
        }
        _ => Ok(()),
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
    for (index, rename) in extension_array(plan, "renames").iter().enumerate() {
        let Some(to) = rename.get("to").and_then(Value::as_str) else {
            return Err(invalid_rename(index, rename));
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

#[cfg(test)]
mod tests {
    use super::{begin_recorded, commit_retained};
    use blazingly_json::Value;
    use std::path::Path;
    use weavatrix_refactor_plan::{Position, TextEdit, TextRange};
    use weavatrix_worktree::{
        FileEdit, RenameFile, Sha256Hash, UndoRetention, Worktree, WorktreeOperation, WorktreePlan,
    };

    const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
    const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";

    fn sha(text: &str) -> String {
        Sha256Hash::compute(text.as_bytes()).to_string()
    }

    fn read(root: &Path, path: &str) -> String {
        std::fs::read_to_string(root.join(path)).expect("readable")
    }

    /// Replaces `before` with `after` on the first line of `path` holding it.
    fn modify(root: &Path, path: &str, before: &str, after: &str) -> WorktreePlan {
        let text = read(root, path);
        let (line, column) = text
            .lines()
            .enumerate()
            .find_map(|(index, line)| line.find(before).map(|column| (index, column)))
            .expect("before text present");
        let line = u32::try_from(line + 1).expect("line");
        let start = u32::try_from(column).expect("column");
        let end = start + u32::try_from(before.len()).expect("width");
        WorktreePlan::new(
            "hand_edit",
            vec![WorktreeOperation::Modify(FileEdit::new(
                path,
                sha(&text),
                vec![TextEdit::replace(
                    TextRange::new(Position::new(line, start), Position::new(line, end)),
                    before,
                    after,
                    "EXACT_LSP",
                )],
            ))],
        )
    }

    fn committed(root: &Path, tree: &Worktree, plan: &WorktreePlan) -> String {
        match commit_retained(root, tree, plan, &[]) {
            Ok(committed) => committed.report.undo_id().as_str().to_owned(),
            Err(failure) => panic!(
                "the apply commits: {:?}",
                failure.answer(super::failure, None)
            ),
        }
    }

    fn rollback(root: &Path) -> Value {
        super::super::apply_rollback::rollback_last_apply(root, true)
    }

    fn field<'value>(answer: &'value Value, key: &str) -> &'value str {
        answer.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    /// The kill point right after weavatrix-worktree's retained commit returned: everything this
    /// crate keeps about the apply was written before the commit, so the newest apply is still
    /// the first rolled back — on the same file (where undoing the older one first could never
    /// succeed) and on another.
    #[test]
    fn a_kill_right_after_the_retained_commit_leaves_the_newest_apply_first_in_line() {
        for same_file in [true, false] {
            let root = crate::test_support::fixture_repository(
                "kill-after-commit",
                &[("src/token.rs", TOKEN), ("src/other.rs", OTHER)],
            );
            let tree = Worktree::open(&root).expect("worktree");
            let older_path = if same_file {
                "src/token.rs"
            } else {
                "src/other.rs"
            };
            let (before, after) = if same_file {
                ("5 * 60", "6 * 60")
            } else {
                ("    2", "    3")
            };
            let older = committed(&root, &tree, &modify(&root, older_path, before, after));
            let newer_plan = if same_file {
                modify(&root, "src/token.rs", "6 * 60", "7 * 60")
            } else {
                modify(&root, "src/token.rs", "5 * 60", "7 * 60")
            };
            let prepared = begin_recorded(&root, &tree, &newer_plan, &[]).expect("prepared");
            let newer = prepared
                .commit_retained(UndoRetention::default())
                .expect("committed")
                .undo_id()
                .as_str()
                .to_owned();
            // The process dies here: nothing after the commit runs.
            drop(tree);

            let first = rollback(&root);
            assert_eq!(field(&first, "status"), "ROLLED_BACK", "{first:?}");
            assert_eq!(field(&first, "undoId"), newer, "{first:?}");
            let second = rollback(&root);
            assert_eq!(field(&second, "status"), "ROLLED_BACK", "{second:?}");
            assert_eq!(field(&second, "undoId"), older, "{second:?}");
            assert_eq!(read(&root, "src/token.rs"), TOKEN);
            assert_eq!(read(&root, "src/other.rs"), OTHER);
        }
    }

    /// The kill point after the bookkeeping and before the commit: recovery discards the staging
    /// and its reconcile forgets the apply that never happened, its ledger and the directory made
    /// for it; the completed apply before it is the one rolled back.
    #[test]
    fn a_kill_before_the_commit_leaves_no_trace_of_the_apply_after_recovery() {
        let root = crate::test_support::fixture_repository(
            "kill-before-commit",
            &[("src/token.rs", TOKEN), ("src/other.rs", OTHER)],
        );
        let tree = Worktree::open(&root).expect("worktree");
        let older = committed(
            &root,
            &tree,
            &modify(&root, "src/token.rs", "5 * 60", "6 * 60"),
        );
        std::fs::create_dir_all(root.join("moved/deep")).expect("made for the rename");
        let dirs = ["moved".to_owned(), "moved/deep".to_owned()];
        let rename = WorktreePlan::new(
            "move_file",
            vec![WorktreeOperation::Rename(RenameFile::new(
                "src/other.rs",
                "moved/deep/other.rs",
                sha(OTHER),
            ))],
        );
        let prepared = begin_recorded(&root, &tree, &rename, &dirs).expect("prepared");
        let abandoned = prepared.transaction_id().to_owned();
        // The process dies here, before the commit.
        drop(prepared);
        drop(tree);

        let rolled = rollback(&root);
        assert_eq!(field(&rolled, "status"), "ROLLED_BACK", "{rolled:?}");
        assert_eq!(field(&rolled, "undoId"), older, "{rolled:?}");
        assert_eq!(read(&root, "src/token.rs"), TOKEN);
        assert_eq!(read(&root, "src/other.rs"), OTHER);
        assert!(!root.join("moved").exists(), "the directory made for it");
        assert!(super::super::journal::ledger(&root, &abandoned).is_none());
        assert!(
            !super::super::journal::recorded_undos(&root).contains(&abandoned),
            "the apply that never happened is not in the order"
        );
    }
}
