//! The order of retained applies without `refactor-journal.json`.
//!
//! A lost or damaged apply-order file used to read as "nothing to roll back" while every
//! receipt and every applied change remained. The content ledgers' sequence numbers carry the
//! order now; when even they cannot prove it, the answer says so.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";
const THIRD: &str = "pub fn third() -> u32 {\n    3\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-order-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    for (path, text) in [
        ("src/token.rs", TOKEN),
        ("src/other.rs", OTHER),
        ("src/third.rs", THIRD),
    ] {
        fs::write(root.join(path), text).expect("fixture");
    }
    root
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
        "files": [{
            "path": path,
            "sha256": weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string(),
            "edits": [{
                "startLine": line, "startChar": column, "endLine": line,
                "endChar": column + before.len(), "before": before, "after": after,
                "provenance": "EXACT_LSP",
            }],
        }],
    })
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

/// Three applies, oldest first, and their undo ids.
fn three_applies(root: &Path) -> Vec<String> {
    vec![
        apply(root, &edit_plan("src/other.rs", OTHER, "2", "20")),
        apply(root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60")),
        apply(root, &edit_plan("src/third.rs", THIRD, "3", "30")),
    ]
}

fn journal(root: &Path) -> PathBuf {
    root.join(".weavatrix/refactor-journal.json")
}

#[test]
fn a_lost_or_damaged_journal_is_rebuilt_from_the_ledgers_and_the_newest_rolls_back_first() {
    for (name, damage) in [("lost", None), ("damaged", Some("{\"undos\": [oops"))] {
        let root = repository(name);
        let ids = three_applies(&root);
        fs::remove_file(journal(&root)).expect("journal");
        if let Some(text) = damage {
            fs::write(journal(&root), text).expect("damaged");
        }

        let newest = rollback(&root);
        assert_eq!(status(&newest), "ROLLED_BACK", "{name}: {newest:?}");
        assert_eq!(
            newest.get("undoId").and_then(Value::as_str),
            Some(ids[2].as_str())
        );
        assert!(
            blazingly_json::to_string(&newest)
                .unwrap_or_default()
                .contains("APPLY_ORDER_REBUILT"),
            "{newest:?}"
        );
        assert_eq!(read(&root, "src/third.rs"), THIRD);
        assert!(read(&root, "src/token.rs").contains("6 * 60"));
        let rebuilt = read(&root, ".weavatrix/refactor-journal.json");
        assert!(
            rebuilt.contains(&ids[0]) && rebuilt.contains(&ids[1]),
            "{rebuilt}"
        );

        for (expected, path, original) in [
            (&ids[1], "src/token.rs", TOKEN),
            (&ids[0], "src/other.rs", OTHER),
        ] {
            let rolled = rollback(&root);
            assert_eq!(status(&rolled), "ROLLED_BACK", "{name}: {rolled:?}");
            assert_eq!(
                rolled.get("undoId").and_then(Value::as_str),
                Some(expected.as_str())
            );
            assert_eq!(read(&root, path), original);
        }
        assert_eq!(status(&rollback(&root)), "NO_CHANGE");
    }
}

#[test]
fn applies_no_ledger_or_journal_can_order_are_reported_not_hidden() {
    let root = repository("undated");
    three_applies(&root);
    fs::remove_file(journal(&root)).expect("journal");
    fs::remove_dir_all(root.join(".weavatrix/refactor-ledger")).expect("ledgers");

    let refused = rollback(&root);
    assert_eq!(status(&refused), "ROLLBACK_INCOMPLETE", "{refused:?}");
    assert_eq!(
        refused.get("retainedApplies"),
        Some(&json!(3)),
        "{refused:?}"
    );
    let reason = refused.get("reason").and_then(Value::as_str).unwrap_or("");
    assert!(
        reason.contains("3 retained applies exist")
            && reason.contains("missing")
            && reason.contains("None was rolled back"),
        "{reason}"
    );
    assert!(
        read(&root, "src/other.rs").contains("20"),
        "nothing was rolled back"
    );
    assert!(read(&root, "src/token.rs").contains("6 * 60"));
    assert!(read(&root, "src/third.rs").contains("30"));
    assert!(
        refused
            .get("manualStep")
            .and_then(Value::as_str)
            .is_some_and(|step| step.contains("move .weavatrix/worktree out")),
        "{refused:?}"
    );
}
