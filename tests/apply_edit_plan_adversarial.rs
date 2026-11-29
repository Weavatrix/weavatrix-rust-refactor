//! Adversarial checks of `apply_edit_plan`: what it repeats from a partial plan, which syntax
//! check it reports per file, what a path-only plan into a new directory is checked for, how a
//! refusal names its file and edit, and which line ending an insert is written in.
//!
//! Each scenario is rebuilt here independently of `apply_honesty.rs`, with near variants: a
//! real planner's plan instead of a hand-made one, valid code the stronger lexical checks must
//! not refuse, worktree path rules the new-directory branch must not skip, operation-form
//! plans whose refusal must name the right file, and CRLF files in more than one language.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const LIB: &str = "pub fn one() -> u32 {\n    1\n}\n";
const COMBO: &str = "pub fn combo() -> u32 {\n    7\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-apply-adv-{}-{name}", std::process::id()));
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
        .expect("a confirm token")
        .to_owned()
}

fn edit(start: (u32, u32), end: (u32, u32), before: &str, after: &str) -> Value {
    json!({
        "startLine": start.0, "startChar": start.1, "endLine": end.0, "endChar": end.1,
        "before": before, "after": after, "provenance": "EXACT_LSP",
    })
}

fn file(path: &str, contents: &str, edits: Vec<Value>) -> Value {
    json!({"path": path, "sha256": sha(contents), "edits": Value::Array(edits)})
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

fn preview(root: &Path, plan: &Value) -> Value {
    let (session, state) = session_for(root);
    call(&session, &state, &json!({"plan": plan}))
}

/// Preview, then apply with the token alone; both answers.
fn preview_and_apply(root: &Path, plan: &Value) -> (Value, Value) {
    let (session, state) = session_for(root);
    let previewed = call(&session, &state, &json!({"plan": plan}));
    assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&previewed)}),
    );
    (previewed, applied)
}

// ---------------------------------------------------------------------------------------------
// A real planner's partial plan, not a hand-made one
// ---------------------------------------------------------------------------------------------

/// `alpha` is also a field name and a struct-literal shorthand, which the rename cannot prove,
/// so the planner answers `PARTIAL` with an uncertain reference.
fn unproven_rename_repository(name: &str) -> PathBuf {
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
    root
}

