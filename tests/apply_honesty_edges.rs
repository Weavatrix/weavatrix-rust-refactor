//! `apply_edit_plan` honesty at its edges: line endings judged on the whole file, a planner's
//! own confirm token and full uncertain count, the worktree's source rules for a rename into a
//! new directory, JSON with comments, new JSON, and Python 3.12 f-strings.
//!
//! Each test reproduces a defect the adversarial review of the first honesty pass found.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const LIB: &str = "pub fn one() -> u32 {\n    1\n}\n";
const COMBO: &str = "pub fn combo() -> u32 {\n    7\n}\n";
const PKG: &str = "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n";
const CRLF: &str = "pub fn a() {}\r\npub fn b() {}\r\npub fn c() {}\r\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-edges-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(root.join("src/lib.rs"), LIB).expect("source");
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

fn sha(text: &str) -> String {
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

fn warnings(value: &Value) -> Vec<String> {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn session_for(root: &Path) -> (RefactorSession, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    (RefactorSession::new(true), engine.state().clone())
}

fn call(session: &RefactorSession, state: &RepositoryState, arguments: &Value) -> Value {
    session
        .call(state, "apply_edit_plan", arguments)
        .expect("declared tool")
}

fn token(answer: &Value) -> String {
    answer
        .get("confirmToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn edit(start: (u32, u32), end: (u32, u32), before: &str, after: &str) -> Value {
    json!({
        "startLine": start.0, "startChar": start.1, "endLine": end.0, "endChar": end.1,
        "before": before, "after": after, "provenance": "EXACT_LSP",
    })
}

fn plan(files: Vec<Value>, extra: &Value) -> Value {
    let mut plan = json!({
        "schemaVersion": "weavatrix.edit-plan.v1",
        "operation": "hand_edit",
        "files": Value::Array(files),
    });
    if let (Some(object), Some(extra)) = (plan.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    plan
}

fn file(path: &str, contents: &str, edits: Vec<Value>) -> Value {
    json!({"path": path, "sha256": sha(contents), "edits": Value::Array(edits)})
}

/// Preview, then apply with the token alone when the preview passed.
fn round(root: &Path, plan: &Value) -> (Value, Option<Value>) {
    let (session, state) = session_for(root);
    let previewed = call(&session, &state, &json!({"plan": plan}));
    if status(&previewed) != "PREVIEW_OK" {
        return (previewed, None);
    }
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&previewed)}),
    );
    (previewed, Some(applied))
}

fn applied(root: &Path, plan: &Value) -> (Value, Value) {
    let (previewed, applied) = round(root, plan);
    assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
    let applied = applied.expect("applied");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    (previewed, applied)
}

fn line_endings(answer: &Value) -> Option<&Value> {
    answer
        .get("lineEndings")
        .and_then(Value::as_array)
        .and_then(|entries| entries.first())
}

fn one_line_ending(text: &str) -> bool {
    let rest = text.replace("\r\n", "");
    !(text.contains("\r\n") && (rest.contains('\r') || rest.contains('\n')))
}

fn gate_name<'answer>(answer: &'answer Value, path: &str) -> &'answer str {
    answer
        .get("syntaxGate")
        .and_then(Value::as_array)
        .and_then(|gates| {
            gates
                .iter()
                .find(|gate| gate.get("path").and_then(Value::as_str) == Some(path))
        })
        .and_then(|gate| gate.get("gate"))
        .and_then(Value::as_str)
        .unwrap_or("missing")
}

// ---------------------------------------------------------------------------------------------
// Line endings, judged on the whole file
// ---------------------------------------------------------------------------------------------

