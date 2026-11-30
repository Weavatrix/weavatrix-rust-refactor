//! The undo store's capacity, decided before anything is evicted and said before apply.
//!
//! weavatrix-worktree keeps at most 32 retained applies (and 384 MiB). The 33rd apply used to
//! evict the oldest silently, and nothing checked that a plan could keep an undo at all before
//! history was evicted for it.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-capacity-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/count.rs"), "pub const N: u32 = 0;\n").expect("count");
    fs::write(root.join("src/side.rs"), "pub const S: u32 = 0;\n").expect("side");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn text(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn warned(value: &Value, code: &str) -> bool {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .is_some_and(|warnings| {
            warnings
                .iter()
                .filter_map(Value::as_str)
                .any(|warning| warning.starts_with(code))
        })
}

/// A plan that bumps the number in `path` by one.
fn bump(root: &Path, path: &str) -> Value {
    let source = fs::read_to_string(root.join(path)).expect("source");
    let start = source.find("= ").expect("number") + 2;
    let end = source.find(';').expect("semicolon");
    let number: u32 = source[start..end].parse().expect("number");
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [{
            "path": path,
            "sha256": weavatrix_worktree::Sha256Hash::compute(source.as_bytes()).to_string(),
            "edits": [{
                "startLine": 1, "startChar": start, "endLine": 1, "endChar": end,
                "before": number.to_string(), "after": (number + 1).to_string(),
                "provenance": "EXACT_LSP",
            }],
        }],
    })
}

struct Session {
    refactor: RefactorSession,
    state: weavatrix_rust::RepositoryState,
}

impl Session {
    fn open(root: &Path) -> Self {
        Self {
            refactor: RefactorSession::new(true),
            state: Weavatrix::open(root).expect("opens").state().clone(),
        }
    }

    fn preview(&self, plan: &Value) -> Value {
        self.refactor
            .call(&self.state, "apply_edit_plan", &json!({"plan": plan}))
            .expect("declared tool")
    }

    fn apply_token(&self, preview: &Value) -> Value {
        let token = preview
            .get("confirmToken")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no token: {preview:?}"));
        self.refactor
            .call(
                &self.state,
                "apply_edit_plan",
                &json!({"mode": "apply", "confirm_token": token}),
            )
            .expect("declared tool")
    }

    fn apply(&self, plan: &Value) -> Value {
        let applied = self.apply_token(&self.preview(plan));
        assert_eq!(status(&applied), "APPLIED", "{applied:?}");
        applied
    }
}

fn receipts(root: &Path) -> usize {
    fs::read_dir(root.join(".weavatrix/worktree"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().into_owned();
                    name.starts_with("undo-")
                        && path
                            .extension()
                            .is_some_and(|extension| extension == "json")
                })
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn a_full_store_is_foretold_at_preview_and_the_apply_names_what_it_evicted() {
    let root = repository("full");
    let session = Session::open(&root);
    let mut ids = Vec::new();
    for _ in 0..32 {
        let preview = session.preview(&bump(&root, "src/count.rs"));
        assert!(!warned(&preview, "UNDO_EVICTS_OLDEST"), "{preview:?}");
        let applied = session.apply_token(&preview);
        assert_eq!(status(&applied), "APPLIED", "{applied:?}");
        assert!(applied.get("evicted").is_none(), "{applied:?}");
        ids.push(text(&applied, "/undoId"));
    }
    assert_eq!(receipts(&root), 32);

    let preview = session.preview(&bump(&root, "src/count.rs"));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert!(warned(&preview, "UNDO_EVICTS_OLDEST"), "{preview:?}");
    assert_eq!(preview.pointer("/undoEviction/count"), Some(&json!(1)));
    assert_eq!(text(&preview, "/undoEviction/undoIds/0"), ids[0]);
    assert_eq!(text(&preview, "/undoEviction/operations/0"), "hand_edit");
    assert_eq!(
        preview.pointer("/undoEviction/capacity/maxReceipts"),
        Some(&json!(32))
    );

    let applied = session.apply_token(&preview);
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(text(&applied, "/evicted/0/undoId"), ids[0]);
    assert!(warned(&applied, "UNDO_EVICTED"), "{applied:?}");
    assert_eq!(receipts(&root), 32);
    assert!(
        !root
            .join(".weavatrix/refactor-ledger")
            .join(&ids[0])
            .exists(),
        "the evicted apply's ledger goes with it"
    );
    assert!(
        fs::read_to_string(root.join("src/count.rs"))
            .expect("count")
            .contains("= 33;")
    );
}

#[test]
fn a_store_that_cannot_make_room_is_refused_before_anything_is_evicted() {
    let root = repository("undatable");
    let session = Session::open(&root);
    for _ in 0..31 {
        session.apply(&bump(&root, "src/count.rs"));
    }
    // Previewed while there is room: no eviction foretold, and a token.
    let waiting = session.preview(&bump(&root, "src/side.rs"));
    assert_eq!(status(&waiting), "PREVIEW_OK", "{waiting:?}");
    assert!(!warned(&waiting, "UNDO_EVICTS_OLDEST"), "{waiting:?}");
    session.apply(&bump(&root, "src/count.rs"));
    assert_eq!(receipts(&root), 32);
    // Every retained apply loses its proven age: no journal, no ledgers.
    fs::remove_file(root.join(".weavatrix/refactor-journal.json")).expect("journal");
    fs::remove_dir_all(root.join(".weavatrix/refactor-ledger")).expect("ledgers");

    let blocked = session.preview(&bump(&root, "src/side.rs"));
    assert_eq!(status(&blocked), "PREVIEW_BLOCKED", "{blocked:?}");
    assert!(blocked.get("confirmToken").is_none(), "{blocked:?}");
    assert_eq!(blocked.pointer("/undoCapacity/receipts"), Some(&json!(32)));
    assert!(
        text(&blocked, "/reason").contains("no proven age"),
        "{blocked:?}"
    );

    let refused = session.apply_token(&waiting);
    assert_eq!(status(&refused), "INVALID_PLAN", "{refused:?}");
    assert_eq!(
        refused.pointer("/undoCapacity/maxReceipts"),
        Some(&json!(32))
    );
    assert!(
        text(&refused, "/reason").contains("Nothing was evicted"),
        "{refused:?}"
    );
    assert_eq!(
        receipts(&root),
        32,
        "nothing was evicted for a plan that could not fit"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/side.rs")).expect("side"),
        "pub const S: u32 = 0;\n"
    );

    // The refusal names the one safe way out, and following it unblocks the repository: the
    // applied changes stay, only their undo history goes.
    let step = text(&blocked, "/manualStep");
    assert!(step.contains("move .weavatrix/worktree out"), "{blocked:?}");
    assert_eq!(text(&refused, "/manualStep"), step);
    let kept = std::env::temp_dir().join(format!(
        "wvxr-capacity-{}-undatable-kept",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&kept);
    fs::rename(root.join(".weavatrix/worktree"), &kept).expect("moved out");
    let applied = session.apply(&bump(&root, "src/side.rs"));
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert!(
        fs::read_to_string(root.join("src/count.rs"))
            .expect("count")
            .contains("= 32;"),
        "the earlier applies stay applied"
    );
    assert_eq!(receipts(&root), 1);
}