#[test]
fn a_partial_rename_plan_handed_to_apply_edit_plan_previews_and_applies_as_partial() {
    let root = unproven_rename_repository("rename-partial");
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
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "first"}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(
        planned.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "the fixture must exercise a partial plan: {planned:?}"
    );
    let previewed = call(&session, &state, &json!({"plan": planned["plan"].clone()}));
    assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
    assert_eq!(
        previewed.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{previewed:?}"
    );
    assert!(
        previewed
            .get("uncertainReferenceCount")
            .and_then(Value::as_u64)
            .is_some_and(|count| count >= 1),
        "{previewed:?}"
    );
    assert!(
        previewed
            .get("next")
            .and_then(Value::as_str)
            .is_some_and(|next| next.contains("PARTIAL")),
        "{previewed:?}"
    );
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&previewed)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        applied.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{applied:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The stronger lexical checks must not refuse valid code
// ---------------------------------------------------------------------------------------------

/// Valid for `node --check`: regular expressions holding operators before closers and quotes,
/// leading-operator continuation lines, statement keywords as property names, labels.
const VALID_JS: &str = r#"export function digits(s) {
  const a = s.match(/(\d+)/);
  const b = s.split(/[=,]/);
  const c = s.replace(/\s*;/g, ';');
  const d = s.replace(/'/g, "\\'");
  const total = a
    + b
    + c;
  const e = { default: 1, if: 2, get return() { return 3; } };
  const { x = 1, ...rest } = e;
  label: for (let i = 0; i < 3; i++) { if (i) continue label; }
  return [a, b, c, d, total, x, rest];
}
export default class extends Object {}
"#;

/// Valid for Python 3.12+: star imports, walrus, one-line bodies, `for`/`while` `else`,
/// `except*`, parenthesised context managers, `match` with guards and mapping patterns,
/// bracket and backslash continuations, string continuation, PEP 701 nested quotes, PEP 695.
const VALID_PY: &str = r#"import sys
from os.path import *

value = 1
items = [1, 2, 3]


def handler(*args, key=lambda x: x, **kwargs) -> int:
    if (n := len(args)) > 2: return n
    for item in items:
        pass
    else:
        pass
    while False:
        break
    else:
        pass
    try:
        pass
    except* ValueError:
        pass
    with (
        open(__file__) as a,
        open(__file__) as b,
    ):
        pass
    match value:
        case [first, *rest] if first:
            pass
        case {"k": v, **others}:
            pass
        case _:
            pass
    total = (value
             + 1)
    total = value + \
        1
    assert total, "message"
    print(*items, sep='')
    s = 'one \
two'
    t = f"{value!r:>10}"
    u = f"{"nested"}"
    x = 1; y = 2
    return total


type Alias = list[int]


class Thing:
    attr: int

    def method[T](self, a: T) -> T:
        return a
"#;

#[test]
fn valid_javascript_is_edited_and_created_under_the_lexical_gate() {
    let root = repository("valid-js", &[("web/a.mjs", VALID_JS)]);
    let edited = plan(
        vec![file(
            "web/a.mjs",
            VALID_JS,
            vec![edit((1, 16), (1, 22), "digits", "digitz")],
        )],
        &json!({}),
    );
    let answer = preview(&root, &edited);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert_eq!(gate_name(&answer, "web/a.mjs"), "LEXICAL", "{answer:?}");
    let created = plan(
        vec![],
        &json!({"creates": [{"path": "web/b.mjs", "content": VALID_JS}]}),
    );
    let answer = preview(&root, &created);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert_eq!(gate_name(&answer, "web/b.mjs"), "LEXICAL", "{answer:?}");
}

#[test]
fn valid_modern_python_is_edited_and_created_under_the_lexical_gate() {
    let root = repository("valid-py", &[("pkg/a.py", VALID_PY)]);
    let edited = plan(
        vec![file(
            "pkg/a.py",
            VALID_PY,
            vec![edit((5, 0), (5, 5), "items", "goods")],
        )],
        &json!({}),
    );
    let answer = preview(&root, &edited);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert_eq!(gate_name(&answer, "pkg/a.py"), "LEXICAL", "{answer:?}");
    let created = plan(
        vec![],
        &json!({"creates": [{"path": "pkg/b.py", "content": VALID_PY}]}),
    );
    let answer = preview(&root, &created);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
}

#[test]
fn a_trailing_comma_in_json_is_blocked_by_the_parser() {
    let source = "{\n  \"a\": 1,\n  \"b\": 2\n}\n";
    let root = repository("json-comma", &[("cfg/a.json", source)]);
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "cfg/a.json",
                source,
                vec![edit((3, 8), (3, 8), "", ",")],
            )],
            &json!({}),
        ),
    );
    assert_eq!(status(&answer), "PREVIEW_BLOCKED", "{answer:?}");
    assert!(answer.get("confirmToken").is_none(), "{answer:?}");
    assert_eq!(gate_name(&answer, "cfg/a.json"), "PARSED", "{answer:?}");
}

