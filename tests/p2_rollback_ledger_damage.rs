//! A damaged content-ledger blob is never restored.
//!
//! A rollback by content wrote the ledger's copy of a file's before bytes without checking it
//! against the hash the ledger itself recorded: a blob emptied or altered since the apply (a
//! power loss after the manifest rename, disk damage) was written back and the answer said
//! `ROLLED_BACK` — the file ended up empty (verifier, rollback lens; real host, 293 deletions).
//! Every blob is now verified (sha256 and length recorded at apply time) before it is restored;
//! weavatrix-worktree's own retained backup stands in when it verifies, and otherwise the path
//! is named and nothing is restored.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\r\npub const NAME: &str = \"token\";\r\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-blob-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/token.rs"), TOKEN).expect("fixture");
    fs::write(root.join("src/other.rs"), OTHER).expect("fixture");
    root
}

fn sha(bytes: &[u8]) -> String {
    weavatrix_worktree::Sha256Hash::compute(bytes).to_string()
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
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
        "files": [{"path": path, "sha256": sha(text.as_bytes()), "edits": [{
            "startLine": line, "startChar": column, "endLine": line,
            "endChar": column + before.len(), "before": before, "after": after,
            "provenance": "EXACT_LSP",
        }]}],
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

fn atomic_save(root: &Path, path: &str) {
    let target = root.join(path);
    let copy = target.with_extension("tmp-save");
    fs::copy(&target, &copy).expect("copy");
    fs::rename(&copy, &target).expect("move over");
}

/// The ways a blob can be lost or damaged after its manifest was written.
fn damages() -> Vec<(&'static str, Option<Vec<u8>>)> {
    let half = TOKEN.as_bytes()[..TOKEN.len() / 2].to_vec();
    let mut same_length = TOKEN.as_bytes().to_vec();
    same_length[21] = b'0';
    vec![
        ("empty", Some(Vec::new())),
        ("truncated", Some(half)),
        ("same-length", Some(same_length)),
        (
            "other-text",
            Some(b"pub const TTL: u64 = 0 * 60;\n".to_vec()),
        ),
        ("deleted", None),
    ]
}

fn damage_blob(root: &Path, undo: &str, damage: Option<&Vec<u8>>) {
    let blob = root
        .join(".weavatrix/refactor-ledger")
        .join(undo)
        .join("0.before");
    assert!(blob.is_file(), "{}", blob.display());
    match damage {
        Some(bytes) => fs::write(&blob, bytes).expect("damaged"),
        None => fs::remove_file(&blob).expect("lost"),
    }
}

/// With weavatrix-worktree's backup intact, a damaged blob is never used: the verified backup
/// restores the exact bytes.
#[test]
fn a_damaged_ledger_blob_is_never_restored_and_the_verified_backup_stands_in() {
    for (name, damage) in damages() {
        let root = repository(name);
        let undo = apply(&root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
        damage_blob(&root, &undo, damage.as_ref());
        atomic_save(&root, "src/token.rs");
        let rolled = rollback(&root);
        assert_eq!(status(&rolled), "ROLLED_BACK", "{name}: {rolled:?}");
        assert_eq!(
            sha(&fs::read(root.join("src/token.rs")).expect("read")),
            sha(TOKEN.as_bytes()),
            "{name}: the exact bytes from before the apply"
        );
    }
}

/// With no copy that verifies, nothing is restored, the path is named, and the manual step
/// unblocks the history.
#[test]
fn without_a_copy_that_verifies_nothing_is_restored_and_the_path_is_named() {
    for (name, damage) in damages() {
        let root = repository(&format!("{name}-no-backup"));
        let older = apply(&root, &edit_plan("src/other.rs", OTHER, "    2", "    3"));
        let undo = apply(&root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
        let applied = fs::read(root.join("src/token.rs")).expect("applied bytes");
        damage_blob(&root, &undo, damage.as_ref());
        // The worktree's backup of the same bytes damaged too: one byte appended.
        for entry in fs::read_dir(root.join(".weavatrix/worktree"))
            .expect("store")
            .flatten()
        {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.starts_with(&format!(".weavatrix-{undo}-")) && file.ends_with(".backup") {
                let mut bytes = fs::read(entry.path()).expect("backup");
                bytes.push(b' ');
                fs::write(entry.path(), bytes).expect("damaged backup");
            }
        }
        atomic_save(&root, "src/token.rs");

        let refused = rollback(&root);
        assert_eq!(
            status(&refused),
            "ROLLBACK_INCOMPLETE",
            "{name}: {refused:?}"
        );
        assert!(refused.get("manualStep").is_some(), "{name}: {refused:?}");
        assert_eq!(
            fs::read(root.join("src/token.rs")).expect("read"),
            applied,
            "{name}: nothing was written"
        );
        let text = blazingly_json::to_string(&refused).unwrap_or_default();
        assert!(text.contains("src/token.rs"), "{name}: {refused:?}");
        {
            // Following the step: the file back from version control.
            fs::write(root.join("src/token.rs"), TOKEN).expect("restored by hand");
            let finished = rollback(&root);
            assert_eq!(status(&finished), "ROLLED_BACK", "{name}: {finished:?}");
            assert_eq!(
                finished.get("undoId").and_then(Value::as_str),
                Some(undo.as_str())
            );
            let next = rollback(&root);
            assert_eq!(
                next.get("undoId").and_then(Value::as_str),
                Some(older.as_str()),
                "{name}: {next:?}"
            );
            assert_eq!(
                fs::read_to_string(root.join("src/other.rs")).expect("read"),
                OTHER
            );
        }
    }
}
