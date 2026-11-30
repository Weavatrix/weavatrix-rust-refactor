//! `.weavatrix` is per-machine tool state: it ignores itself, and no tool indexes, lists or edits
//! what lies in it.
//!
//! Pre-edit backups and undo receipts live there. Without its own `.gitignore` every apply shows
//! up in `git status` as untracked files, and the indexer — which honours `.gitignore` — reads
//! the backups as if they were source, so a rename could plan an edit inside an undo record.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::{RefactorSession, repository_guard};

const LIB: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn twin() -> u32 {\n    7\n}\n";
/// A planted copy of a source file under `.weavatrix`, as a pre-edit backup would be.
const PLANTED: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn twin() -> u32 {\n    7\n}\n\npub fn calls() -> u32 {\n    one()\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-hygiene-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/lib.rs"), LIB).expect("source");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    root
}

/// A pre-edit backup as weavatrix-worktree keeps it, and an undo receipt.
const PLANTED_BACKUP: &str =
    ".weavatrix/worktree/.weavatrix-0123456789abcdef0123456789abcdef-0000.backup.rs";

fn plant(root: &Path) {
    fs::create_dir_all(root.join(".weavatrix/worktree")).expect("state");
    fs::write(root.join(".weavatrix/x.rs"), PLANTED).expect("planted source");
    fs::write(root.join(PLANTED_BACKUP), PLANTED).expect("planted backup");
    fs::write(
        root.join(".weavatrix/worktree/undo-0123456789abcdef0123456789abcdef.json"),
        "{\"one\": \"one\"}\n",
    )
    .expect("planted receipt");
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn sha(text: &str) -> String {
    weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string()
}

/// Takes and releases the repository lock, as the host does before it refreshes the graph.
fn touch_lock(root: &Path) {
    drop(repository_guard(root, "rename_symbol", &json!({}), false).expect("lock"));
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::new(true)
        .call(engine.state(), tool, arguments)
        .expect("declared tool")
}

fn mentions_tool_state(value: &Value) -> bool {
    blazingly_json::to_string(value)
        .unwrap_or_default()
        .contains(".weavatrix")
}

/// This crate's own state, and nothing else, in the ignore block.
const OWN_STATE: [&str; 5] = [
    "/worktree/",
    "/refactor-ledger/",
    "/refactor-journal.json",
    "/refactor-journal.json.tmp",
    "/refactor-write.lock",
];

fn ignore_lines(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join(".weavatrix/.gitignore"))
        .expect("ignore file")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_control_directory_ignores_only_its_own_state_and_keeps_an_existing_ignore_file() {
    let root = repository("ignore-new");
    touch_lock(&root);
    let lines = ignore_lines(&root);
    for entry in OWN_STATE.iter().chain(&["/.gitignore"]) {
        assert!(lines.iter().any(|line| line == entry), "{entry}: {lines:?}");
    }
    assert!(
        lines
            .iter()
            .all(|line| line.starts_with('#') || line.starts_with('/')),
        "only anchored entries of this crate's own state, never the whole namespace: {lines:?}"
    );

    // What an earlier build wrote hid the whole namespace; it is this crate's file and is
    // rewritten. A second lock adds nothing.
    let legacy = repository("ignore-legacy");
    fs::create_dir_all(legacy.join(".weavatrix")).expect("state");
    fs::write(legacy.join(".weavatrix/.gitignore"), "*\n").expect("legacy ignore");
    touch_lock(&legacy);
    touch_lock(&legacy);
    assert_eq!(ignore_lines(&legacy), ignore_lines(&root));

    let kept = repository("ignore-kept");
    fs::create_dir_all(kept.join(".weavatrix")).expect("state");
    fs::write(kept.join(".weavatrix/.gitignore"), "worktree/\n").expect("own ignore");
    touch_lock(&kept);
    let plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "edit_symbol",
        "files": [{"path": "src/lib.rs", "sha256": sha(LIB), "edits": [{
            "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
            "before": "one", "after": "uno", "provenance": "EXACT_LSP",
        }]}],
    });
    let engine = Weavatrix::open(&kept).expect("opens");
    let session = RefactorSession::new(true);
    let preview = session
        .call(engine.state(), "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let text = fs::read_to_string(kept.join(".weavatrix/.gitignore")).expect("ignore file");
    assert!(
        text.starts_with("worktree/\n"),
        "an ignore file someone wrote is never replaced: {text:?}"
    );
    let lines = ignore_lines(&kept);
    for entry in OWN_STATE {
        assert_eq!(
            lines.iter().filter(|line| *line == entry).count(),
            1,
            "the block is appended once: {lines:?}"
        );
    }
    assert!(
        !lines.iter().any(|line| line == "/.gitignore"),
        "a file someone wrote is theirs to commit: {lines:?}"
    );
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The Weavatrix core keeps user-written, committed configuration under `.weavatrix`. After this
/// crate's first lock it is still seen by git and by the indexer, while this crate's own state
/// is not.
#[test]
fn the_weavatrix_cores_committed_config_stays_visible_after_the_first_lock() {
    let root = repository("shared-namespace");
    fs::create_dir_all(root.join(".weavatrix/worktree")).expect("state");
    let architecture = "{\n  \"version\": 1,\n  \"layers\": []\n}\n";
    fs::write(root.join(".weavatrix/architecture.json"), architecture).expect("config");
    fs::write(
        root.join(".weavatrix/diagram-links.json"),
        "{\"links\": []}\n",
    )
    .expect("config");
    touch_lock(&root);
    fs::write(root.join(".weavatrix/worktree/undo-x.json"), "{}\n").expect("state");
    fs::write(root.join(".weavatrix/refactor-journal.json"), "{}\n").expect("state");

    let engine = Weavatrix::open(&root).expect("opens");
    let indexed = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == weavatrix_graph::NodeKind::File)
        .map(|node| node.label.clone())
        .collect::<Vec<_>>();
    assert!(
        indexed
            .iter()
            .any(|path| path == ".weavatrix/architecture.json"),
        "the core's config is indexed: {indexed:?}"
    );
    assert!(
        indexed
            .iter()
            .all(|path| !path.starts_with(".weavatrix/worktree")
                && !path.starts_with(".weavatrix/refactor-")),
        "{indexed:?}"
    );

    if git(&root, &["init", "-q"]).is_none() {
        return;
    }
    let untracked =
        git(&root, &["status", "--porcelain", "--untracked-files=all"]).expect("git status");
    for config in [
        ".weavatrix/architecture.json",
        ".weavatrix/diagram-links.json",
    ] {
        assert!(untracked.contains(config), "{config}: {untracked}");
    }
    for state in [
        ".weavatrix/worktree",
        ".weavatrix/refactor-",
        ".weavatrix/.gitignore",
    ] {
        assert!(!untracked.contains(state), "{state}: {untracked}");
    }
}

