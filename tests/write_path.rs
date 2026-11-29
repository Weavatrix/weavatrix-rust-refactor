//! The write path against a real working tree: preview, apply, roll back.
//!
//! These run on files on disk rather than a mocked transaction, because every property worth
//! asserting here is about what ends up in the tree — that a closed gate leaves it untouched,
//! that a spent confirmation cannot write twice, and that a rollback restores the exact bytes.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const ORIGINAL: &str = "pub fn one() -> u32 {\n    1\n}\n";

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-write-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/lib.rs"), ORIGINAL).expect("source");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    root
}

fn sha256_of(text: &str) -> String {
    // The plan carries the hash the applier will check, so the test computes it the same way the
    // producer would rather than hard-coding a constant that would rot with the fixture.
    weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string()
}

fn plan(root: &std::path::Path) -> Value {
    let contents = fs::read_to_string(root.join("src/lib.rs")).expect("source");
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "rename_symbol",
        "files": [{
            "path": "src/lib.rs",
            "sha256": sha256_of(&contents),
            "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
                "before": "one", "after": "uno", "provenance": "EXACT_LSP",
            }],
        }],
    })
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn session_for(
    root: &std::path::Path,
    write_allowed: bool,
) -> (RefactorSession, weavatrix_rust::RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    (RefactorSession::new(write_allowed), engine.state().clone())
}

#[test]
fn a_closed_gate_leaves_the_working_tree_untouched() {
    let root = repository("gate");
    let (session, state) = session_for(&root, false);
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan(&root)}))
        .expect("declared tool");
    assert_eq!(
        status(&preview),
        "PREVIEW_OK",
        "preview must not need the gate"
    );

    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token");
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({
                "plan": plan(&root), "mode": "apply", "confirm_token": token,
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "WRITE_GATE_CLOSED");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn preview_then_apply_writes_exactly_the_planned_bytes_and_rolls_back() {
    let root = repository("cycle");
    let (session, state) = session_for(&root, true);
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan(&root)}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();

    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({
                "plan": plan(&root), "mode": "apply", "confirm_token": token,
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        "pub fn uno() -> u32 {\n    1\n}\n"
    );

    let rolled = session
        .call(&state, "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL,
        "rollback must restore the exact original bytes"
    );
}

#[test]
fn a_confirmation_cannot_write_twice() {
    let root = repository("replay");
    let (session, state) = session_for(&root, true);
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan(&root)}))
        .expect("declared tool");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let first = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({
                "plan": plan(&root), "mode": "apply", "confirm_token": token.clone(),
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&first), "APPLIED");

    let after = fs::read_to_string(root.join("src/lib.rs")).unwrap();
    let replay = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({
                "plan": plan(&root), "mode": "apply", "confirm_token": token,
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&replay), "TOKEN_UNKNOWN");
    assert_eq!(fs::read_to_string(root.join("src/lib.rs")).unwrap(), after);
}

#[test]
fn applying_without_a_confirmation_writes_nothing() {
    let root = repository("no-token");
    let (session, state) = session_for(&root, true);
    let refused = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan(&root), "mode": "apply"}),
        )
        .expect("declared tool");
    assert_eq!(status(&refused), "TOKEN_UNKNOWN");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn a_stale_plan_is_blocked_at_preview() {
    let root = repository("stale");
    let planned_before_drift = plan(&root);
    fs::write(root.join("src/lib.rs"), "pub fn one() -> u32 {\n    2\n}\n").expect("drift");
    let (session, state) = session_for(&root, true);
    let preview = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": planned_before_drift}),
        )
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
}

