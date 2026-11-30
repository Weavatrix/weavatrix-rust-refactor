//! An apply whose files already hold their content from before it.
//!
//! A rollback by content restores the files in one weavatrix-worktree transaction and only then
//! drops the stale receipt. A kill between the two left the receipt with every file already
//! restored; each later `rollback_last_apply` listed every path as "content changed" and refused,
//! so every older apply was unreachable for good (verifier, crash lens; 4 of 4 real kills). The
//! same held for a newest apply undone by hand (git checkout). Such an apply is now recognised as
//! undone: its undo is dropped, nothing is written, and the next rollback reaches the one before.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_refactor_plan::{Position, TextEdit, TextRange};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;
use weavatrix_worktree::{FileEdit, Sha256Hash, Worktree, WorktreeOperation, WorktreePlan};

const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-undone-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/token.rs"), TOKEN).expect("fixture");
    fs::write(root.join("src/other.rs"), OTHER).expect("fixture");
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

fn locate(text: &str, before: &str) -> (u32, u32) {
    text.lines()
        .enumerate()
        .find_map(|(index, line)| {
            line.find(before).map(|column| {
                (
                    u32::try_from(index + 1).expect("line"),
                    u32::try_from(column).expect("column"),
                )
            })
        })
        .expect("before text present")
}

fn edit_plan(path: &str, text: &str, before: &str, after: &str) -> Value {
    let (line, column) = locate(text, before);
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [{"path": path, "sha256": sha(text), "edits": [{
            "startLine": line, "startChar": column, "endLine": line,
            "endChar": column as usize + before.len(), "before": before, "after": after,
            "provenance": "EXACT_LSP",
        }]}],
    })
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    RefactorSession::new(true)
        .call(engine.state(), tool, arguments)
        .expect("declared tool")
}

fn apply(root: &Path, plan: &Value) -> String {
    let engine = Weavatrix::open(root).expect("opens");
    let session = RefactorSession::new(true);
    let preview = session
        .call(engine.state(), "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token");
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    applied
        .get("undoId")
        .and_then(Value::as_str)
        .expect("undo id")
        .to_owned()
}

fn rollback(root: &Path) -> Value {
    call(root, "rollback_last_apply", &json!({}))
}

fn undo_id(answer: &Value) -> &str {
    answer
        .get("undoId")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// What an editor's atomic save does: a copy beside the file moved over it.
fn atomic_save(root: &Path, path: &str) {
    let target = root.join(path);
    let copy = target.with_extension("tmp-save");
    fs::copy(&target, &copy).expect("copy");
    fs::rename(&copy, &target).expect("move over");
}

/// The kill point: `rollback_last_apply`'s restore by content committed (the worktree transaction
/// that writes the before bytes back), and the process died before the receipt was dropped.
#[test]
fn a_rollback_killed_after_its_content_restore_is_finished_by_the_next_call() {
    let root = repository("killed-restore");
    let older = apply(&root, &edit_plan("src/other.rs", OTHER, "    2", "    3"));
    let newer = apply(&root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
    atomic_save(&root, "src/token.rs");
    let after = read(&root, "src/token.rs");
    let (line, column) = locate(&after, "6 * 60");
    let tree = Worktree::open(&root).expect("worktree");
    tree.apply_plan(&WorktreePlan::new(
        "rollback_last_apply (hand_edit)",
        vec![WorktreeOperation::Modify(FileEdit::new(
            "src/token.rs",
            sha(&after),
            vec![TextEdit::replace(
                TextRange::new(Position::new(line, column), Position::new(line, column + 6)),
                "6 * 60",
                "5 * 60",
                "EXTRACTED",
            )],
        ))],
    ))
    .expect("the restore committed");
    drop(tree);
    assert_eq!(read(&root, "src/token.rs"), TOKEN);

    let finished = rollback(&root);
    assert_eq!(status(&finished), "ROLLED_BACK", "{finished:?}");
    assert_eq!(undo_id(&finished), newer, "{finished:?}");
    assert_eq!(
        finished.get("restoredBy").and_then(Value::as_str),
        Some("already")
    );
    assert_eq!(finished.get("restored"), Some(&json!(0)));
    assert_eq!(read(&root, "src/token.rs"), TOKEN, "nothing was written");
    assert!(
        read(&root, "src/other.rs").contains("    3"),
        "finishing the interrupted rollback undid nothing else"
    );

    let next = rollback(&root);
    assert_eq!(status(&next), "ROLLED_BACK", "{next:?}");
    assert_eq!(undo_id(&next), older);
    assert_eq!(read(&root, "src/other.rs"), OTHER);
    assert_eq!(status(&rollback(&root)), "NO_CHANGE");
}

/// The newest apply undone by hand: the older apply stays reachable.
#[test]
fn a_newest_apply_undone_by_hand_does_not_strand_the_older_ones() {
    let root = repository("by-hand");
    let older = apply(&root, &edit_plan("src/other.rs", OTHER, "    2", "    20"));
    let newer = apply(&root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
    fs::write(root.join("src/token.rs"), TOKEN).expect("undone by hand");

    let first = rollback(&root);
    assert_eq!(status(&first), "ROLLED_BACK", "{first:?}");
    assert_eq!(undo_id(&first), newer);
    assert_eq!(
        first.get("alreadyRestored"),
        Some(&json!(["src/token.rs"])),
        "{first:?}"
    );
    let second = rollback(&root);
    assert_eq!(status(&second), "ROLLED_BACK", "{second:?}");
    assert_eq!(undo_id(&second), older);
    assert_eq!(read(&root, "src/other.rs"), OTHER);
}

/// Half undone by hand is not undone: the refusal still lists the path that holds neither state.
#[test]
fn an_apply_only_partly_back_at_its_before_state_is_still_refused() {
    let root = repository("partly");
    apply(
        &root,
        &json!({
            "schemaVersion": "weavatrix.edit-plan.v1",
            "operation": "hand_edit",
            "files": [
                edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60")["files"][0].clone(),
                edit_plan("src/other.rs", OTHER, "    2", "    3")["files"][0].clone(),
            ],
        }),
    );
    fs::write(root.join("src/token.rs"), TOKEN).expect("undone by hand");
    let refused = rollback(&root);
    assert_eq!(status(&refused), "ROLLBACK_INCOMPLETE", "{refused:?}");
    assert!(
        read(&root, "src/other.rs").contains("    3"),
        "nothing restored"
    );
}