#[test]
fn a_crlf_python_insert_is_written_crlf_and_still_gated() {
    let source = "def a():\r\n    return 1\r\n";
    let root = repository("crlf-py", &[("pkg/m.py", source)]);
    let (previewed, applied) = preview_and_apply(
        &root,
        &plan(
            vec![file(
                "pkg/m.py",
                source,
                vec![edit(
                    (3, 0),
                    (3, 0),
                    "",
                    "\ndef b():\n    return '''x\ny'''\n",
                )],
            )],
            &json!({}),
        ),
    );
    assert_eq!(
        gate_name(&previewed, "pkg/m.py"),
        "LEXICAL",
        "{previewed:?}"
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let written = fs::read_to_string(root.join("pkg/m.py")).expect("written");
    assert!(
        !written.replace("\r\n", "").contains('\n'),
        "no lone LF: {written:?}"
    );
}

#[test]
fn an_edit_symbol_insert_after_a_trailing_comment_keeps_a_crlf_file_crlf() {
    let source = "pub fn trailing() -> u32 { 1 } // note\r\n\r\npub fn other() -> u32 { 2 }\r\n";
    let root = repository("crlf-edit-symbol", &[("src/lib.rs", source)]);
    let (session, state) = session_for(&root);
    let planned = session
        .call(
            &state,
            "edit_symbol",
            &json!({
                "symbol": "trailing",
                "operation": "insert_after_symbol",
                "content": "\n\npub fn inserted() -> u32 {\n    5\n}",
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let previewed = call(&session, &state, &json!({"plan": planned["plan"].clone()}));
    assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&previewed)}),
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let written = fs::read_to_string(root.join("src/lib.rs")).expect("written");
    let rest = written.replace("\r\n", "");
    assert!(
        !rest.contains('\r') && !rest.contains('\n'),
        "one line ending: {written:?}"
    );
    assert!(
        written.contains("// note\r\n\r\npub fn inserted()"),
        "{written:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Path-only plans into a directory that does not exist yet
// ---------------------------------------------------------------------------------------------

fn paths_repository(name: &str) -> PathBuf {
    repository(
        name,
        &[("fixtures/combo.rs", COMBO), ("fixtures/other.rs", LIB)],
    )
}

#[test]
fn worktree_path_rules_still_refuse_at_preview_when_the_destination_directory_is_new() {
    let cases = [
        (
            "same-source-twice",
            json!({"renames": [
                {"from": "fixtures/combo.rs", "to": "n1/combo.rs", "sha256": sha(COMBO)},
                {"from": "fixtures/combo.rs", "to": "n2/combo.rs", "sha256": sha(COMBO)},
            ]}),
        ),
        (
            "rename-and-delete",
            json!({
                "renames": [{"from": "fixtures/combo.rs", "to": "n3/combo.rs", "sha256": sha(COMBO)}],
                "deletes": [{"path": "fixtures/combo.rs", "sha256": sha(COMBO)}],
            }),
        ),
        (
            "reserved",
            json!({"renames": [{"from": "fixtures/combo.rs", "to": ".weavatrix/n4/combo.rs", "sha256": sha(COMBO)}]}),
        ),
        (
            "curdir",
            json!({"renames": [{"from": "fixtures/combo.rs", "to": "./n5/combo.rs", "sha256": sha(COMBO)}]}),
        ),
        (
            "backslash",
            json!({"renames": [{"from": "fixtures/combo.rs", "to": "n6\\combo.rs", "sha256": sha(COMBO)}]}),
        ),
        (
            "colon",
            json!({"renames": [{"from": "fixtures/combo.rs", "to": "n7/a:b.rs", "sha256": sha(COMBO)}]}),
        ),
    ];
    for (name, extra) in cases {
        let root = paths_repository(&format!("rules-{name}"));
        let answer = preview(&root, &plan(vec![], &extra));
        assert_eq!(status(&answer), "INVALID_PLAN", "{name}: {answer:?}");
        assert!(answer.get("confirmToken").is_none(), "{name}: {answer:?}");
        assert!(
            answer.get("file").is_some(),
            "{name}: names a path: {answer:?}"
        );
        for directory in ["n1", "n2", "n3", "n5", "n6", "n7", ".weavatrix/n4"] {
            assert!(
                !root.join(directory).exists(),
                "{name}: preview made {directory}"
            );
        }
        assert_eq!(
            fs::read_to_string(root.join("fixtures/combo.rs")).expect("source kept"),
            COMBO
        );
    }
}

#[test]
fn a_stale_text_edit_beside_a_create_into_a_new_directory_is_named_at_preview() {
    let root = paths_repository("stale-beside-create");
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "fixtures/other.rs",
                "stale",
                vec![edit((1, 7), (1, 10), "one", "uno")],
            )],
            &json!({"creates": [{"path": "n8/a.rs", "content": "pub fn a() {}\n"}]}),
        ),
    );
    assert_eq!(status(&answer), "PREVIEW_BLOCKED", "{answer:?}");
    assert!(reason(&answer).contains("fixtures/other.rs"), "{answer:?}");
    assert!(!root.join("n8").exists());
}

#[test]
fn an_existing_destination_beside_a_new_directory_rename_is_refused_at_preview() {
    let root = paths_repository("existing-beside-new");
    let answer = preview(
        &root,
        &plan(
            vec![],
            &json!({"renames": [
                {"from": "fixtures/combo.rs", "to": "n9/combo.rs", "sha256": sha(COMBO)},
                {"from": "fixtures/other.rs", "to": "src/lib.rs", "sha256": sha(LIB)},
            ]}),
        ),
    );
    assert_eq!(status(&answer), "INVALID_PLAN", "{answer:?}");
    assert!(reason(&answer).contains("renames[1]"), "{answer:?}");
    assert!(reason(&answer).contains("src/lib.rs"), "{answer:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("kept"),
        LIB
    );
}

