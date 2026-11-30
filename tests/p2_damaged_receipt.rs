//! A damaged undo receipt: named, with the one step that unblocks it.
//!
//! weavatrix-worktree reports a receipt it cannot read as needing recovery. With no journal
//! left there is nothing to recover, yet previews said an interrupted transaction was pending
//! (and issued a token whose apply then failed), and rollback answered without a manual step:
//! the repository was stuck until `.weavatrix` was edited by hand (verifier, rollback lens).
//! A receipt left empty by a process stopped while writing it — the interrupted transaction's
//! own, transitional receipt — made recovery fail with a step blaming a source file that already
//! held its content (crash lens).

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_refactor_plan::{Position, TextEdit, TextRange};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;
use weavatrix_worktree::{FileEdit, Sha256Hash, Worktree, WorktreeOperation, WorktreePlan};

const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";
const COMBO: &str = "pub fn first() -> u32 {\n    1\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-receipt-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    for (path, text) in [
        ("src/token.rs", TOKEN),
        ("src/other.rs", OTHER),
        ("src/combo.rs", COMBO),
    ] {
        fs::write(root.join(path), text).expect("fixture");
    }
    root
}

fn sha(text: &str) -> String {
    Sha256Hash::compute(text.as_bytes()).to_string()
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("readable")
}

fn edit_plan(path: &str, text: &str, before: &str, after: &str) -> Value {
    let (line, column) = text
        .lines()
        .enumerate()
        .find_map(|(index, line)| line.find(before).map(|column| (index + 1, column)))
        .expect("before text present");
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [{"path": path, "sha256": sha(text), "edits": [{
            "startLine": line, "startChar": column, "endLine": line,
            "endChar": column + before.len(), "before": before, "after": after,
            "provenance": "EXACT_LSP",
        }]}],
    })
}

struct Session {
    refactor: RefactorSession,
    state: weavatrix_rust::RepositoryState,
}

impl Session {
    fn open(root: &Path) -> Self {
        let engine = Weavatrix::open(root).expect("opens");
        Self {
            refactor: RefactorSession::new(true),
            state: engine.state().clone(),
        }
    }

    fn call(&self, tool: &str, arguments: &Value) -> Value {
        self.refactor
            .call(&self.state, tool, arguments)
            .expect("declared tool")
    }

    fn preview(&self, plan: &Value) -> Value {
        self.call("apply_edit_plan", &json!({"plan": plan}))
    }

    fn apply_token(&self, token: &str) -> Value {
        self.call(
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
    }

    fn apply(&self, plan: &Value) -> Value {
        let preview = self.preview(plan);
        let token = preview
            .get("confirmToken")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.apply_token(&token)
    }
}

fn rollback(root: &Path) -> Value {
    Session::open(root).call("rollback_last_apply", &json!({}))
}

fn undo_id(answer: &Value) -> String {
    answer
        .get("undoId")
        .and_then(Value::as_str)
        .expect("undo id")
        .to_owned()
}

/// Moves `relative` out of the repository, as the manual step says.
fn move_out(root: &Path, relative: &str) {
    let kept = root.with_file_name(format!(
        "{}-kept-{}",
        root.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("repo"),
        relative.replace(['/', '\\', '*'], "_")
    ));
    let _ = fs::remove_file(&kept);
    fs::rename(root.join(relative), kept).expect("moved out");
}

fn backups(root: &Path, undo: &str) -> Vec<String> {
    fs::read_dir(root.join(".weavatrix/worktree"))
        .expect("store")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&format!(".weavatrix-{undo}-")))
        .map(|name| format!(".weavatrix/worktree/{name}"))
        .collect()
}

