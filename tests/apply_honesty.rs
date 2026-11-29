//! `apply_edit_plan` says what it checked and what the plan left open.
//!
//! Each test here is a gap an audit found: a partial plan whose preview and apply read as if it
//! were complete, a syntax gate that let balanced breakage through, a path-only plan whose
//! preview skipped the checks apply then failed on, refusals that named no file or edit, and an
//! edit that left a file with two kinds of line ending.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const ORIGINAL: &str = "pub fn one() -> u32 {\n    1\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-honesty-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/lib.rs"), ORIGINAL).expect("source");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("fixture file");
    }
    root
}

fn sha256_of(text: &str) -> String {
    weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string()
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn reason(value: &Value) -> &str {
    value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn session_for(root: &Path) -> (RefactorSession, weavatrix_rust::RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    (RefactorSession::new(true), engine.state().clone())
}

fn call(
    session: &RefactorSession,
    state: &weavatrix_rust::RepositoryState,
    arguments: &Value,
) -> Value {
    session
        .call(state, "apply_edit_plan", arguments)
        .expect("declared tool")
}

fn token(preview: &Value) -> String {
    preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("a confirm token")
        .to_owned()
}

fn edit(start: (u32, u32), end: (u32, u32), before: &str, after: &str) -> Value {
    json!({
        "startLine": start.0, "startChar": start.1, "endLine": end.0, "endChar": end.1,
        "before": before, "after": after, "provenance": "EXACT_LSP",
    })
}

fn one_file_plan(path: &str, contents: &str, edits: Vec<Value>) -> Value {
    json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [{"path": path, "sha256": sha256_of(contents), "edits": Value::Array(edits)}],
    })
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn mentions(value: &Value, key: &str, needle: &str) -> bool {
    strings(value, key).iter().any(|item| item.contains(needle))
}

// ---------------------------------------------------------------------------------------------
// The plan's completeness, uncertain references and warnings reach the agent
// ---------------------------------------------------------------------------------------------

fn noted_plan(uncertain: usize) -> Value {
    let mut plan = one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![edit((1, 7), (1, 10), "one", "uno")],
    );
    plan["completeness"] = json!("PARTIAL");
    plan["uncertainReferences"] = Value::Array(
        (0..uncertain)
            .map(|index| {
                json!({"path": "src/x.rs", "line": index + 3, "reason": "textual match not proven"})
            })
            .collect(),
    );
    plan["warnings"] = json!(["2 references unproven"]);
    plan
}

fn assert_carries_the_notes(answer: &Value, uncertain: usize) {
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{answer:?}"
    );
    assert_eq!(
        answer
            .get("uncertainReferenceCount")
            .and_then(Value::as_u64),
        Some(uncertain as u64),
        "{answer:?}"
    );
    let listed = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertainReferences");
    assert!(
        !listed.is_empty() && listed.len() <= uncertain,
        "{answer:?}"
    );
    assert_eq!(
        listed[0].get("path").and_then(Value::as_str),
        Some("src/x.rs")
    );
    assert!(
        mentions(answer, "warnings", "2 references unproven"),
        "{answer:?}"
    );
}