#[test]
fn an_inferred_edit_never_reaches_the_tree() {
    let root = repository("inferred");
    let mut unproven = plan(&root);
    if let Some(edit) = unproven
        .get_mut("files")
        .and_then(Value::as_array_mut)
        .and_then(|files| files.first_mut())
        .and_then(|file| file.get_mut("edits"))
        .and_then(Value::as_array_mut)
        .and_then(|edits| edits.first_mut())
        .and_then(Value::as_object_mut)
    {
        edit.insert("provenance".to_owned(), "INFERRED".into());
    }
    let (session, state) = session_for(&root, true);
    let refused = session
        .call(&state, "apply_edit_plan", &json!({"plan": unproven}))
        .expect("declared tool");
    assert_eq!(status(&refused), "INVALID_PLAN");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn a_rename_missing_its_hash_refuses_the_whole_plan() {
    let root = repository("broken-rename");
    let contents = fs::read_to_string(root.join("src/lib.rs")).expect("source");
    let (session, state) = session_for(&root, true);
    let broken = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "move_file",
        "files": [{
            "path": "src/lib.rs",
            "sha256": sha256_of(&contents),
            "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
                "before": "one", "after": "uno", "provenance": "EXACT_LSP",
            }],
        }],
        "renames": [{"from": "src/lib.rs", "to": "src/gone/lib.rs"}],
    });
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": broken}))
        .expect("declared tool");
    assert_eq!(status(&preview), "INVALID_PLAN", "{preview:?}");
    let reason = preview.get("reason").and_then(Value::as_str).unwrap_or("");
    // The refusal names the entry and the field it lacks, not just the shape of a rename.
    assert!(
        reason.contains("renames[0] is missing sha256"),
        "{preview:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
    assert!(!root.join("src/gone").exists());

    let deleted = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "delete_closure",
        "files": [{
            "path": "src/lib.rs",
            "sha256": sha256_of(&contents),
            "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
                "before": "one", "after": "uno", "provenance": "EXACT_LSP",
            }],
        }],
        "deletes": [{"path": "src/lib.rs"}],
    });
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": deleted}))
        .expect("declared tool");
    assert_eq!(status(&preview), "INVALID_PLAN", "{preview:?}");
    let reason = preview.get("reason").and_then(Value::as_str).unwrap_or("");
    assert!(
        reason.contains("deletes[0] is missing sha256"),
        "{preview:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn rollback_undoes_the_newest_apply_and_then_the_one_before_it() {
    let root = repository("stack");
    let (session, state) = session_for(&root, true);
    let first = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan(&root)}))
        .expect("declared tool");
    let token = first
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan(&root), "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    // A later apply of the same path invalidates the older receipt. The second
    // apply therefore edits a different file, which is the stack the worktree can roll.
    let other = "pub fn two() -> u32 {\n    2\n}\n";
    fs::write(root.join("src/other.rs"), other).expect("other");
    let second_plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "rename_symbol",
        "files": [{
            "path": "src/other.rs",
            "sha256": sha256_of(other),
            "edits": [{
                "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
                "before": "two", "after": "dos", "provenance": "EXACT_LSP",
            }],
        }],
    });
    let second = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": second_plan.clone()}),
        )
        .expect("declared tool");
    let token = second
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": second_plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert!(
        fs::read_to_string(root.join("src/other.rs"))
            .unwrap()
            .contains("dos")
    );

    let rolled = session
        .call(&state, "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/other.rs")).unwrap(),
        other,
        "the newest apply rolls back first"
    );
    assert!(
        fs::read_to_string(root.join("src/lib.rs"))
            .unwrap()
            .contains("uno")
    );

    let rolled = session
        .call(&state, "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn a_busy_repository_keeps_the_confirm_token() {
    let root = repository("busy");
    let (session, state) = session_for(&root, true);
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan(&root)}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let probe = root.clone();
    let holder = std::thread::spawn(move || {
        let guard = weavatrix_rust_refactor::operations::repository_guard(
            &probe,
            "rollback_last_apply",
            &json!({}),
            true,
        )
        .expect("holder");
        ready_tx.send(()).expect("ready");
        release_rx.recv().expect("release");
        drop(guard);
    });
    ready_rx.recv().expect("held");
    let busy = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({
                "plan": plan(&root),
                "mode": "apply",
                "confirm_token": token.clone(),
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&busy), "REPO_BUSY", "{busy:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
    release_tx.send(()).expect("release");
    holder.join().expect("holder");

    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({
                "plan": plan(&root),
                "mode": "apply",
                "confirm_token": token,
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert!(
        fs::read_to_string(root.join("src/lib.rs"))
            .unwrap()
            .contains("uno")
    );
}

fn one_edit_plan(path: &str, contents: &str, edit: &Value) -> Value {
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "edit_symbol",
        "files": [{"path": path, "sha256": sha256_of(contents), "edits": [edit]}],
    })
}