/// v1 coordinates keep a CRLF line's '\r' in the line, so (1,14) sits between '\r' and '\n'.
/// Converting the inserted "\n" alone wrote "\r\r\n" and still left an LF line.
#[test]
fn an_insert_between_cr_and_lf_keeps_every_line_crlf() {
    let root = repository("eol-split", &[("src/crlf.rs", CRLF)]);
    let (previewed, applied) = applied(
        &root,
        &plan(
            vec![file(
                "src/crlf.rs",
                CRLF,
                vec![edit((1, 14), (1, 14), "", "\npub fn d() {}")],
            )],
            &json!({}),
        ),
    );
    assert_eq!(
        fs::read_to_string(root.join("src/crlf.rs")).expect("written"),
        "pub fn a() {}\r\npub fn d() {}\r\npub fn b() {}\r\npub fn c() {}\r\n"
    );
    for answer in [&previewed, &applied] {
        let entry = line_endings(answer).expect("lineEndings");
        assert_eq!(entry.get("eol").and_then(Value::as_str), Some("CRLF"));
        assert_eq!(entry.get("mixed").and_then(Value::as_bool), Some(false));
        assert!(
            warnings(answer)
                .iter()
                .any(|warning| warning.contains("src/crlf.rs")
                    && warning.contains("keeps one line ending")),
            "{answer:?}"
        );
    }
}

/// An edit whose range ends after a CRLF line's '\r' and drops it, while also changing the
/// line, gets its '\r' back.
#[test]
fn an_edit_that_drops_a_lines_cr_is_written_crlf() {
    let root = repository("eol-drop-cr", &[("src/crlf.rs", CRLF)]);
    let (previewed, _) = applied(
        &root,
        &plan(
            vec![file(
                "src/crlf.rs",
                CRLF,
                vec![edit((1, 0), (1, 14), "pub fn a() {}\r", "pub fn a() {} ")],
            )],
            &json!({}),
        ),
    );
    let written = fs::read_to_string(root.join("src/crlf.rs")).expect("written");
    assert_eq!(
        written,
        "pub fn a() {} \r\npub fn b() {}\r\npub fn c() {}\r\n"
    );
    assert!(line_endings(&previewed).is_some(), "{previewed:?}");
}

/// A plan that converts the whole file is honoured: its result has one line ending.
#[test]
fn an_explicit_crlf_to_lf_conversion_is_applied() {
    let source = "pub fn a() {}\r\npub fn b() {}\r\n";
    let target = "pub fn a() {}\npub fn b() {}\n";
    let root = repository("eol-convert", &[("src/conv.rs", source)]);
    let (previewed, _) = applied(
        &root,
        &plan(
            vec![file(
                "src/conv.rs",
                source,
                vec![edit((1, 0), (3, 0), source, target)],
            )],
            &json!({}),
        ),
    );
    assert_eq!(
        fs::read_to_string(root.join("src/conv.rs")).expect("written"),
        target
    );
    assert!(line_endings(&previewed).is_none(), "{previewed:?}");
}

/// An edit that changes only line endings means them: it is written as planned, and the answer
/// says the result now mixes line endings instead of claiming the file keeps one.
#[test]
fn an_edit_of_line_endings_alone_is_kept_and_the_mix_is_named() {
    let root = repository("eol-partial", &[("src/crlf.rs", CRLF)]);
    let (previewed, applied) = applied(
        &root,
        &plan(
            vec![file(
                "src/crlf.rs",
                CRLF,
                vec![edit(
                    (1, 0),
                    (3, 0),
                    "pub fn a() {}\r\npub fn b() {}\r\n",
                    "pub fn a() {}\npub fn b() {}\n",
                )],
            )],
            &json!({}),
        ),
    );
    assert_eq!(
        fs::read_to_string(root.join("src/crlf.rs")).expect("written"),
        "pub fn a() {}\npub fn b() {}\npub fn c() {}\r\n"
    );
    for answer in [&previewed, &applied] {
        let entry = line_endings(answer).expect("lineEndings");
        assert_eq!(entry.get("mixed").and_then(Value::as_bool), Some(true));
        assert_eq!(entry.get("lineEndingOnlyEdits"), Some(&json!([0])));
        assert!(
            warnings(answer)
                .iter()
                .any(|warning| warning.contains("src/crlf.rs")
                    && warning.contains("mixes line endings")
                    && !warning.contains("keeps one line ending")),
            "{answer:?}"
        );
    }
}