#[test]
fn a_damaged_receipt_is_named_never_called_a_pending_transaction_and_its_step_unblocks() {
    let root = repository("damaged");
    let session = Session::open(&root);
    let older = session.apply(&edit_plan("src/other.rs", OTHER, "    2", "    3"));
    assert_eq!(status(&older), "APPLIED", "{older:?}");
    let newer = session.apply(&edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
    assert_eq!(status(&newer), "APPLIED", "{newer:?}");
    let (older, newer) = (undo_id(&older), undo_id(&newer));
    let receipt = format!(".weavatrix/worktree/undo-{newer}.json");
    let text = fs::read(root.join(&receipt)).expect("receipt");
    fs::write(root.join(&receipt), &text[..text.len() / 2]).expect("damaged");

    let refused = rollback(&root);
    assert_eq!(status(&refused), "ROLLBACK_INCOMPLETE", "{refused:?}");
    assert_eq!(refused.get("files"), Some(&json!([receipt])), "{refused:?}");
    let step = refused
        .get("manualStep")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(step.contains(&receipt), "{refused:?}");

    let previewed =
        Session::open(&root).preview(&edit_plan("src/combo.rs", COMBO, "first", "second"));
    assert_eq!(status(&previewed), "PREVIEW_BLOCKED", "{previewed:?}");
    assert!(previewed.get("confirmToken").is_none());
    assert!(previewed.get("pendingRecovery").is_none(), "{previewed:?}");
    assert!(
        !blazingly_json::to_string(&previewed)
            .unwrap_or_default()
            .contains("INTERRUPTED_TRANSACTION_PENDING"),
        "{previewed:?}"
    );
    assert!(previewed.get("manualStep").is_some(), "{previewed:?}");

    // Following the step: that receipt and its backups out; only that apply's undo goes.
    move_out(&root, &receipt);
    for backup in backups(&root, &newer) {
        move_out(&root, &backup);
    }
    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(undo_id(&rolled), older);
    assert_eq!(read(&root, "src/other.rs"), OTHER);
    assert!(
        read(&root, "src/token.rs").contains("6 * 60"),
        "it stays applied"
    );
    let applied = Session::open(&root).apply(&edit_plan("src/combo.rs", COMBO, "first", "second"));
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

/// The kill point inside weavatrix-worktree's retained commit: the transaction's own receipt was
/// created and the process stopped before it was written. The step names that receipt, and once
/// it is moved aside the confirmation issued before is still good.
#[test]
fn an_empty_transitional_receipt_names_itself_and_the_confirmation_survives() {
    let root = repository("transitional");
    let tree = Worktree::open(&root).expect("worktree");
    let prepared = tree
        .prepare_plan(&WorktreePlan::new(
            "hand_edit",
            vec![WorktreeOperation::Modify(FileEdit::new(
                "src/token.rs",
                sha(TOKEN),
                vec![TextEdit::replace(
                    TextRange::new(Position::new(1, 21), Position::new(1, 27)),
                    "5 * 60",
                    "9 * 60",
                    "EXACT_LSP",
                )],
            ))],
        ))
        .expect("prepared");
    let transaction = prepared.transaction_id().to_owned();
    drop(prepared);
    drop(tree);
    let receipt = format!(".weavatrix/worktree/undo-{transaction}.json");
    fs::write(root.join(&receipt), b"").expect("created, never written");

    let session = Session::open(&root);
    let preview = session.preview(&edit_plan("src/combo.rs", COMBO, "first", "second"));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert!(preview.get("pendingRecovery").is_some(), "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let stopped = session.apply_token(&token);
    assert_eq!(status(&stopped), "ROLLBACK_INCOMPLETE", "{stopped:?}");
    let step = stopped
        .get("manualStep")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(step.contains(&receipt), "{stopped:?}");
    assert!(!step.contains("changed by something else"), "{stopped:?}");

    move_out(&root, &receipt);
    let applied = session.apply_token(&token);
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        read(&root, "src/token.rs"),
        TOKEN,
        "the interrupted edit never landed"
    );
    assert!(read(&root, "src/combo.rs").contains("second"));
}