fn regressions(value: &Value) -> Vec<String> {
    value
        .get("syntaxRegressions")
        .and_then(Value::as_array)
        .map(|found| {
            found
                .iter()
                .filter_map(|entry| entry.get("path").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_plan_that_breaks_a_rust_file_is_blocked_at_preview_and_issues_no_token() {
    let root = repository("syntax-rust");
    let (session, state) = session_for(&root, true);
    let broken = one_edit_plan(
        "src/lib.rs",
        ORIGINAL,
        &json!({
            "startLine": 1, "startChar": 20, "endLine": 1, "endChar": 21,
            "before": "{", "after": "", "provenance": "EXTRACTED",
        }),
    );
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": broken}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
    assert_eq!(regressions(&preview), vec!["src/lib.rs".to_owned()]);
    assert!(preview.get("confirmToken").is_none(), "{preview:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn a_python_body_left_behind_by_a_deleted_def_line_is_blocked() {
    let root = repository("syntax-python");
    let source = "import os\n\ndef users(x):\n    return x\n";
    fs::write(root.join("app.py"), source).expect("python");
    let (session, state) = session_for(&root, true);
    let broken = one_edit_plan(
        "app.py",
        source,
        &json!({
            "startLine": 3, "startChar": 0, "endLine": 4, "endChar": 0,
            "before": "def users(x):\n", "after": "", "provenance": "EXTRACTED",
        }),
    );
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": broken}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
    let reason = preview.get("reason").and_then(Value::as_str).unwrap_or("");
    assert!(
        reason.contains("app.py: line 3: unexpected indent"),
        "{reason}"
    );
}

#[test]
fn a_file_that_was_already_broken_is_not_this_plans_regression() {
    let root = repository("syntax-already");
    let source = "pub fn one() -> u32 {\n    1\n";
    fs::write(root.join("src/lib.rs"), source).expect("broken");
    let (session, state) = session_for(&root, true);
    let plan = one_edit_plan(
        "src/lib.rs",
        source,
        &json!({
            "startLine": 1, "startChar": 7, "endLine": 1, "endChar": 10,
            "before": "one", "after": "uno", "provenance": "EXACT_LSP",
        }),
    );
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
}

#[test]
fn the_gate_reads_coordinates_as_the_applier_does_with_a_bom_and_crlf() {
    let root = repository("syntax-bom");
    // The byte-order mark is one UTF-16 character on line 1, so `{` sits at character 21.
    let source = "\u{feff}pub fn one() -> u32 {\r\n    1\r\n}\r\n";
    fs::write(root.join("src/lib.rs"), source).expect("bom");
    let (session, state) = session_for(&root, true);
    let rename = one_edit_plan(
        "src/lib.rs",
        source,
        &json!({
            "startLine": 1, "startChar": 8, "endLine": 1, "endChar": 11,
            "before": "one", "after": "uno", "provenance": "EXACT_LSP",
        }),
    );
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": rename}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let broken = one_edit_plan(
        "src/lib.rs",
        source,
        &json!({
            "startLine": 1, "startChar": 21, "endLine": 1, "endChar": 22,
            "before": "{", "after": "", "provenance": "EXTRACTED",
        }),
    );
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": broken}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
}

#[test]
fn a_renamed_file_is_checked_under_its_destination_language() {
    let root = repository("syntax-rename");
    let source = "x = 1\n";
    fs::write(root.join("notes.txt"), source).expect("notes");
    let (session, state) = session_for(&root, true);
    let plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "move_file",
        "files": [{
            "path": "notes.txt",
            "sha256": sha256_of(source),
            "edits": [{
                "startLine": 1, "startChar": 0, "endLine": 1, "endChar": 0,
                "before": "", "after": "    ", "provenance": "EXTRACTED",
            }],
        }],
        "renames": [{"from": "notes.txt", "to": "tool.py", "sha256": sha256_of(source)}],
    });
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
    assert_eq!(regressions(&preview), vec!["tool.py".to_owned()]);
    assert!(root.join("notes.txt").exists() && !root.join("tool.py").exists());
}

fn create_plan(path: &str, content: &str) -> Value {
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "move_symbol",
        "files": [],
        "creates": [{"path": path, "content": content}],
    })
}