/// Dropping only a line's '\r' is a line-ending edit too: kept, and the mix is named.
#[test]
fn removing_a_lone_cr_is_kept_and_named() {
    let root = repository("eol-lone-cr", &[("src/crlf.rs", CRLF)]);
    let (previewed, _) = applied(
        &root,
        &plan(
            vec![file(
                "src/crlf.rs",
                CRLF,
                vec![edit((1, 0), (1, 14), "pub fn a() {}\r", "pub fn a() {}")],
            )],
            &json!({}),
        ),
    );
    let written = fs::read_to_string(root.join("src/crlf.rs")).expect("written");
    assert!(
        !one_line_ending(&written),
        "written as planned: {written:?}"
    );
    assert_eq!(
        line_endings(&previewed).and_then(|entry| entry.get("mixed")),
        Some(&json!(true)),
        "{previewed:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// A planner's own token and its full uncertain count
// ---------------------------------------------------------------------------------------------

/// `change_signature` lists at most 200 unproven call sites but counts all 210.
#[test]
fn the_apply_answer_repeats_a_planners_full_uncertain_count() {
    let mut caller =
        String::from("import { compute } from './core.js';\n\nexport function run() {\n");
    for _ in 0..210 {
        caller.push_str("  compute(1);\n");
    }
    caller.push_str("}\n");
    let root = repository(
        "count",
        &[
            (
                "src/core.js",
                "export function compute(alpha) {\n  return alpha * 2;\n}\n",
            ),
            ("src/caller.js", &caller),
            ("package.json", PKG),
        ],
    );
    let (session, state) = session_for(&root);
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == "compute"
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.js")
        })
        .map(|node| node.id.as_str().to_owned())
        .expect("compute is in the graph");
    let planned = session
        .call(
            &state,
            "change_signature",
            &json!({"symbol": id, "operation": {"kind": "add_parameter", "name": "beta"}}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let total = planned
        .get("uncertainCount")
        .and_then(Value::as_u64)
        .expect("uncertainCount");
    assert_eq!(total, 210, "{planned:?}");
    let previewed = call(&session, &state, &json!({"plan": planned["plan"].clone()}));
    assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&previewed)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    for answer in [&previewed, &applied] {
        assert_eq!(
            answer
                .get("uncertainReferenceCount")
                .and_then(Value::as_u64),
            Some(total),
            "{:?}",
            answer.get("uncertainReferenceCount")
        );
        assert_eq!(
            answer.get("uncertainReferencesTruncated"),
            Some(&json!(true))
        );
        assert_eq!(
            answer.get("completeness").and_then(Value::as_str),
            Some("PARTIAL")
        );
    }
}

/// `alpha` is also a field and a struct shorthand, so `rename_symbol`'s plan is PARTIAL.
fn unproven_rename(name: &str) -> (PathBuf, RefactorSession, RepositoryState, String) {
    let root = repository(
        name,
        &[
            (
                "src/core.rs",
                "pub fn alpha(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::alpha;\n\npub struct Holder {\n    pub alpha: fn(u32) -> u32,\n}\n\npub fn run() -> u32 {\n    alpha(1)\n}\n\npub fn held() -> Holder {\n    Holder { alpha }\n}\n",
            ),
        ],
    );
    fs::write(root.join("src/lib.rs"), "pub mod core;\npub mod caller;\n").expect("lib");
    let (session, state) = session_for(&root);
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == "alpha"
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
        .expect("alpha is in the graph");
    (root, session, state, id)
}

fn assert_partial(applied: &Value, how: &str) {
    assert_eq!(status(applied), "APPLIED", "{how}: {applied:?}");
    assert_eq!(
        applied.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{how}: {applied:?}"
    );
    assert!(
        applied
            .get("uncertainReferenceCount")
            .and_then(Value::as_u64)
            .is_some_and(|count| count > 0),
        "{how}: {applied:?}"
    );
    assert!(
        applied
            .get("next")
            .and_then(Value::as_str)
            .is_some_and(|next| next.contains("PARTIAL")),
        "{how}: {applied:?}"
    );
}

#[test]
fn a_planner_issued_token_for_a_partial_plan_applies_as_partial() {
    let (_root, session, state, id) = unproven_rename("token-partial");
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "first"}),
        )
        .expect("declared tool");
    assert_eq!(
        planned.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{planned:?}"
    );
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&planned)}),
    );
    assert_partial(&applied, "apply_edit_plan with rename_symbol's token");
}

