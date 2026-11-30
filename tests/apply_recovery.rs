//! An interrupted transaction is recovered by the next write, not left to block every write.
//!
//! weavatrix-worktree keeps its journal when a process dies mid-transaction or a rollback stops
//! part-way. Before this, every later apply answered `STALE` and every rollback `REPO_BUSY`
//! (`RECOVERY_REQUIRED during LOCK`), across server sessions, until `.weavatrix` was deleted
//! by hand.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const COMBO: &str = "pub fn first() -> u32 {\n    1\n}\n";
const TOKEN: &str = "pub const TTL: u64 = 5 * 60;\n";
const OTHER: &str = "pub fn other() -> u32 {\n    2\n}\n";

/// A real journal an interrupted `rename_related_symbols` apply left: its header and nothing
/// else (the process died before it staged a file). Copied from the evaluation that found it.
const STUCK: &str = r#"{"schema":"weavatrix.worktree-journal.v3","seq":0,"record":{"type":"header","transaction_id":"81acb2e90bb353676e7808960aad998c","contract_hash":"465aea0c275565e3fdcafc21328de25640ad118003db2dae1250aa8d68084cc7","operation":"rename_related_symbols","operation_count":18,"path_count":18},"checksum":"d6be9912bb583cc586249a18887e2217c7eb97e8b9f454f8e1d3da0b82d87bb5"}
"#;

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-recovery-{}-{name}", std::process::id()));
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

fn plan(files: &[Value]) -> Value {
    json!({"schemaVersion": "weavatrix.edit-plan.v1", "operation": "hand_edit", "files": files})
}

struct Session {
    root: PathBuf,
    refactor: RefactorSession,
    state: weavatrix_rust::RepositoryState,
}

