//! Making room in a full undo store when a receipt cannot be discarded, and never for a commit
//! that cannot happen.
//!
//! Eviction always took the first evictable receipt; when weavatrix-worktree refused to discard
//! it (its retained backup no longer matched the receipt: a copied or restored repository, a
//! backup damaged, or one half-discarded by a kill) every apply into the full store failed with
//! `INVALID_PLAN` `UNDO_STORE_FULL` for good, while every preview promised that receipt would be
//! evicted (verifier, rollback and crash lenses). And history was evicted for a plan whose
//! commit then failed on a file another program held open, with an answer saying "Nothing was
//! written".

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";
const COUNT: &str = "pub const N: u32 = 0;\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-evict-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    for (path, text) in [
        ("src/token.rs", TOKEN),
        ("src/other.rs", OTHER),
        ("src/count.rs", COUNT),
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

fn preview(root: &Path, plan: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    RefactorSession::new(true)
        .call(engine.state(), "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool")
}

fn try_apply(root: &Path, plan: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    let session = RefactorSession::new(true);
    let preview = session
        .call(engine.state(), "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        return preview;
    };
    session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool")
}

fn apply(root: &Path, plan: &Value) -> String {
    let applied = try_apply(root, plan);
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

/// `count` applies to src/count.rs, oldest first.
fn fill(root: &Path, count: usize) -> Vec<String> {
    (0..count)
        .map(|_| {
            let text = read(root, "src/count.rs");
            let start = text.find("= ").expect("number") + 2;
            let end = text.find(';').expect("end");
            let number: u32 = text[start..end].parse().expect("number");
            apply(
                root,
                &edit_plan(
                    "src/count.rs",
                    &text,
                    &format!("= {number};"),
                    &format!("= {};", number + 1),
                ),
            )
        })
        .collect()
}

fn receipts(root: &Path) -> Vec<String> {
    let mut found = fs::read_dir(root.join(".weavatrix/worktree"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    name.strip_prefix("undo-")
                        .and_then(|rest| rest.strip_suffix(".json"))
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    found.sort();
    found
}

fn backups_of(root: &Path, undo: &str) -> Vec<PathBuf> {
    fs::read_dir(root.join(".weavatrix/worktree"))
        .expect("store")
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(&format!(".weavatrix-{undo}-")) && name.ends_with(".backup")
        })
        .map(|entry| entry.path())
        .collect()
}

fn undo_ids(answer: &Value, key: &str) -> Vec<String> {
    answer
        .get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    entry
                        .get("undoId")
                        .and_then(Value::as_str)
                        .or_else(|| entry.as_str())
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A kill while an eviction was discarding the oldest receipt (its backup gone, the receipt
/// left): that receipt is skipped and remembered, the next oldest goes, and previews stop
/// counting on it.
#[test]
fn a_receipt_the_worktree_will_not_discard_is_skipped_not_retried_forever() {
    let root = repository("half-discarded");
    let ids = fill(&root, 32);
    for backup in backups_of(&root, &ids[0]) {
        fs::remove_file(backup).expect("removed by the interrupted discard");
    }
    let applied = try_apply(&root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(undo_ids(&applied, "evicted"), vec![ids[1].clone()]);
    assert!(receipts(&root).contains(&ids[0]));

    let next = preview(&root, &edit_plan("src/other.rs", OTHER, "    2", "    3"));
    assert_eq!(status(&next), "PREVIEW_OK", "{next:?}");
    let named = next
        .pointer("/undoEviction/undoIds")
        .cloned()
        .unwrap_or_default();
    assert_eq!(named, json!([ids[2]]), "{next:?}");
    let again = try_apply(&root, &edit_plan("src/other.rs", OTHER, "    2", "    3"));
    assert_eq!(status(&again), "APPLIED", "{again:?}");
    assert_eq!(undo_ids(&again, "evicted"), vec![ids[2].clone()]);
}

/// A receipt whose changes were undone by content but which the worktree would not discard
/// (spent) does not block the eviction of the live receipts behind it, and is not named as an
/// undo that ends.
#[test]
fn a_spent_receipt_does_not_block_eviction_of_live_ones() {
    let root = repository("spent");
    let first = apply(&root, &edit_plan("src/token.rs", TOKEN, "5 * 60", "6 * 60"));
    for backup in backups_of(&root, &first) {
        let mut bytes = fs::read(&backup).expect("backup");
        bytes.push(b' ');
        fs::write(&backup, bytes).expect("damaged backup");
    }
    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
    let live = fill(&root, 31);
    assert_eq!(receipts(&root).len(), 32);

    let plan = edit_plan("src/other.rs", OTHER, "    2", "    22");
    let previewed = preview(&root, &plan);
    assert_eq!(
        previewed.pointer("/undoEviction/undoIds"),
        Some(&json!([live[0]])),
        "{previewed:?}"
    );
    let applied = try_apply(&root, &plan);
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(undo_ids(&applied, "evicted"), vec![live[0].clone()]);
    assert!(
        receipts(&root).contains(&first),
        "the worktree still will not discard the spent receipt; it stays, counted on for nothing"
    );
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("copy");
    for entry in fs::read_dir(from).expect("source").flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copied");
        }
    }
}

/// A copied repository: every retained backup has a new identity, so the worktree discards
/// none. Nothing is evicted, the refusal carries the one way out, the next preview says so
/// before a token is issued, and following the step lets the next apply through.
#[test]
fn a_copied_repository_with_a_full_store_is_refused_with_its_way_out_and_loses_nothing() {
    let original = repository("copy-source");
    fill(&original, 32);
    let root = repository("copy");
    fs::remove_dir_all(&root).expect("empty");
    copy_dir(&original, &root);
    let before = receipts(&root);
    assert_eq!(before.len(), 32);

    let plan = edit_plan("src/token.rs", TOKEN, "5 * 60", "7 * 60");
    let refused = try_apply(&root, &plan);
    assert_ne!(status(&refused), "APPLIED", "{refused:?}");
    assert!(refused.get("manualStep").is_some(), "{refused:?}");
    assert!(refused.get("evicted").is_none(), "{refused:?}");
    assert_eq!(receipts(&root), before, "no history was lost");
    assert_eq!(read(&root, "src/token.rs"), TOKEN);

    let blocked = preview(&root, &plan);
    assert_eq!(status(&blocked), "PREVIEW_BLOCKED", "{blocked:?}");
    assert!(blocked.get("confirmToken").is_none());
    assert!(
        blocked
            .get("manualStep")
            .and_then(Value::as_str)
            .is_some_and(|step| step.contains("move .weavatrix/worktree out")),
        "{blocked:?}"
    );

    // The newest apply still rolls back by content in the copy.
    let rolled = rollback(&root);
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");

    // Following the manual step.
    let kept =
        std::env::temp_dir().join(format!("wvxr-evict-{}-kept-worktree", std::process::id()));
    let _ = fs::remove_dir_all(&kept);
    fs::rename(root.join(".weavatrix/worktree"), &kept).expect("moved out");
    let applied = try_apply(&root, &plan);
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

/// Windows: the store is full and the file the plan edits is open in another program that does
/// not share delete access, so the commit could never replace it. Nothing is evicted for it.
#[cfg(windows)]
#[test]
fn a_full_store_is_not_evicted_for_a_plan_whose_file_is_held_open() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = repository("held");
    fill(&root, 32);
    let before = receipts(&root);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(root.join("src/token.rs"))
        .expect("held");
    let plan = edit_plan("src/token.rs", TOKEN, "5 * 60", "7 * 60");
    let answer = try_apply(&root, &plan);
    drop(held);
    assert_eq!(status(&answer), "STALE", "{answer:?}");
    assert_eq!(answer.get("files"), Some(&json!(["src/token.rs"])));
    assert_eq!(receipts(&root), before, "nothing was evicted: {answer:?}");
    assert_eq!(read(&root, "src/token.rs"), TOKEN);

    let applied = try_apply(&root, &plan);
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(undo_ids(&applied, "evicted").len(), 1, "{applied:?}");
}