#[test]
fn rename_symbols_own_apply_of_a_partial_plan_reads_partial() {
    let (_root, session, state, id) = unproven_rename("rename-apply-partial");
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "first"}),
        )
        .expect("declared tool");
    let applied = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "first", "mode": "apply",
                    "confirm_token": token(&planned)}),
        )
        .expect("declared tool");
    assert_partial(&applied, "rename_symbol mode=apply");
}

#[test]
fn rename_related_tokens_carry_a_partial_plan_to_either_apply() {
    for own in [false, true] {
        let (_root, session, state, id) =
            unproven_rename(if own { "related-own" } else { "related-token" });
        let renames = json!([{"symbol": id, "new_name": "first"}]);
        let previewed = session
            .call(
                &state,
                "rename_related_symbols",
                &json!({"renames": renames}),
            )
            .expect("declared tool");
        assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
        assert_eq!(
            previewed.get("completeness").and_then(Value::as_str),
            Some("PARTIAL"),
            "{previewed:?}"
        );
        let applied = if own {
            session
                .call(
                    &state,
                    "rename_related_symbols",
                    &json!({"renames": renames, "mode": "apply",
                            "confirm_token": token(&previewed)}),
                )
                .expect("declared tool")
        } else {
            call(
                &session,
                &state,
                &json!({"mode": "apply", "confirm_token": token(&previewed)}),
            )
        };
        assert_partial(
            &applied,
            if own {
                "rename_related_symbols mode=apply"
            } else {
                "apply_edit_plan with rename_related's token"
            },
        );
    }
}

// ---------------------------------------------------------------------------------------------
// A rename into a new directory meets the worktree's source rules at preview
// ---------------------------------------------------------------------------------------------

fn refused_at_preview(root: &Path, rename: &Value, cause: &str) {
    let (session, state) = session_for(root);
    let previewed = call(&session, &state, &json!({"plan": rename}));
    assert_ne!(status(&previewed), "PREVIEW_OK", "{cause}: {previewed:?}");
    assert!(
        previewed.get("confirmToken").is_none(),
        "{cause}: {previewed:?}"
    );
    assert!(
        reason(&previewed).contains("fixtures/combo.rs"),
        "{cause}: the refusal names the source: {previewed:?}"
    );
    assert!(
        !reason(&previewed).contains("n1.combo.rs"),
        "{cause}: the stand-in destination never leaks: {previewed:?}"
    );
    assert!(
        !root.join("n1").exists(),
        "{cause}: preview creates nothing"
    );
}

#[test]
fn a_read_only_or_hard_linked_source_into_a_new_directory_is_refused_at_preview() {
    let rename = plan(
        vec![],
        &json!({"renames": [{"from": "fixtures/combo.rs", "to": "n1/combo.rs", "sha256": sha(COMBO)}]}),
    );

    let linked = repository("hardlink", &[("fixtures/combo.rs", COMBO)]);
    fs::hard_link(
        linked.join("fixtures/combo.rs"),
        linked.join("fixtures/twin.rs"),
    )
    .expect("link");
    refused_at_preview(&linked, &rename, "hard-linked");

    let read_only = repository("read-only", &[("fixtures/combo.rs", COMBO)]);
    let target = read_only.join("fixtures/combo.rs");
    let mut permissions = fs::metadata(&target).expect("metadata").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&target, permissions).expect("read-only");
    let outcome = std::panic::catch_unwind(|| refused_at_preview(&read_only, &rename, "read-only"));
    let mut permissions = fs::metadata(&target).expect("metadata").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    let _ = fs::set_permissions(&target, permissions);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }

    // The same rename from an ordinary source still previews and applies.
    let plain = repository("plain-source", &[("fixtures/combo.rs", COMBO)]);
    let (previewed, _) = applied(&plain, &rename);
    assert_eq!(previewed.get("createsDirectories"), Some(&json!(["n1"])));
    assert_eq!(
        fs::read_to_string(plain.join("n1/combo.rs")).expect("moved"),
        COMBO
    );
}

