//! What one `rollback_last_apply` does after a crash.
//!
//! An apply killed mid-commit is rolled back by recovery when the next write runs. When that
//! write was `rollback_last_apply`, it then went on and rolled back the completed apply before
//! it too: one call undid two applies (verifier, crash lens p3, also by real kills). And a
//! rollback killed after the worktree consumed the receipt, before the apply was forgotten,
//! left the apply in the order and the directories made for it behind for good (p4).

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
    let root = std::env::temp_dir().join(format!("wvxr-after-{}-{name}", std::process::id()));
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

fn plan(files: &Value, extra: &Value) -> Value {
    let mut plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": files,
    });
    if let (Some(object), Some(extra)) = (plan.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    plan
}

fn edit(path: &str, text: &str, before: &str, after: &str) -> Value {
    let (line, column) = text
        .lines()
        .enumerate()
        .find_map(|(index, line)| line.find(before).map(|column| (index + 1, column)))
        .expect("before text present");
    json!({"path": path, "sha256": sha(text), "edits": [{
        "startLine": line, "startChar": column, "endLine": line,
        "endChar": column + before.len(), "before": before, "after": after,
        "provenance": "EXACT_LSP",
    }]})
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
    let engine = Weavatrix::open(root).expect("opens");
    RefactorSession::new(true)
        .call(engine.state(), "rollback_last_apply", &json!({}))
        .expect("declared tool")
}

fn journal(root: &Path) -> PathBuf {
    root.join(".weavatrix/worktree/active-v3.jsonl")
}

/// Appends one checksummed v3 record, exactly as weavatrix-worktree's journal writer would.
fn append_record(root: &Path, record: &str) {
    use std::io::Write as _;
    let path = journal(root);
    let text = fs::read_to_string(&path).expect("journal");
    let seq = text.lines().count() as u64;
    let schema = "weavatrix.worktree-journal.v3";
    let mut bytes = schema.as_bytes().to_vec();
    bytes.extend_from_slice(&seq.to_le_bytes());
    bytes.extend_from_slice(record.as_bytes());
    let checksum = Sha256Hash::compute(&bytes).to_string();
    let line = format!(
        "{{\"schema\":\"{schema}\",\"seq\":{seq},\"record\":{record},\"checksum\":\"{checksum}\"}}\n"
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append")
        .write_all(line.as_bytes())
        .expect("write");
}

/// Leaves an apply of `operation` changing `path` (`before` to `after`) killed mid-commit: its
/// commit intent journalled and its first file already replaced.
fn interrupted_mid_commit(root: &Path, operation: &str, path: &str, before: &str, after: &str) {
    let text = read(root, path);
    let column = u32::try_from(text.find(before).expect("before")).expect("column");
    let width = u32::try_from(before.len()).expect("width");
    let tree = Worktree::open(root).expect("worktree");
    let prepared = tree
        .prepare_plan(&WorktreePlan::new(
            operation,
            vec![WorktreeOperation::Modify(FileEdit::new(
                path,
                sha(&text),
                vec![TextEdit::replace(
                    TextRange::new(Position::new(1, column), Position::new(1, column + width)),
                    before,
                    after,
                    "EXACT_LSP",
                )],
            ))],
        ))
        .expect("prepared");
    let transaction = prepared.transaction_id().to_owned();
    drop(prepared);
    drop(tree);
    append_record(root, r#"{"type":"commit_intent","index":0}"#);
    let parent = Path::new(path).parent().expect("parent");
    fs::rename(
        root.join(parent)
            .join(format!(".weavatrix-{transaction}-0000.stage")),
        root.join(path),
    )
    .expect("install stage");
    assert!(read(root, path).contains(after));
}

#[test]
fn a_rollback_that_recovers_an_interrupted_apply_undoes_only_that_apply() {
    let root = repository("one-call-one-apply");
    let older = apply(
        &root,
        &plan(
            &json!([edit("src/other.rs", OTHER, "    2", "    3")]),
            &json!({}),
        ),
    );
    interrupted_mid_commit(&root, "hand_edit", "src/token.rs", "5 * 60", "9 * 60");

    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        rolled.get("restoredBy").and_then(Value::as_str),
        Some("recovery"),
        "{rolled:?}"
    );
    assert_eq!(
        rolled.pointer("/recovered/action").and_then(Value::as_str),
        Some("ROLLED_BACK")
    );
    assert_eq!(
        read(&root, "src/token.rs"),
        TOKEN,
        "the interrupted apply is undone"
    );
    assert!(
        read(&root, "src/other.rs").contains("    3"),
        "the completed apply before it was not rolled back in the same call: {rolled:?}"
    );

    let next = rollback(&root);
    assert_eq!(status(&next), "ROLLED_BACK", "{next:?}");
    assert_eq!(
        next.get("undoId").and_then(Value::as_str),
        Some(older.as_str())
    );
    assert_eq!(read(&root, "src/other.rs"), OTHER);
}

/// An interrupted rollback by content is named as one, and the next rollback finishes it.
#[test]
fn an_interrupted_rollback_by_content_is_named_as_one_and_finished() {
    let root = repository("content-interrupted");
    apply(
        &root,
        &plan(
            &json!([edit("src/other.rs", OTHER, "    2", "    3")]),
            &json!({}),
        ),
    );
    let newer = apply(
        &root,
        &plan(
            &json!([edit("src/token.rs", TOKEN, "5 * 60", "6 * 60")]),
            &json!({}),
        ),
    );
    let target = root.join("src/token.rs");
    let copy = target.with_extension("tmp-save");
    fs::copy(&target, &copy).expect("copy");
    fs::rename(&copy, &target).expect("atomic save");
    interrupted_mid_commit(
        &root,
        "rollback_last_apply (hand_edit)",
        "src/token.rs",
        "6 * 60",
        "5 * 60",
    );

    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        rolled.get("undoId").and_then(Value::as_str),
        Some(newer.as_str())
    );
    let summary = rolled
        .pointer("/recovered/summary")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(summary.contains("rollback by content"), "{rolled:?}");
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
    assert!(read(&root, "src/other.rs").contains("    3"));
}

/// The worktree's exact rollback consumed the receipt and the process died before the apply was
/// forgotten: the next rollback forgets it and removes the directories made for it.
#[test]
fn an_apply_whose_receipt_is_gone_leaves_the_order_and_its_directories() {
    let root = repository("consumed");
    let undo = apply(
        &root,
        &plan(
            &json!([]),
            &json!({"renames": [{"from": "src/other.rs", "to": "moved/deep/other.rs", "sha256": sha(OTHER)}]}),
        ),
    );
    let tree = Worktree::open(&root).expect("worktree");
    let receipts = tree.undo_receipts().expect("receipts");
    let receipt = receipts
        .iter()
        .find(|receipt| receipt.id().as_str() == undo)
        .expect("receipt");
    tree.rollback_undo(receipt.id()).expect("exact rollback");
    drop(tree);
    assert!(root.join("moved/deep").exists());

    let next = rollback(&root);
    assert_eq!(status(&next), "NO_CHANGE", "{next:?}");
    assert!(!root.join("moved").exists(), "the directories made for it");
    let order = read(&root, ".weavatrix/refactor-journal.json");
    assert!(!order.contains(&undo), "{order}");
    assert!(!root.join(".weavatrix/refactor-ledger").join(&undo).exists());
}