impl Session {
    fn open(root: &Path) -> Self {
        let engine = Weavatrix::open(root).expect("opens");
        Self {
            root: root.to_path_buf(),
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

    fn apply_token(&self, preview: &Value) -> Value {
        let token = preview
            .get("confirmToken")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no token: {preview:?}"));
        self.call(
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
    }

    fn apply(&self, plan: &Value) -> Value {
        let preview = self.preview(plan);
        assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
        self.apply_token(&preview)
    }

    fn rollback(&self) -> Value {
        self.call("rollback_last_apply", &json!({}))
    }

    fn journal(&self, name: &str) -> PathBuf {
        self.root.join(".weavatrix/worktree").join(name)
    }
}

fn plant(root: &Path, journal: &str) {
    let dir = root.join(".weavatrix/worktree");
    fs::create_dir_all(&dir).expect("worktree state");
    fs::write(dir.join("active-v3.jsonl"), journal).expect("journal");
}

fn text_at<'value>(value: &'value Value, pointer: &str) -> &'value str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[test]
fn a_header_only_journal_is_explained_at_preview_and_recovered_by_the_next_apply() {
    let root = repository("stuck");
    plant(&root, STUCK);
    let session = Session::open(&root);
    let token_plan = plan(&[edit("src/token.rs", TOKEN, "5 * 60", "6 * 60")]);

    let preview = session.preview(&token_plan);
    assert_eq!(
        status(&preview),
        "PREVIEW_OK",
        "a pending journal is not a busy repository: {preview:?}"
    );
    assert_eq!(text_at(&preview, "/pendingRecovery/interrupted"), "apply");
    assert_eq!(
        text_at(&preview, "/pendingRecovery/transactionId"),
        "81acb2e90bb353676e7808960aad998c"
    );
    assert!(
        blazingly_json::to_string(&preview)
            .unwrap_or_default()
            .contains("INTERRUPTED_TRANSACTION_PENDING"),
        "{preview:?}"
    );

    let applied = session.apply_token(&preview);
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(text_at(&applied, "/recovered/action"), "DISCARDED_STAGING");
    assert_eq!(
        text_at(&applied, "/recovered/transactionId"),
        "81acb2e90bb353676e7808960aad998c"
    );
    assert_eq!(
        text_at(&applied, "/recovered/operation"),
        "rename_related_symbols"
    );
    assert!(!session.journal("active-v3.jsonl").exists());
    assert!(read(&root, "src/token.rs").contains("6 * 60"));

    let rolled = session.rollback();
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
}

#[test]
fn a_planted_journal_is_recovered_by_rollback_in_a_new_session() {
    let root = repository("stuck-rollback");
    let first = Session::open(&root);
    let applied = first.apply(&plan(&[edit("src/other.rs", OTHER, "2", "3")]));
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    drop(first);
    plant(&root, STUCK);

    let second = Session::open(&root);
    let rolled = second.rollback();
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(text_at(&rolled, "/recovered/action"), "DISCARDED_STAGING");
    assert_eq!(read(&root, "src/other.rs"), OTHER);
    assert!(!second.journal("active-v3.jsonl").exists());
}

#[test]
fn a_prepared_then_abandoned_transaction_is_recovered_by_rollback() {
    use weavatrix_refactor_plan::{Position, TextEdit, TextRange};
    use weavatrix_worktree::{FileEdit, Worktree, WorktreeOperation, WorktreePlan};

    let root = repository("abandoned");
    let session = Session::open(&root);
    let applied = session.apply(&plan(&[edit("src/other.rs", OTHER, "2", "3")]));
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    // Prepared — journalled, backed up, staged — and then abandoned without commit or abort,
    // as a process killed between the two would leave it.
    let tree = Worktree::open(&root).expect("worktree");
    let abandoned = WorktreePlan::new(
        "hand_edit",
        vec![WorktreeOperation::Modify(FileEdit::new(
            "src/token.rs",
            sha(TOKEN),
            vec![TextEdit::replace(
                TextRange::new(Position::new(1, 21), Position::new(1, 22)),
                "5",
                "9",
                "EXACT_LSP",
            )],
        ))],
    );
    let prepared = tree.prepare_plan(&abandoned).expect("prepared");
    drop(prepared);
    assert!(session.journal("active-v3.jsonl").exists());

    let rolled = session.rollback();
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(text_at(&rolled, "/recovered/action"), "DISCARDED_STAGING");
    assert_eq!(text_at(&rolled, "/recovered/interrupted"), "apply");
    assert_eq!(
        read(&root, "src/token.rs"),
        TOKEN,
        "the abandoned change never landed"
    );
    assert_eq!(
        read(&root, "src/other.rs"),
        OTHER,
        "the retained apply was rolled back"
    );
    assert!(!session.journal("active-v3.jsonl").exists());
}

/// A planner that previews and applies on its own (`rename_symbol`) goes through the same
/// recovery: its preview names the pending journal instead of calling the repository busy, and
/// its apply recovers it before the confirmation is spent.
#[test]
fn a_planner_preview_names_the_pending_journal_and_its_apply_recovers_it() {
    const LIB: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn calls() -> u32 {\n    one()\n}\n";
    let root = std::env::temp_dir().join(format!("wvxr-recovery-{}-planner", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    fs::write(root.join("src/lib.rs"), LIB).expect("source");
    plant(&root, STUCK);
    let session = Session::open(&root);
    let arguments = json!({"symbol": "src/lib.rs#one@1", "new_name": "uno"});

    let planned = session.call("rename_symbol", &arguments);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(
        text_at(&planned, "/pendingRecovery/transactionId"),
        "81acb2e90bb353676e7808960aad998c",
        "{planned:?}"
    );
    assert!(
        blazingly_json::to_string(&planned)
            .unwrap_or_default()
            .contains("INTERRUPTED_TRANSACTION_PENDING"),
        "{planned:?}"
    );
    let token = text_at(&planned, "/confirmToken").to_owned();
    assert!(!token.is_empty(), "{planned:?}");

    let applied = session.call(
        "rename_symbol",
        &json!({
            "symbol": "src/lib.rs#one@1", "new_name": "uno",
            "mode": "apply", "confirm_token": token,
        }),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(text_at(&applied, "/recovered/action"), "DISCARDED_STAGING");
    assert!(!session.journal("active-v3.jsonl").exists());
    assert!(read(&root, "src/lib.rs").contains("uno()"));
}

/// Holds `path` open the way an editor or a scanner can: others may read it, but nobody may
/// replace or delete it until the handle closes.
#[cfg(windows)]
fn hold(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .expect("held")
}

#[cfg(windows)]
fn two_file_plan() -> Value {
    plan(&[
        edit("fixtures/combo.rs", COMBO, "first", "first_x"),
        edit("src/token.rs", TOKEN, "5 * 60", "7 * 60"),
    ])
}

#[cfg(windows)]
#[test]
fn a_rollback_stopped_by_a_held_file_is_completed_by_the_next_rollback() {
    let root = repository("held-rollback");
    let session = Session::open(&root);
    let older = session.apply(&plan(&[edit("src/other.rs", OTHER, "2", "3")]));
    assert_eq!(status(&older), "APPLIED", "{older:?}");
    let newer = session.apply(&two_file_plan());
    assert_eq!(status(&newer), "APPLIED", "{newer:?}");
    let newer_id = text_at(&newer, "/undoId").to_owned();

    let held = hold(&root.join("src/token.rs"));
    let stopped = session.rollback();
    assert_eq!(status(&stopped), "ROLLBACK_INCOMPLETE", "{stopped:?}");
    assert!(
        stopped
            .get("files")
            .and_then(Value::as_array)
            .is_some_and(|files| files
                .iter()
                .any(|file| file.as_str() == Some("src/token.rs"))),
        "{stopped:?}"
    );
    assert!(
        text_at(&stopped, "/manualStep").contains("close the program"),
        "{stopped:?}"
    );
    assert!(session.journal("active-undo.jsonl").exists());

    // A preview meanwhile explains the pending rollback rather than calling it busy.
    let preview = session.preview(&plan(&[edit(
        "src/other.rs",
        &read(&root, "src/other.rs"),
        "3",
        "4",
    )]));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_eq!(
        text_at(&preview, "/pendingRecovery/interrupted"),
        "rollback"
    );

    drop(held);
    let completed = Session::open(&root).rollback();
    assert_eq!(status(&completed), "ROLLED_BACK", "{completed:?}");
    assert_eq!(text_at(&completed, "/restoredBy"), "recovery");
    assert_eq!(text_at(&completed, "/undoId"), newer_id);
    assert_eq!(text_at(&completed, "/recovered/action"), "ROLLED_BACK");
    assert_eq!(read(&root, "fixtures/combo.rs"), COMBO);
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
    assert!(
        read(&root, "src/other.rs").contains('3'),
        "recovery completed the interrupted rollback and rolled nothing else back"
    );
    assert!(!session.journal("active-undo.jsonl").exists());

    let older_rolled = Session::open(&root).rollback();
    assert_eq!(status(&older_rolled), "ROLLED_BACK", "{older_rolled:?}");
    assert_eq!(read(&root, "src/other.rs"), OTHER);
}

#[cfg(windows)]
#[test]
fn a_rollback_stopped_half_way_is_completed_before_the_next_apply() {
    let root = repository("held-apply");
    let session = Session::open(&root);
    let applied = session.apply(&two_file_plan());
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    // fixtures/combo.rs is restored last, so src/token.rs is already back when it stops.
    let held = hold(&root.join("fixtures/combo.rs"));
    let stopped = session.rollback();
    assert_eq!(status(&stopped), "ROLLBACK_INCOMPLETE", "{stopped:?}");
    assert_eq!(
        read(&root, "src/token.rs"),
        TOKEN,
        "half-way: one file restored"
    );
    assert!(read(&root, "fixtures/combo.rs").contains("first_x"));

    let next = plan(&[edit("src/other.rs", OTHER, "2", "5")]);
    let preview = session.preview(&next);
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    drop(held);

    let written = session.apply_token(&preview);
    assert_eq!(status(&written), "APPLIED", "{written:?}");
    assert_eq!(text_at(&written, "/recovered/interrupted"), "rollback");
    assert_eq!(text_at(&written, "/recovered/action"), "ROLLED_BACK");
    assert_eq!(read(&root, "fixtures/combo.rs"), COMBO);
    assert_eq!(read(&root, "src/token.rs"), TOKEN);
    assert!(read(&root, "src/other.rs").contains('5'));

    let rolled = session.rollback();
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(read(&root, "src/other.rs"), OTHER);
    let nothing = session.rollback();
    assert_eq!(
        status(&nothing),
        "NO_CHANGE",
        "the completed rollback is not undone twice: {nothing:?}"
    );
}