// ---------------------------------------------------------------------------------------------
// JSON with comments, new JSON, Python f-strings
// ---------------------------------------------------------------------------------------------

/// TypeScript reads tsconfig.json as JSON with comments; a `.jsonc` file says so in its name.
#[test]
fn a_comment_added_to_jsonc_or_tsconfig_is_parsed_not_refused() {
    for (path, source, at) in [
        ("cfg/settings.jsonc", "{\n  \"a\": 1\n}\n", 2),
        (
            "tsconfig.json",
            "{\n  \"compilerOptions\": {\n    \"strict\": true\n  }\n}\n",
            3,
        ),
        (".vscode/settings.json", "{\n  \"a\": 1\n}\n", 2),
    ] {
        let root = repository(&format!("jsonc-{}", path.len()), &[(path, source)]);
        let (previewed, _) = applied(
            &root,
            &plan(
                vec![file(
                    path,
                    source,
                    vec![edit((at, 0), (at, 0), "", "  // a note\n")],
                )],
                &json!({}),
            ),
        );
        assert_eq!(
            gate_name(&previewed, path),
            "PARSED",
            "{path}: {previewed:?}"
        );
    }
}

/// A comment in a file read as strict JSON is still a break.
#[test]
fn a_comment_added_to_a_strict_json_file_is_still_refused() {
    let source = "{\n  \"a\": 1\n}\n";
    let root = repository("strict-json", &[("cfg/app.json", source)]);
    let (previewed, _) = round(
        &root,
        &plan(
            vec![file(
                "cfg/app.json",
                source,
                vec![edit((2, 0), (2, 0), "", "  // a note\n")],
            )],
            &json!({}),
        ),
    );
    assert_eq!(status(&previewed), "PREVIEW_BLOCKED", "{previewed:?}");
    assert_eq!(gate_name(&previewed, "cfg/app.json"), "PARSED");
}

/// No JSON dialect accepts a missing comma, so a file a plan creates with one is refused
/// rather than passed on the lexical check's word.
#[test]
fn a_created_json_file_that_no_json_dialect_accepts_is_blocked() {
    let root = repository("json-create", &[]);
    let (previewed, _) = round(
        &root,
        &plan(
            vec![],
            &json!({"creates": [{"path": "web/package.json",
                                  "content": "{\"name\": \"x\" \"version\": \"1.0.0\"}\n"}]}),
        ),
    );
    assert_eq!(status(&previewed), "PREVIEW_BLOCKED", "{previewed:?}");
    assert!(previewed.get("confirmToken").is_none(), "{previewed:?}");
    assert_eq!(gate_name(&previewed, "web/package.json"), "PARSED");
    assert!(!root.join("web").exists(), "nothing was created");
}

/// PEP 701 (Python 3.12): a replacement field of a single-quoted f-string may span lines.
#[test]
fn a_python_312_multi_line_f_string_is_not_refused() {
    let root = repository("fstring", &[]);
    let (previewed, _) = applied(
        &root,
        &plan(
            vec![],
            &json!({"creates": [{"path": "pkg/f.py",
                                  "content": "value = 1\ngreeting = f\"{\n    value\n}\"\n"}]}),
        ),
    );
    assert_eq!(
        gate_name(&previewed, "pkg/f.py"),
        "LEXICAL",
        "{previewed:?}"
    );
}