#[test]
fn a_partial_plan_stays_partial_through_preview_and_a_token_only_apply() {
    let root = repository("notes-token", &[]);
    let (session, state) = session_for(&root);
    let preview = call(&session, &state, &json!({"plan": noted_plan(1)}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_carries_the_notes(&preview, 1);
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_carries_the_notes(&applied, 1);
}

#[test]
fn a_partial_plan_stays_partial_when_the_plan_is_sent_again_with_the_token() {
    let root = repository("notes-plan", &[]);
    let (session, state) = session_for(&root);
    let preview = call(&session, &state, &json!({"plan": noted_plan(1)}));
    // The notes are not part of what the token proves, so a plan sent back without them still
    // applies; the answer repeats what the preview said, not what the second copy omits.
    let mut stripped = noted_plan(1);
    if let Some(object) = stripped.as_object_mut() {
        for key in ["completeness", "uncertainReferences", "warnings"] {
            object.remove(key);
        }
    }
    let applied = call(
        &session,
        &state,
        &json!({"plan": stripped, "mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_carries_the_notes(&applied, 1);
}

#[test]
fn many_uncertain_references_are_counted_in_full_and_listed_capped() {
    let root = repository("notes-cap", &[]);
    let (session, state) = session_for(&root);
    let preview = call(&session, &state, &json!({"plan": noted_plan(45)}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_carries_the_notes(&preview, 45);
    let listed = preview
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert!(listed < 45, "the list is capped: {listed}");
    assert_eq!(
        preview
            .get("uncertainReferencesTruncated")
            .and_then(Value::as_bool),
        Some(true)
    );
}

#[test]
fn a_complete_claim_that_lists_uncertain_references_is_reported_partial() {
    let root = repository("notes-contradiction", &[]);
    let (session, state) = session_for(&root);
    let mut plan = noted_plan(2);
    plan["completeness"] = json!("COMPLETE");
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_eq!(
        preview.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{preview:?}"
    );
    assert!(
        mentions(&preview, "warnings", "COMPLETE"),
        "the downgrade is explained: {preview:?}"
    );

    let mut odd = noted_plan(0);
    odd["completeness"] = json!("MOSTLY");
    let preview = call(&session, &state, &json!({"plan": odd}));
    assert_eq!(
        preview.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{preview:?}"
    );
    assert!(mentions(&preview, "warnings", "MOSTLY"), "{preview:?}");
}

#[test]
fn an_organize_imports_plan_previews_and_applies_as_partial() {
    let root = repository(
        "notes-organize",
        &[
            (
                "src/a.js",
                "import { one, two } from './lib.js';\n\n// two is mentioned here only\nexport const x = one(1);\n",
            ),
            (
                "src/lib.js",
                "export const one = (v) => v;\nexport const two = (v) => v;\n",
            ),
            (
                "package.json",
                "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
            ),
        ],
    );
    let (session, state) = session_for(&root);
    let planned = session
        .call(&state, "organize_imports", &json!({"file": "src/a.js"}))
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_eq!(
        preview.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{preview:?}"
    );
    // Whatever the planner warned about reaches the agent through the preview. The codes are
    // the planner's own (organize_imports labels from its evidence), so they are read from its
    // answer rather than spelled here.
    let planned_warnings = strings(&planned, "warnings");
    assert!(!planned_warnings.is_empty(), "{planned:?}");
    for warning in &planned_warnings {
        assert!(
            mentions(&preview, "warnings", warning),
            "`{warning}` is not carried: {preview:?}"
        );
    }
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        applied.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{applied:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The syntax gate: what it catches, and which check ran for each file
// ---------------------------------------------------------------------------------------------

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

fn blocked(root: &Path, path: &str, contents: &str, edits: Vec<Value>) -> Value {
    let (session, state) = session_for(root);
    let preview = call(
        &session,
        &state,
        &json!({"plan": one_file_plan(path, contents, edits)}),
    );
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{path}: {preview:?}");
    assert!(preview.get("confirmToken").is_none(), "{preview:?}");
    assert_eq!(regressions(&preview), vec![path.to_owned()], "{preview:?}");
    assert_eq!(
        fs::read_to_string(root.join(path)).expect("unchanged"),
        contents
    );
    preview
}

const PLAIN_MJS: &str = "export function add(a, b) {\n  const sum = a + b\n  return sum\n}\n";

#[test]
fn a_dangling_javascript_operator_is_blocked() {
    let root = repository("gate-js-operator", &[("fixtures/plain.mjs", PLAIN_MJS)]);
    blocked(
        &root,
        "fixtures/plain.mjs",
        PLAIN_MJS,
        vec![edit((2, 14), (2, 19), "a + b", "a +")],
    );
}

#[test]
fn a_raw_newline_inside_a_javascript_string_is_blocked() {
    let source = "export const greeting = 'hello world';\n";
    let root = repository("gate-js-string", &[("src/greet.ts", source)]);
    blocked(
        &root,
        "src/greet.ts",
        source,
        vec![edit((1, 30), (1, 31), " ", "\n")],
    );
}

const PLAIN_PY: &str = "def add(a, b):\n    total = a + b\n    return total\n";

#[test]
fn a_dangling_python_operator_is_blocked() {
    let root = repository("gate-py-operator", &[("pkg/plain.py", PLAIN_PY)]);
    let preview = blocked(
        &root,
        "pkg/plain.py",
        PLAIN_PY,
        vec![edit((2, 12), (2, 17), "a + b", "a +")],
    );
    assert!(reason(&preview).contains("line 2"), "{preview:?}");
}

#[test]
fn a_python_block_header_without_its_colon_is_blocked() {
    let source = "def check(x):\n    if x > 1:\n        return x\n    return 0\n";
    let root = repository("gate-py-colon", &[("pkg/check.py", source)]);
    let preview = blocked(
        &root,
        "pkg/check.py",
        source,
        vec![edit((2, 12), (2, 13), ":", "")],
    );
    assert!(reason(&preview).contains("':'"), "{preview:?}");
}

#[test]
fn inconsistent_python_tabs_and_spaces_are_blocked() {
    let source = "def check(x):\n    if x:\n        return x\n    return 0\n";
    let root = repository("gate-py-tabs", &[("pkg/tabs.py", source)]);
    let preview = blocked(
        &root,
        "pkg/tabs.py",
        source,
        vec![edit((3, 0), (3, 8), "        ", "\t")],
    );
    assert!(reason(&preview).contains("tabs and spaces"), "{preview:?}");
}

#[test]
fn json_is_parsed_and_a_balanced_break_is_blocked() {
    let source = "{\n  \"name\": \"fixture\",\n  \"version\": \"0.0.0\"\n}\n";
    let root = repository("gate-json", &[("config/app.json", source)]);
    // Removing the comma keeps every bracket balanced; only a parser sees it.
    let preview = blocked(
        &root,
        "config/app.json",
        source,
        vec![edit((2, 19), (2, 20), ",", "")],
    );
    let gates = preview.get("syntaxGate").and_then(Value::as_array);
    assert!(
        gates.is_some_and(|gates| gates.iter().any(|gate| {
            gate.get("path").and_then(Value::as_str) == Some("config/app.json")
                && gate.get("gate").and_then(Value::as_str) == Some("PARSED")
        })),
        "{preview:?}"
    );
}

fn gate_of<'answer>(answer: &'answer Value, path: &str) -> Option<&'answer Value> {
    answer
        .get("syntaxGate")
        .and_then(Value::as_array)?
        .iter()
        .find(|gate| gate.get("path").and_then(Value::as_str) == Some(path))
}

fn gate_name<'answer>(answer: &'answer Value, path: &str) -> &'answer str {
    gate_of(answer, path)
        .and_then(|gate| gate.get("gate"))
        .and_then(Value::as_str)
        .unwrap_or("missing")
}

#[test]
fn every_written_file_reports_which_check_ran_and_a_lexical_one_is_named_in_a_warning() {
    let json_file = "{\"a\": 1}\n";
    let js_file = "export const a = 1;\n";
    let py_file = "A = 1\n";
    let toml_file = "[a]\nb = 1\n";
    let commented_json = "{\n  // a comment\n  \"a\": 1,\n}\n";
    let broken_rs = "pub fn broken( {\n";
    let root = repository(
        "gate-report",
        &[
            ("cfg/a.json", json_file),
            ("web/a.mjs", js_file),
            ("pkg/a.py", py_file),
            ("cfg/a.toml", toml_file),
            ("cfg/tsconfig.json", commented_json),
            ("src/broken.rs", broken_rs),
        ],
    );
    let file = |path: &str, contents: &str, edits: Vec<Value>| json!({"path": path, "sha256": sha256_of(contents), "edits": edits});
    let plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [
            file("src/lib.rs", ORIGINAL, vec![edit((2, 4), (2, 5), "1", "2")]),
            file("cfg/a.json", json_file, vec![edit((1, 6), (1, 7), "1", "2")]),
            file("web/a.mjs", js_file, vec![edit((1, 17), (1, 18), "1", "2")]),
            file("pkg/a.py", py_file, vec![edit((1, 4), (1, 5), "1", "2")]),
            file("cfg/a.toml", toml_file, vec![edit((2, 4), (2, 5), "1", "2")]),
            file("cfg/tsconfig.json", commented_json, vec![edit((3, 7), (3, 8), "1", "2")]),
            file("src/broken.rs", broken_rs, vec![edit((1, 7), (1, 13), "broken", "fixed")]),
        ],
    });
    let (session, state) = session_for(&root);
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_eq!(gate_name(&preview, "src/lib.rs"), "PARSED", "{preview:?}");
    assert_eq!(gate_name(&preview, "cfg/a.json"), "PARSED", "{preview:?}");
    assert_eq!(gate_name(&preview, "web/a.mjs"), "LEXICAL", "{preview:?}");
    assert_eq!(gate_name(&preview, "pkg/a.py"), "LEXICAL", "{preview:?}");
    assert_eq!(gate_name(&preview, "cfg/a.toml"), "NONE", "{preview:?}");
    assert_eq!(
        gate_name(&preview, "cfg/tsconfig.json"),
        "PARSED",
        "TypeScript reads tsconfig.json as JSON with comments, and that is what parsed it: \
         {preview:?}"
    );
    assert_eq!(
        gate_name(&preview, "src/broken.rs"),
        "NONE",
        "a file that did not parse before cannot be checked for a regression: {preview:?}"
    );
    assert!(
        gate_of(&preview, "src/broken.rs")
            .and_then(|gate| gate.get("reason"))
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("before")),
        "{preview:?}"
    );
    for lexical in ["web/a.mjs", "pkg/a.py"] {
        assert!(
            strings(&preview, "warnings")
                .iter()
                .any(|warning| warning.contains(lexical) && warning.contains("lexical")),
            "{lexical} is named as lexically checked only: {preview:?}"
        );
    }
    assert!(mentions(&preview, "warnings", "cfg/a.toml"), "{preview:?}");

    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(gate_name(&applied, "web/a.mjs"), "LEXICAL", "{applied:?}");
    assert_eq!(gate_name(&applied, "src/lib.rs"), "PARSED", "{applied:?}");
}

// ---------------------------------------------------------------------------------------------
// Path-only plans into a directory that does not exist yet
// ---------------------------------------------------------------------------------------------

const COMBO: &str = "pub fn combo() -> u32 {\n    7\n}\n";
const BOM: &str = "\u{feff}pub fn bom() -> u32 {\r\n    1\r\n}\r\n";

fn path_plan(extra: &Value) -> Value {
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

fn path_repository(name: &str) -> PathBuf {
    repository(
        name,
        &[("fixtures/combo.rs", COMBO), ("fixtures/bom.rs", BOM)],
    )
}

#[test]
fn a_rename_into_a_new_directory_checks_the_source_hash_at_preview() {
    let root = path_repository("paths-hash");
    let (session, state) = session_for(&root);
    let wrong = path_plan(&json!({"renames": [{
        "from": "fixtures/combo.rs", "to": "nd7/combo.rs", "sha256": sha256_of(BOM),
    }]}));
    let preview = call(&session, &state, &json!({"plan": wrong}));
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
    assert!(preview.get("confirmToken").is_none(), "{preview:?}");
    assert!(
        reason(&preview).contains("fixtures/combo.rs"),
        "{preview:?}"
    );
    assert!(!root.join("nd7").exists(), "preview creates nothing");

    let right = path_plan(&json!({"renames": [{
        "from": "fixtures/combo.rs", "to": "nd7/deep/combo.rs", "sha256": sha256_of(COMBO),
    }]}));
    let preview = call(&session, &state, &json!({"plan": right}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_eq!(
        strings(&preview, "createsDirectories"),
        vec!["nd7".to_owned(), "nd7/deep".to_owned()],
        "{preview:?}"
    );
    assert!(!root.join("nd7").exists(), "preview creates nothing");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        strings(&applied, "createdDirectories"),
        vec!["nd7".to_owned(), "nd7/deep".to_owned()],
        "{applied:?}"
    );
    assert_eq!(
        gate_name(&applied, "nd7/deep/combo.rs"),
        "PARSED",
        "a file moved without edits is still reported under its destination: {applied:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("nd7/deep/combo.rs")).expect("moved"),
        COMBO
    );
}

#[test]
fn a_source_that_changes_after_preview_is_stale_at_apply_and_makes_no_directory() {
    let root = path_repository("paths-stale-apply");
    let (session, state) = session_for(&root);
    let plan = path_plan(&json!({"renames": [{
        "from": "fixtures/combo.rs", "to": "nd5/combo.rs", "sha256": sha256_of(COMBO),
    }]}));
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    fs::write(root.join("fixtures/combo.rs"), "pub fn changed() {}\n").expect("drift");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "STALE", "{applied:?}");
    assert!(
        reason(&applied).contains("fixtures/combo.rs"),
        "{applied:?}"
    );
    assert!(
        !root.join("nd5").exists(),
        "no directory is made for a stale plan"
    );
}

#[test]
fn a_rename_of_a_missing_source_into_a_new_directory_is_refused_at_preview() {
    let root = path_repository("paths-missing");
    let (session, state) = session_for(&root);
    let plan = path_plan(&json!({"renames": [{
        "from": "fixtures/none.rs", "to": "nd9/none.rs", "sha256": sha256_of(COMBO),
    }]}));
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "INVALID_PLAN", "{preview:?}");
    assert!(reason(&preview).contains("fixtures/none.rs"), "{preview:?}");
}

#[test]
fn a_delete_with_a_wrong_hash_beside_a_create_into_a_new_directory_is_blocked() {
    let root = path_repository("paths-delete");
    let (session, state) = session_for(&root);
    let plan = path_plan(&json!({
        "creates": [{"path": "nd8/a.rs", "content": "pub fn a() {}\n"}],
        "deletes": [{"path": "fixtures/combo.rs", "sha256": sha256_of(BOM)}],
    }));
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_BLOCKED", "{preview:?}");
    assert!(preview.get("confirmToken").is_none(), "{preview:?}");
    assert!(root.join("fixtures/combo.rs").exists());
    assert!(!root.join("nd8").exists());
}

#[test]
fn a_destination_whose_parent_is_a_file_is_refused_at_preview() {
    let root = path_repository("paths-file-parent");
    let (session, state) = session_for(&root);
    let plan = path_plan(&json!({"renames": [{
        "from": "fixtures/combo.rs", "to": "fixtures/bom.rs/combo.rs", "sha256": sha256_of(COMBO),
    }]}));
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "INVALID_PLAN", "{preview:?}");
    assert!(reason(&preview).contains("fixtures/bom.rs"), "{preview:?}");
}

// ---------------------------------------------------------------------------------------------
// Every refusal names the file, the edit and the cause
// ---------------------------------------------------------------------------------------------

fn refused(plan: &Value) -> Value {
    let root = repository(
        &format!(
            "reasons-{}",
            sha256_of(&blazingly_json::to_string(plan).unwrap_or_default())
                .get(..12)
                .unwrap_or_default()
        ),
        &[],
    );
    let (session, state) = session_for(&root);
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert!(preview.get("confirmToken").is_none(), "{preview:?}");
    assert_ne!(status(&preview), "PREVIEW_OK", "{preview:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("unchanged"),
        ORIGINAL
    );
    preview
}

fn assert_names(answer: &Value, needles: &[&str]) {
    let text = reason(answer);
    for needle in needles {
        assert!(
            text.contains(needle),
            "the reason should name {needle:?}: {answer:?}"
        );
    }
}

#[test]
fn a_before_text_mismatch_names_the_file_the_edit_and_both_texts() {
    let answer = refused(&one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![
            edit((2, 4), (2, 5), "1", "2"),
            edit((1, 7), (1, 10), "two", "uno"),
        ],
    ));
    assert_names(&answer, &["src/lib.rs", "edit 1", "\"two\"", "\"one\""]);
    assert_eq!(answer.get("editIndex").and_then(Value::as_u64), Some(1));
    assert_eq!(
        answer.get("file").and_then(Value::as_str),
        Some("src/lib.rs")
    );
}