#[test]
fn a_created_file_previews_applies_and_rolls_back() {
    let root = repository("create");
    let (session, state) = session_for(&root, true);
    let content = "pub fn two() -> u32 {\n    2\n}\n";
    let plan = create_plan("src/fresh/deep/two.rs", content);
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let listed = preview
        .get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.get("path").and_then(Value::as_str))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert_eq!(listed, vec!["src/fresh/deep/two.rs"], "{preview:?}");
    assert!(!root.join("src/fresh").exists(), "preview creates nothing");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        applied
            .get("created")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "{applied:?}"
    );
    assert!(
        applied
            .get("files")
            .and_then(Value::as_array)
            .is_some_and(|files| files
                .iter()
                .any(|file| file.as_str() == Some("src/fresh/deep/two.rs"))),
        "{applied:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/fresh/deep/two.rs")).unwrap(),
        content
    );

    let rolled = session
        .call(&state, "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert!(!root.join("src/fresh/deep/two.rs").exists());
    assert!(
        !root.join("src/fresh").exists(),
        "the directories the create made are removed with it"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn a_create_can_be_applied_from_its_token_alone() {
    let root = repository("create-token");
    let (session, state) = session_for(&root, true);
    let preview = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": create_plan("src/two.rs", "pub fn two() {}\n")}),
        )
        .expect("declared tool");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert!(root.join("src/two.rs").exists());
}

#[test]
fn a_create_never_overwrites_escapes_or_breaks_syntax() {
    let root = repository("create-refused");
    let (session, state) = session_for(&root, true);
    for (plan, expected, why) in [
        (
            create_plan("src/lib.rs", "pub fn other() {}\n"),
            "INVALID_PLAN",
            "an existing path",
        ),
        (
            create_plan("../outside.rs", "pub fn other() {}\n"),
            "INVALID_PLAN",
            "a path outside the repository",
        ),
        (
            json!({
                "schemaVersion": "weavatrix.edit-plan.v1",
                "operation": "move_symbol",
                "files": [],
                "creates": [{"path": "src/two.rs"}],
            }),
            "INVALID_PLAN",
            "no content",
        ),
        (
            create_plan("src/two.rs", "pub fn two( {\n"),
            "PREVIEW_BLOCKED",
            "content that does not parse",
        ),
    ] {
        let preview = session
            .call(&state, "apply_edit_plan", &json!({"plan": plan}))
            .expect("declared tool");
        assert_eq!(status(&preview), expected, "{why}: {preview:?}");
        assert!(preview.get("confirmToken").is_none(), "{why}");
    }
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        ORIGINAL
    );
    assert!(!root.join("src/two.rs").exists());
    assert!(
        !root
            .parent()
            .is_some_and(|parent| parent.join("outside.rs").exists())
    );
}

#[test]
fn rolling_back_with_nothing_applied_is_a_status_not_a_failure() {
    let root = repository("empty-undo");
    let (session, state) = session_for(&root, true);
    let rolled = session
        .call(&state, "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "NO_CHANGE", "{rolled:?}");
}