#[test]
fn a_destination_another_rename_moves_away_previews_and_applies() {
    let root = paths_repository("moved-away");
    let (previewed, applied) = preview_and_apply(
        &root,
        &plan(
            vec![],
            &json!({"renames": [
                {"from": "fixtures/combo.rs", "to": "n10/combo.rs", "sha256": sha(COMBO)},
                {"from": "fixtures/other.rs", "to": "fixtures/combo.rs", "sha256": sha(LIB)},
            ]}),
        ),
    );
    assert_eq!(
        previewed.get("createsDirectories"),
        Some(&json!(["n10"])),
        "{previewed:?}"
    );
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        fs::read_to_string(root.join("n10/combo.rs")).expect("moved"),
        COMBO
    );
    assert_eq!(
        fs::read_to_string(root.join("fixtures/combo.rs")).expect("moved in"),
        LIB
    );
}

#[test]
fn an_apply_into_a_new_directory_that_the_worktree_refuses_leaves_no_directory() {
    let root = paths_repository("refused-apply");
    fs::hard_link(
        root.join("fixtures/combo.rs"),
        root.join("fixtures/twin.rs"),
    )
    .expect("link");
    let (session, state) = session_for(&root);
    let previewed = call(
        &session,
        &state,
        &json!({"plan": plan(vec![], &json!({"renames": [
            {"from": "fixtures/combo.rs", "to": "n11/deep/combo.rs", "sha256": sha(COMBO)},
        ]}))}),
    );
    if status(&previewed) == "PREVIEW_OK" {
        let applied = call(
            &session,
            &state,
            &json!({"mode": "apply", "confirm_token": token(&previewed)}),
        );
        assert_ne!(status(&applied), "APPLIED", "{applied:?}");
        assert_eq!(
            applied.get("file").and_then(Value::as_str),
            Some("fixtures/combo.rs"),
            "{applied:?}"
        );
    }
    assert!(!root.join("n11").exists(), "a directory was left behind");
    assert_eq!(
        fs::read_to_string(root.join("fixtures/combo.rs")).expect("kept"),
        COMBO
    );
}

// ---------------------------------------------------------------------------------------------
// Refusals name the file and the edit, in the plan's own order
// ---------------------------------------------------------------------------------------------

#[test]
fn the_edit_index_is_the_plans_order_not_the_files() {
    let root = repository("order", &[]);
    // Edit 0 sits later in the file and is wrong; edit 1 sits earlier and is right.
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "src/lib.rs",
                LIB,
                vec![
                    edit((2, 4), (2, 5), "9", "2"),
                    edit((1, 7), (1, 10), "one", "uno"),
                ],
            )],
            &json!({}),
        ),
    );
    assert!(reason(&answer).contains("src/lib.rs, edit 0"), "{answer:?}");
    assert_eq!(answer.get("editIndex").and_then(Value::as_u64), Some(0));
    assert_eq!(answer.get("expected").and_then(Value::as_str), Some("9"));
    assert_eq!(answer.get("found").and_then(Value::as_str), Some("1"));
}

const TWO: &str = "pub fn two() -> u32 {\n    2\n}\n";

fn two_file_plan(extra: &Value) -> Value {
    plan(
        vec![
            file("src/lib.rs", LIB, vec![edit((1, 7), (1, 10), "one", "uno")]),
            file("src/two.rs", TWO, vec![edit((1, 7), (1, 10), "six", "dos")]),
        ],
        extra,
    )
}

#[test]
fn the_failing_file_is_named_in_text_and_in_operation_form() {
    let cases = [
        ("plain", json!({})),
        (
            "rename",
            json!({"renames": [{"from": "fixtures/combo.rs", "to": "src/combo.rs", "sha256": sha(COMBO)}]}),
        ),
        (
            "create-and-delete",
            json!({
                "creates": [{"path": "src/zzz.rs", "content": "pub fn z() {}\n"}],
                "deletes": [{"path": "fixtures/combo.rs", "sha256": sha(COMBO)}],
            }),
        ),
    ];
    for (name, extra) in cases {
        let root = repository(
            &format!("named-{name}"),
            &[("src/two.rs", TWO), ("fixtures/combo.rs", COMBO)],
        );
        let answer = preview(&root, &two_file_plan(&extra));
        assert_eq!(status(&answer), "INVALID_PLAN", "{name}: {answer:?}");
        assert_eq!(
            answer.get("file").and_then(Value::as_str),
            Some("src/two.rs"),
            "{name}: {answer:?}"
        );
        assert!(
            reason(&answer).contains("src/two.rs, edit 0"),
            "{name}: {answer:?}"
        );
        assert!(
            !reason(&answer).contains("src/lib.rs"),
            "{name}: {answer:?}"
        );
    }
}