#[test]
fn overlapping_edits_are_named() {
    let answer = refused(&one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![
            edit((1, 7), (1, 10), "one", "uno"),
            edit((1, 8), (1, 9), "n", "m"),
        ],
    ));
    assert_names(&answer, &["src/lib.rs", "overlap", "0", "1"]);
}

#[test]
fn a_range_past_the_end_of_the_file_is_named() {
    let answer = refused(&one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![edit((40, 0), (40, 1), "x", "y")],
    ));
    assert_names(&answer, &["src/lib.rs", "edit 0", "outside"]);
}

#[test]
fn a_malformed_or_uppercase_hash_is_named() {
    for hash in ["abc", &sha256_of(ORIGINAL).to_uppercase()] {
        let plan = json!({
            "schemaVersion": "weavatrix.edit-plan.v1",
            "operation": "hand_edit",
            "files": [{"path": "src/lib.rs", "sha256": hash,
                       "edits": [edit((1, 7), (1, 10), "one", "uno")]}],
        });
        let answer = refused(&plan);
        assert_names(&answer, &["src/lib.rs", "sha256", "lowercase"]);
    }
}

#[test]
fn a_path_that_leaves_the_repository_is_named() {
    let answer = refused(&one_file_plan(
        "../outside.rs",
        ORIGINAL,
        vec![edit((1, 7), (1, 10), "one", "uno")],
    ));
    assert_names(&answer, &["../outside.rs"]);
}

