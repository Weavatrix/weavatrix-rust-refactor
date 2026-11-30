//! Rolling back by content when only a file's identity changed, and naming every drifted path
//! when content changed.
//!
//! weavatrix-worktree's rollback refuses (`UNDO_CONFLICT`) once a path is no longer the very
//! file it wrote. An editor's atomic save keeps every byte and changes the identity; so does a
//! later apply and rollback of the same file. The receipt was then stuck for good, and every
//! older one behind it; and a refusal named only the first drifted file.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const COMBO: &str = "pub fn first() -> u32 {\n    1\n}\n";
const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-content-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, text) in [
        ("fixtures/combo.rs", COMBO),
        ("src/token.rs", TOKEN),
        ("src/other.rs", OTHER),
    ] {
        let target = root.join(path);
        fs::create_dir_all(target.parent().expect("parent")).expect("directory");
        fs::write(target, text).expect("fixture");
    }
    root
}

fn sha(text: &str) -> String {
    weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string()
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

fn plan(files: &[Value], extra: &Value) -> Value {
    let mut plan = json!({"schemaVersion": "weavatrix.edit-plan.v1", "operation": "hand_edit", "files": files});
    if let (Some(object), Some(extra)) = (plan.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    plan
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    RefactorSession::new(true)
        .call(engine.state(), tool, arguments)
        .expect("declared tool")
}

fn apply(root: &Path, plan: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    let session = RefactorSession::new(true);
    let preview = session
        .call(engine.state(), "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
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
}

fn rollback(root: &Path) -> Value {
    call(root, "rollback_last_apply", &json!({}))
}

/// What an editor's atomic save does: write a copy beside the file and move it over the
/// original. Every byte is the same; the file is not.
fn atomic_save(root: &Path, path: &str) {
    let target = root.join(path);
    let copy = target.with_extension("tmp-save");
    fs::copy(&target, &copy).expect("copy");
    fs::rename(&copy, &target).expect("move over");
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn drifts(value: &Value) -> Vec<(String, String)> {
    value
        .get("drifted")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some((
                        entry.get("path")?.as_str()?.to_owned(),
                        entry.get("drift")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_byte_identical_replace_is_rolled_back_by_content_and_older_applies_stay_reachable() {
    let root = repository("atomic");
    apply(
        &root,
        &plan(&[edit("src/other.rs", OTHER, "2", "3")], &json!({})),
    );
    apply(
        &root,
        &plan(
            &[edit("src/token.rs", TOKEN, "5 * 60", "6 * 60")],
            &json!({}),
        ),
    );
    atomic_save(&root, "src/token.rs");

    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        rolled.get("restoredBy").and_then(Value::as_str),
        Some("content")
    );
    assert_eq!(strings(&rolled, "identityChanged"), vec!["src/token.rs"]);
    assert_eq!(strings(&rolled, "restoredByContent"), vec!["src/token.rs"]);
    assert_eq!(read(&root, "src/token.rs"), TOKEN);

    let older = rollback(&root);
    assert_eq!(
        status(&older),
        "ROLLED_BACK",
        "the older receipt is reachable: {older:?}"
    );
    assert_eq!(read(&root, "src/other.rs"), OTHER);
    let nothing = rollback(&root);
    assert_eq!(status(&nothing), "NO_CHANGE", "{nothing:?}");
    assert!(
        fs::read_dir(root.join(".weavatrix/refactor-ledger"))
            .map(Iterator::count)
            .unwrap_or(0)
            == 0,
        "every ledger is dropped with its receipt"
    );
}

#[test]
fn a_later_apply_and_rollback_of_the_same_file_no_longer_strands_the_older_apply() {
    let root = repository("stack");
    apply(
        &root,
        &plan(
            &[edit("src/token.rs", TOKEN, "5 * 60", "6 * 60")],
            &json!({}),
        ),
    );
    let once = read(&root, "src/token.rs");
    apply(
        &root,
        &plan(
            &[edit("src/token.rs", &once, "6 * 60", "7 * 60")],
            &json!({}),
        ),
    );

    let newer = rollback(&root);
    assert_eq!(status(&newer), "ROLLED_BACK", "{newer:?}");
    assert_eq!(read(&root, "src/token.rs"), once);
    let older = rollback(&root);
    assert_eq!(status(&older), "ROLLED_BACK", "{older:?}");
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
}

#[test]
fn renames_creates_and_deletes_are_restored_by_content_in_one_transaction() {
    let root = repository("paths");
    let applied = apply(
        &root,
        &plan(
            &[
                edit("fixtures/combo.rs", COMBO, "first", "first_x"),
                edit("src/token.rs", TOKEN, "5 * 60", "8 * 60"),
            ],
            &json!({
                "renames": [{"from": "fixtures/combo.rs", "to": "moved/deep/combo.rs", "sha256": sha(COMBO)}],
                "deletes": [{"path": "src/other.rs", "sha256": sha(OTHER)}],
                "creates": [{"path": "src/fresh.rs", "content": "pub fn fresh() {}\n"}],
            }),
        ),
    );
    assert!(
        read(&root, "moved/deep/combo.rs").contains("first_x"),
        "{applied:?}"
    );
    atomic_save(&root, "moved/deep/combo.rs");
    atomic_save(&root, "src/token.rs");

    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        rolled.get("restoredBy").and_then(Value::as_str),
        Some("content")
    );
    assert_eq!(read(&root, "fixtures/combo.rs"), COMBO);
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
    assert_eq!(read(&root, "src/other.rs"), OTHER);
    assert!(!root.join("src/fresh.rs").exists());
    assert!(
        !root.join("moved").exists(),
        "the directories the apply made are removed"
    );
}

#[test]
fn every_diverged_path_is_named_with_how_and_nothing_is_restored() {
    let root = repository("drift");
    apply(
        &root,
        &plan(
            &[
                edit("fixtures/combo.rs", COMBO, "first", "first_x"),
                edit("src/token.rs", TOKEN, "5 * 60", "9 * 60"),
            ],
            &json!({
                "deletes": [{"path": "src/other.rs", "sha256": sha(OTHER)}],
                "creates": [{"path": "src/fresh.rs", "content": "pub fn fresh() {}\n"}],
            }),
        ),
    );
    for path in ["fixtures/combo.rs", "src/token.rs"] {
        let mut text = read(&root, path);
        text.push_str("// later\n");
        fs::write(root.join(path), text).expect("drift");
    }
    fs::remove_file(root.join("src/fresh.rs")).expect("remove");
    fs::write(root.join("src/other.rs"), "pub fn back() {}\n").expect("recreate");

    let refused = rollback(&root);
    assert_eq!(status(&refused), "ROLLBACK_INCOMPLETE", "{refused:?}");
    let mut drifted = drifts(&refused);
    drifted.sort();
    assert_eq!(
        drifted,
        vec![
            ("fixtures/combo.rs".to_owned(), "content changed".to_owned()),
            ("src/fresh.rs".to_owned(), "missing".to_owned()),
            ("src/other.rs".to_owned(), "now present".to_owned()),
            ("src/token.rs".to_owned(), "content changed".to_owned()),
        ],
        "{refused:?}"
    );
    let reason = refused.get("reason").and_then(Value::as_str).unwrap_or("");
    assert!(
        reason.contains("call rollback_last_apply again"),
        "{reason}"
    );
    assert!(
        read(&root, "src/token.rs").ends_with("// later\n"),
        "nothing restored"
    );
    assert_eq!(read(&root, "src/other.rs"), "pub fn back() {}\n");
}

#[test]
fn a_receipt_without_a_ledger_still_names_every_drifted_path() {
    let root = repository("legacy");
    let applied = apply(
        &root,
        &plan(
            &[
                edit("fixtures/combo.rs", COMBO, "first", "first_x"),
                edit("src/token.rs", TOKEN, "5 * 60", "9 * 60"),
            ],
            &json!({}),
        ),
    );
    let undo = applied
        .get("undoId")
        .and_then(Value::as_str)
        .expect("undo id");
    // An apply made by a version that kept no content ledger.
    fs::remove_dir_all(root.join(".weavatrix/refactor-ledger").join(undo)).expect("ledger");
    for path in ["fixtures/combo.rs", "src/token.rs"] {
        let mut text = read(&root, path);
        text.push_str("// later\n");
        fs::write(root.join(path), text).expect("drift");
    }
    let refused = rollback(&root);
    assert_eq!(status(&refused), "ROLLBACK_INCOMPLETE", "{refused:?}");
    let mut paths = strings(&refused, "files");
    paths.sort();
    assert_eq!(
        paths,
        vec!["fixtures/combo.rs", "src/token.rs"],
        "{refused:?}"
    );
    let reason = refused.get("reason").and_then(Value::as_str).unwrap_or("");
    assert!(reason.contains("no usable content ledger"), "{reason}");
}