#[test]
fn a_renamed_files_bad_edit_names_the_file_and_the_edit() {
    let root = repository("rename-bad-edit", &[("fixtures/combo.rs", COMBO)]);
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "fixtures/combo.rs",
                COMBO,
                vec![edit((1, 7), (1, 12), "comb0", "combi")],
            )],
            &json!({"renames": [{"from": "fixtures/combo.rs", "to": "src/combo.rs", "sha256": sha(COMBO)}]}),
        ),
    );
    assert_ne!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert!(reason(&answer).contains("combo.rs"), "{answer:?}");
    assert!(reason(&answer).contains("edit 0"), "{answer:?}");
}

#[test]
fn a_file_that_changes_after_preview_is_named_when_apply_finds_it_stale() {
    let root = repository("stale-second", &[("src/two.rs", TWO)]);
    let (session, state) = session_for(&root);
    let fresh = plan(
        vec![
            file("src/lib.rs", LIB, vec![edit((1, 7), (1, 10), "one", "uno")]),
            file("src/two.rs", TWO, vec![edit((1, 7), (1, 10), "two", "dos")]),
        ],
        &json!({}),
    );
    let previewed = call(&session, &state, &json!({"plan": fresh}));
    assert_eq!(status(&previewed), "PREVIEW_OK", "{previewed:?}");
    fs::write(root.join("src/two.rs"), "pub fn two() -> u32 {\n    3\n}\n").expect("drift");
    let applied = call(
        &session,
        &state,
        &json!({"mode": "apply", "confirm_token": token(&previewed)}),
    );
    assert_eq!(status(&applied), "STALE", "{applied:?}");
    assert!(reason(&applied).contains("src/two.rs"), "{applied:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("kept"),
        LIB
    );
}

#[test]
fn envelope_and_provenance_errors_name_the_edit_index() {
    let root = repository("envelope", &[]);
    let mut missing = edit((1, 7), (1, 10), "one", "uno");
    if let Some(object) = missing.as_object_mut() {
        object.remove("before");
    }
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "src/lib.rs",
                LIB,
                vec![
                    edit((2, 4), (2, 5), "1", "2"),
                    edit((3, 0), (3, 1), "}", "} "),
                    missing,
                ],
            )],
            &json!({}),
        ),
    );
    assert_eq!(status(&answer), "INVALID_PLAN", "{answer:?}");
    assert!(reason(&answer).contains("src/lib.rs, edit 2"), "{answer:?}");
    assert!(reason(&answer).contains("before"), "{answer:?}");

    let mut inferred = edit((1, 7), (1, 10), "one", "uno");
    inferred["provenance"] = json!("INFERRED");
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "src/lib.rs",
                LIB,
                vec![edit((2, 4), (2, 5), "1", "2"), inferred],
            )],
            &json!({}),
        ),
    );
    assert_eq!(status(&answer), "INVALID_PLAN", "{answer:?}");
    assert!(reason(&answer).contains("src/lib.rs, edit 1"), "{answer:?}");
    assert!(reason(&answer).contains("INFERRED"), "{answer:?}");
}

#[test]
fn a_range_that_splits_a_surrogate_pair_is_named() {
    let source = "pub const S: &str = \"\u{1F600}\";\n";
    let root = repository("surrogate", &[("src/emoji.rs", source)]);
    // The emoji takes UTF-16 units 21 and 22; character 22 is inside it.
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "src/emoji.rs",
                source,
                vec![edit((1, 22), (1, 23), "x", "y")],
            )],
            &json!({}),
        ),
    );
    assert_eq!(status(&answer), "INVALID_PLAN", "{answer:?}");
    assert!(
        reason(&answer).contains("src/emoji.rs, edit 0"),
        "{answer:?}"
    );
    assert_eq!(
        answer.get("cause").and_then(Value::as_str),
        Some("POSITION_OUT_OF_RANGE"),
        "{answer:?}"
    );
}

#[test]
fn an_overlap_names_both_edits_by_their_plan_index() {
    let root = repository("overlap", &[]);
    let answer = preview(
        &root,
        &plan(
            vec![file(
                "src/lib.rs",
                LIB,
                vec![
                    edit((2, 4), (2, 5), "1", "2"),
                    edit((1, 7), (1, 10), "one", "uno"),
                    edit((1, 8), (1, 9), "n", "m"),
                ],
            )],
            &json!({}),
        ),
    );
    let mut pair = [
        answer.get("editIndex").and_then(Value::as_u64),
        answer.get("relatedEditIndex").and_then(Value::as_u64),
    ];
    pair.sort_unstable();
    assert_eq!(pair, [Some(1), Some(2)], "{answer:?}");
    assert!(reason(&answer).contains("overlaps edit"), "{answer:?}");
}