#[test]
fn a_duplicate_file_entry_is_named() {
    let entry = json!({"path": "src/lib.rs", "sha256": sha256_of(ORIGINAL),
                       "edits": [edit((1, 7), (1, 10), "one", "uno")]});
    let plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": [entry.clone(), entry],
    });
    assert_names(&refused(&plan), &["src/lib.rs", "duplicate"]);
}

#[test]
fn a_no_op_edit_is_named() {
    let answer = refused(&one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![edit((1, 7), (1, 10), "one", "one")],
    ));
    assert_names(&answer, &["src/lib.rs", "edit 0", "identical"]);
}

#[test]
fn a_reversed_range_is_named() {
    let answer = refused(&one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![edit((1, 10), (1, 7), "one", "uno")],
    ));
    assert_names(&answer, &["src/lib.rs", "edit 0", "precedes"]);
}

#[test]
fn a_malformed_rename_entry_names_its_index_and_field() {
    let plan = path_plan(&json!({"renames": [
        {"from": "src/lib.rs", "to": "src/two.rs", "sha256": sha256_of(ORIGINAL)},
        {"from": "src/lib.rs", "to": "src/three.rs"},
    ]}));
    assert_names(&refused(&plan), &["renames[1]", "sha256"]);
}

// ---------------------------------------------------------------------------------------------
// Line endings
// ---------------------------------------------------------------------------------------------