#[test]
fn planted_tool_state_is_never_indexed_or_listed() {
    let root = repository("planted");
    plant(&root);
    // A file someone keeps beside the core's config is theirs, not tool state; this test is
    // about the state this crate and weavatrix-worktree write.
    fs::remove_file(root.join(".weavatrix/x.rs")).expect("not tool state");
    // A receipt that does not read back is a damaged undo store, which a preview names with its
    // way out (tests/p2_damaged_receipt.rs); this test is about what tools index and list.
    fs::remove_file(root.join(".weavatrix/worktree/undo-0123456789abcdef0123456789abcdef.json"))
        .expect("planted receipt");
    touch_lock(&root);
    let engine = Weavatrix::open(&root).expect("opens");
    let indexed = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == weavatrix_graph::NodeKind::File)
        .map(|node| node.label.clone())
        .collect::<Vec<_>>();
    assert!(
        indexed.iter().all(|path| !path.contains(".weavatrix")),
        "{indexed:?}"
    );
    assert!(
        indexed.iter().any(|path| path == "src/lib.rs"),
        "{indexed:?}"
    );

    for (tool, arguments) in [
        (
            "bulk_replace",
            json!({"pattern": "one", "replacement": "uno", "include_trivia": true}),
        ),
        ("remove_duplicates", json!({})),
        (
            "rename_symbol",
            json!({"symbol": "src/lib.rs#one@1", "new_name": "uno"}),
        ),
    ] {
        let answer = call(&root, tool, &arguments);
        assert!(
            !mentions_tool_state(&answer),
            "{tool} named tool state: {answer:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(root.join(PLANTED_BACKUP)).expect("kept"),
        PLANTED
    );
}

