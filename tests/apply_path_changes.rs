//! What an apply says it did to paths, a path spelled in another case, and what a rollback
//! tells the agent to do next.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const COMBO: &str = "pub fn first() -> u32 {\n    1\n}\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-paths-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("fixtures")).expect("repository");
    fs::write(root.join("fixtures/combo.rs"), COMBO).expect("combo");
    fs::write(root.join("fixtures/other.rs"), OTHER).expect("other");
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

fn plan(extra: &Value) -> Value {
    let mut plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [],
    });
    if let (Some(object), Some(extra)) = (plan.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    plan
}

/// Previews and applies `plan` in one session, returning both answers.
fn preview_and_apply(root: &Path, plan: &Value) -> (Value, Value) {
    let engine = Weavatrix::open(root).expect("opens");
    let session = RefactorSession::new(true);
    let preview = session
        .call(engine.state(), "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        return (preview, Value::Null);
    };
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    (preview, applied)
}

fn rollback(root: &Path) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    RefactorSession::new(true)
        .call(engine.state(), "rollback_last_apply", &json!({}))
        .expect("declared tool")
}

#[test]
fn a_path_only_apply_names_what_was_renamed_created_and_deleted() {
    let root = repository("moves");
    let (_, applied) = preview_and_apply(
        &root,
        &plan(&json!({
            "renames": [{"from": "fixtures/combo.rs", "to": "nd10/combo.rs", "sha256": sha(COMBO)}],
            "deletes": [{"path": "fixtures/other.rs", "sha256": sha(OTHER)}],
            "creates": [{"path": "fixtures/fresh.rs", "content": "pub fn fresh() {}\n"}],
        })),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        applied.get("renamed"),
        Some(&json!([{"from": "fixtures/combo.rs", "to": "nd10/combo.rs"}])),
        "{applied:?}"
    );
    assert_eq!(
        applied.get("deleted"),
        Some(&json!(["fixtures/other.rs"])),
        "{applied:?}"
    );
    assert_eq!(
        applied.get("created"),
        Some(&json!(["fixtures/fresh.rs"])),
        "{applied:?}"
    );
    let sentence = applied
        .get("pathChanges")
        .and_then(Value::as_str)
        .unwrap_or_default();
    for part in [
        "renamed fixtures/combo.rs -> nd10/combo.rs",
        "deleted fixtures/other.rs",
        "created fixtures/fresh.rs",
    ] {
        assert!(sentence.contains(part), "{sentence}");
    }

    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        fs::read_to_string(root.join("fixtures/combo.rs")).expect("back"),
        COMBO
    );
    assert_eq!(
        fs::read_to_string(root.join("fixtures/other.rs")).expect("back"),
        OTHER
    );
    assert!(!root.join("fixtures/fresh.rs").exists() && !root.join("nd10").exists());
}

#[test]
fn a_swap_names_both_renames() {
    let root = repository("swap");
    let (_, applied) = preview_and_apply(
        &root,
        &plan(&json!({"renames": [
            {"from": "fixtures/combo.rs", "to": "fixtures/other.rs", "sha256": sha(COMBO)},
            {"from": "fixtures/other.rs", "to": "fixtures/combo.rs", "sha256": sha(OTHER)},
        ]})),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        applied
            .get("renamed")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2),
        "{applied:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("fixtures/combo.rs")).expect("swapped"),
        OTHER
    );
}

#[test]
fn a_source_spelled_in_another_case_is_refused_naming_the_disk_spelling() {
    let root = repository("case");
    for (extra, field) in [
        (
            json!({"renames": [{"from": "FIXTURES/COMBO.RS", "to": "fixtures/c3.rs", "sha256": sha(COMBO)}]}),
            "renames[0].from",
        ),
        (
            json!({"deletes": [{"path": "fixtures/Combo.rs", "sha256": sha(COMBO)}]}),
            "deletes[0].path",
        ),
        (
            json!({"files": [{"path": "Fixtures/combo.rs", "sha256": sha(COMBO), "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 12,
                "before": "first", "after": "first_x", "provenance": "EXACT_LSP",
            }]}]}),
            "files[0].path",
        ),
    ] {
        let (preview, applied) = preview_and_apply(&root, &plan(&extra));
        assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{field}: {preview:?}");
        assert_eq!(
            preview.get("onDisk").and_then(Value::as_str),
            Some("fixtures/combo.rs"),
            "{preview:?}"
        );
        let reason = preview.get("reason").and_then(Value::as_str).unwrap_or("");
        assert!(reason.starts_with(field), "{reason}");
        assert!(reason.contains("refused, not respelled"), "{reason}");
        assert!(applied.is_null(), "no token, so nothing applied");
    }
    let listed = fs::read_dir(root.join("fixtures"))
        .expect("listing")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(listed.contains(&"combo.rs".to_owned()), "{listed:?}");
    assert!(!listed.contains(&"c3.rs".to_owned()), "{listed:?}");
    assert_eq!(
        fs::read_to_string(root.join("fixtures/combo.rs")).expect("kept"),
        COMBO
    );
}

#[test]
fn a_rollback_points_only_at_tools_this_server_offers() {
    let root = repository("next");
    let (_, applied) = preview_and_apply(
        &root,
        &plan(
            &json!({"files": [{"path": "fixtures/combo.rs", "sha256": sha(COMBO), "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 12,
                "before": "first", "after": "first_x", "provenance": "EXACT_LSP",
            }]}]}),
        ),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    let next = rolled.get("next").and_then(Value::as_str).unwrap_or("");
    assert!(!next.contains("verified_change"), "{next}");
    let offered = weavatrix_rust_refactor::operations::catalog_names();
    for named in ["apply_edit_plan", "rollback_last_apply"] {
        assert!(
            next.contains(named) && offered.iter().any(|tool| tool == named),
            "{next}"
        );
    }
}
