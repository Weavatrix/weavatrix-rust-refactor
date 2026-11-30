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

fn plant(root: &Path) {
    fs::create_dir_all(root.join(".weavatrix/worktree")).expect("state");
    fs::write(root.join(".weavatrix/x.rs"), PLANTED).expect("planted source");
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

#[test]
fn the_control_directory_ignores_itself_and_keeps_an_existing_ignore_file() {
    let root = repository("ignore-new");
    touch_lock(&root);
    assert_eq!(
        fs::read_to_string(root.join(".weavatrix/.gitignore")).expect("ignore file"),
        "*\n",
        "the first lock makes .weavatrix ignore everything in it"
    );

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
    assert_eq!(
        fs::read_to_string(kept.join(".weavatrix/.gitignore")).expect("ignore file"),
        "worktree/\n",
        "an ignore file someone wrote is never replaced"
    );
}

#[test]
fn planted_tool_state_is_never_indexed_or_listed() {
    let root = repository("planted");
    plant(&root);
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
        fs::read_to_string(root.join(".weavatrix/x.rs")).expect("kept"),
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
    }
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