/// `move_file` walks the whole tree for text that names the moved path, past what the indexer
/// reads. A copy of that text under `.weavatrix` — in a note or an undo receipt — is never
/// reported, while the same text in `docs/` is.
#[test]
fn a_move_never_reports_text_inside_tool_state() {
    let root = repository("move-walk");
    let mention = "Run node scripts/pack.mjs before a release.\n";
    for (path, text) in [
        ("scripts/pack.mjs", "export const pack = 1;\n"),
        ("docs/release.md", mention),
        (".weavatrix/notes.md", mention),
        (
            ".weavatrix/worktree/undo-0123456789abcdef0123456789abcdef.json",
            "{\"path\": \"scripts/pack.mjs\"}\n",
        ),
        ("child/.weavatrix/release.md", mention),
    ] {
        let target = root.join(path);
        fs::create_dir_all(target.parent().expect("parent")).expect("directory");
        fs::write(target, text).expect("fixture");
    }
    touch_lock(&root);
    let answer = call(
        &root,
        "move_file",
        &json!({"from": "scripts/pack.mjs", "to": "tools/pack.mjs"}),
    );
    let text = blazingly_json::to_string(&answer).unwrap_or_default();
    assert!(
        text.contains("docs/release.md"),
        "the walk reads docs/: {answer:?}"
    );
    assert!(
        !mentions_tool_state(&answer),
        "move_file reported tool state: {answer:?}"
    );
}

#[test]
fn no_plan_edits_moves_or_creates_tool_state() {
    let root = repository("refused");
    plant(&root);
    let receipt = ".weavatrix/worktree/undo-0123456789abcdef0123456789abcdef.json";
    let edit = |path: &str, text: &str| {
        json!({
            "schemaVersion": "weavatrix.edit-plan.v1",
            "operation": "edit_symbol",
            "files": [{"path": path, "sha256": sha(text), "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
                "before": "one", "after": "uno", "provenance": "EXACT_LSP",
            }]}],
        })
    };
    let cases = [
        (".weavatrix/x.rs", edit(".weavatrix/x.rs", PLANTED)),
        (receipt, edit(receipt, "{\"one\": \"one\"}\n")),
        (
            ".weavatrix/lib.rs",
            json!({
                "schemaVersion": "weavatrix.edit-plan.v1", "operation": "move_file", "files": [],
                "renames": [{"from": "src/lib.rs", "to": ".weavatrix/lib.rs", "sha256": sha(LIB)}],
            }),
        ),
        (
            ".git/hooks/pre-commit",
            json!({
                "schemaVersion": "weavatrix.edit-plan.v1", "operation": "move_symbol", "files": [],
                "creates": [{"path": ".git/hooks/pre-commit", "content": "x\n"}],
            }),
        ),
        (
            ".weavatrix/x.rs",
            json!({
                "schemaVersion": "weavatrix.edit-plan.v1", "operation": "delete_closure",
                "files": [], "deletes": [{"path": ".weavatrix/x.rs", "sha256": sha(PLANTED)}],
            }),
        ),
    ];
    for (path, plan) in cases {
        let answer = call(&root, "apply_edit_plan", &json!({"plan": plan}));
        assert_eq!(status(&answer), "INVALID_PLAN", "{path}: {answer:?}");
        assert_eq!(
            answer.get("file").and_then(Value::as_str),
            Some(path),
            "{answer:?}"
        );
        assert!(answer.get("confirmToken").is_none(), "{answer:?}");
        assert_eq!(
            answer.get("cause").and_then(Value::as_str),
            Some("UNSAFE_PATH"),
            "{answer:?}"
        );
    }
    let edited = call(
        &root,
        "apply_edit_plan",
        &json!({"plan": edit(".weavatrix/x.rs", PLANTED)}),
    );
    assert_eq!(edited.get("fileIndex"), Some(&json!(0)), "{edited:?}");
    let organized = call(
        &root,
        "organize_imports",
        &json!({"file": ".weavatrix/x.rs"}),
    );
    assert_eq!(status(&organized), "INVALID_ARGS", "{organized:?}");
    assert_eq!(
        fs::read_to_string(root.join(".weavatrix/x.rs")).expect("kept"),
        PLANTED
    );
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("kept"),
        LIB
    );
    assert!(!root.join(".git").exists());
}