#[test]
fn an_lf_insert_into_a_crlf_file_is_written_with_crlf_and_reported() {
    let source = "\u{feff}pub fn one() -> u32 {\r\n    1\r\n}\r\n\r\npub fn two() -> u32 {\r\n    2\r\n}\r\n";
    let root = repository("eol-crlf", &[("src/crlf.rs", source)]);
    let (session, state) = session_for(&root);
    let plan = one_file_plan(
        "src/crlf.rs",
        source,
        vec![edit((5, 0), (5, 0), "", "#[inline]\n#[must_use]\n")],
    );
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let endings = preview
        .get("lineEndings")
        .and_then(Value::as_array)
        .expect("lineEndings");
    assert_eq!(
        endings[0].get("path").and_then(Value::as_str),
        Some("src/crlf.rs")
    );
    assert_eq!(endings[0].get("eol").and_then(Value::as_str), Some("CRLF"));
    assert!(mentions(&preview, "warnings", "src/crlf.rs"), "{preview:?}");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let written = fs::read_to_string(root.join("src/crlf.rs")).expect("written");
    assert!(written.contains("#[inline]\r\n#[must_use]\r\npub fn two"));
    assert_eq!(
        written.matches('\n').count(),
        written.matches("\r\n").count(),
        "no lone LF: {written:?}"
    );
}

#[test]
fn a_crlf_insert_into_an_lf_file_is_written_with_lf() {
    let root = repository("eol-lf", &[]);
    let (session, state) = session_for(&root);
    let plan = one_file_plan(
        "src/lib.rs",
        ORIGINAL,
        vec![edit((1, 0), (1, 0), "", "/// One.\r\n")],
    );
    let preview = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&preview)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("written"),
        format!("/// One.\n{ORIGINAL}")
    );
}
