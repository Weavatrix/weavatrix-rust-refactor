//! The completeness and provenance labels of the planners that delete, extract or rewrite code:
//! `edit_symbol`, `organize_imports`, `extract_window`, `extract_duplicate`,
//! `share_method_body`, `delete_closure` and `remove_duplicates`.
//!
//! Each label is decided from evidence. `COMPLETE` means every claim the plan makes is proven —
//! graph edges, parser ranges, the repository-wide name net, and a real parse of every edited
//! file (Rust, by `syn`) — and nothing the plan leaves behind is unexplained. Every open point is
//! a warning code, and any one of them makes the plan `PARTIAL`.
//!
//! One rule for the languages only the lexical gate checks (JavaScript, TypeScript, Python): the
//! plan is `PARTIAL` and warns `SYNTAX_CHECK_LEXICAL_ONLY`. The planners that only extract Rust
//! never plan those languages at all.
//!
//! For each planner there is a genuinely `COMPLETE` plan, a plan that must be `PARTIAL` or a
//! verdict that must be `UNPROVEN`, and the lexical-gate case.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-audit-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    if !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    root
}

fn open(root: &Path) -> RepositoryState {
    Weavatrix::open(root)
        .expect("repository opens")
        .state()
        .clone()
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let state = open(root);
    let answer = RefactorSession::read_only()
        .call(&state, tool, arguments)
        .expect("declared tool");
    let _ = fs::remove_dir_all(root);
    answer
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn warnings(value: &Value) -> Vec<String> {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn has_warning(value: &Value, warning: &str) -> bool {
    warnings(value).iter().any(|found| found == warning)
}

/// Every edit's provenance in a planned answer.
fn provenances(answer: &Value) -> Vec<String> {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|file| file.get("edits").and_then(Value::as_array))
        .flatten()
        .filter_map(|edit| edit.get("provenance").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect()
}

/// A genuinely complete plan: `PLANNED`, `COMPLETE`, and no warning left to name an open point.
fn assert_complete(answer: &Value) {
    assert_eq!(status(answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(answer), "COMPLETE", "{answer:?}");
    assert!(warnings(answer).is_empty(), "{answer:?}");
}

/// Plans with `tool`, asserts the plan is genuinely complete, applies it, and builds the result:
/// a `COMPLETE` label that does not compile would be the very claim this file exists to refuse.
fn complete_and_compiles(root: &Path, tool: &str, arguments: &Value) -> Value {
    let state = open(root);
    let session = RefactorSession::new(true);
    let answer = session
        .call(&state, tool, arguments)
        .expect("declared tool");
    assert_complete(&answer);
    let plan = answer.get("plan").cloned().expect("plan");
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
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
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let output = std::process::Command::new("cargo")
        .args(["check", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo check");
    assert!(
        output.status.success(),
        "{answer:?}\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_dir_all(root);
    answer
}

/// A plan the lexical gate alone checked: `PARTIAL`, and the warning says so.
fn assert_lexical_only(answer: &Value) {
    assert_eq!(status(answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(answer), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(answer, "SYNTAX_CHECK_LEXICAL_ONLY"),
        "{answer:?}"
    );
}

/// The id of the declaration named `label` in `file`.
fn node_id(root: &Path, file: &str, label: &str) -> String {
    let state = open(root);
    let found = state.graph().nodes().iter().find(|node| {
        matches!(node.kind, NodeKind::Function | NodeKind::Method)
            && node.label.trim_end_matches("()") == label
            && node.span.as_ref().is_some_and(|span| span.file == file)
    });
    let Some(node) = found else {
        panic!("{label} is not in the graph of {file}");
    };
    node.id.as_str().to_owned()
}

fn file_id(root: &Path, file: &str) -> String {
    let state = open(root);
    let Some(node) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| node.kind == NodeKind::File && node.label.replace('\\', "/") == file)
    else {
        panic!("{file} is not in the graph");
    };
    node.id.as_str().to_owned()
}

// ---------------------------------------------------------------------------------------------
// edit_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn edit_symbol_a_parsed_rust_insertion_is_complete() {
    let root = repository(
        "edit-complete",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", "pub fn value() -> u32 {\n    1\n}\n"),
        ],
    );
    complete_and_compiles(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "value",
            "operation": "insert_after_symbol",
            "content": "\n\npub fn added() -> u32 {\n    2\n}\n",
        }),
    );
}

#[test]
fn edit_symbol_a_signature_change_with_an_unexplained_caller_is_partial() {
    let root = repository(
        "edit-partial",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn value() -> u32 {\n    1\n}\n"),
            (
                "src/b.rs",
                "pub fn check() -> bool {\n    assert!(crate::a::value() > 0);\n    true\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "value",
            "operation": "replace_symbol_body",
            "content": "pub fn value(scale: u32) -> u32 {\n    scale\n}",
        }),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "SIGNATURE_CHANGED"), "{answer:?}");
    let uncertain = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        uncertain
            .iter()
            .any(|row| row.get("file").and_then(Value::as_str) == Some("src/b.rs")),
        "the caller inside assert! is named: {answer:?}"
    );
}

#[test]
fn edit_symbol_a_javascript_result_only_the_lexical_gate_checked_is_partial() {
    let root = repository(
        "edit-lexical",
        &[(
            "scripts/a.mjs",
            "export function add(a, b) {\n  return a + b\n}\n",
        )],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "add",
            "operation": "replace_symbol_body",
            "content": "export function add(a, b) {\n  return b + a\n}",
        }),
    );
    assert_lexical_only(&answer);
    assert_eq!(
        answer.get("syntaxCheck").and_then(Value::as_str),
        Some("LEXICAL"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// organize_imports
// ---------------------------------------------------------------------------------------------

const ORGANIZE_LIB: &str = "pub mod a;\npub mod b;\n";
const ORGANIZE_B: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn two() -> u32 {\n    2\n}\n\npub fn three() -> u32 {\n    3\n}\n";

#[test]
fn organize_imports_a_parsed_rust_removal_is_complete() {
    let root = repository(
        "organize-complete",
        &[
            ("src/lib.rs", ORGANIZE_LIB),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, two};\n\npub fn run() -> u32 {\n    one()\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["two"])), "{answer:?}");
    // The use tree is read by `syn`, so the edit is extracted, not a lexical match.
    assert_eq!(provenances(&answer), ["EXTRACTED"], "{answer:?}");
}

#[test]
fn organize_imports_keeps_a_binding_a_macro_defined_in_another_file_expands_to() {
    let root = repository(
        "organize-macro",
        &[
            (
                "src/lib.rs",
                "#[macro_use]\nmod macros;\npub mod a;\npub mod b;\n",
            ),
            (
                "src/macros.rs",
                "macro_rules! call_two {\n    () => {\n        two()\n    };\n}\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\n\npub fn run() -> u32 {\n    one() + call_two!()\n}\n",
            ),
        ],
    );
    // The binding the macro needs stays; the plan that removes only `three` is complete and
    // still builds.
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    let removed = answer.get("removed").cloned().unwrap_or_default();
    assert_eq!(removed, json!(["three"]), "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertain"));
    assert!(
        uncertain.contains("two") && uncertain.contains("macro"),
        "the binding the macro expands to is reported, not removed: {answer:?}"
    );
}

#[test]
fn organize_imports_a_python_removal_only_the_lexical_gate_checked_is_partial() {
    let root = repository(
        "organize-lexical",
        &[(
            "scripts/tool.py",
            "from os import sep, getcwd\n\nprint(getcwd())\n",
        )],
    );
    let answer = call(
        &root,
        "organize_imports",
        &json!({"file": "scripts/tool.py"}),
    );
    assert_lexical_only(&answer);
    assert!(
        !has_warning(&answer, "OCCURRENCE_COUNTED_WITHIN_FILE"),
        "the warning claimed a limit the per-scope count no longer has: {answer:?}"
    );
    assert_eq!(provenances(&answer), ["LEXICAL_EXACT"], "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// delete_closure
// ---------------------------------------------------------------------------------------------

const CLOSURE_A: &str = "fn unused_helper() -> u32 {\n    inner()\n}\n\nfn inner() -> u32 {\n    2\n}\n\npub fn other() -> u32 {\n    3\n}\n";

#[test]
fn delete_closure_a_proven_rust_closure_is_complete() {
    let root = repository(
        "closure-complete",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", CLOSURE_A)],
    );
    let answer = complete_and_compiles(
        &root,
        "delete_closure",
        &json!({"symbol": "unused_helper", "scope": "exclusive"}),
    );
    let deleted = format!("{:?}", answer.get("deleted"));
    assert!(
        deleted.contains("unused_helper") && deleted.contains("inner"),
        "{answer:?}"
    );
}

#[test]
fn delete_closure_connected_callers_left_behind_keep_the_plan_partial() {
    let root = repository(
        "closure-affected",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "fn target() -> u32 {\n    1\n}\n\nfn referrer() -> u32 {\n    target()\n}\n\npub fn top() -> u32 {\n    referrer()\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "target", "scope": "connected"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "AFFECTED_USES_REMAIN"), "{answer:?}");
}

#[test]
fn delete_closure_a_comment_naming_the_deleted_symbol_keeps_the_plan_partial() {
    let root = repository(
        "closure-comment",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", CLOSURE_A),
            (
                "src/b.rs",
                "// unused_helper used to live next door.\npub fn b() {}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "unused_helper", "scope": "exclusive"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "UNCERTAIN_TEXT"), "{answer:?}");
}

#[test]
fn delete_closure_an_exclusive_file_delete_named_by_a_string_is_unproven() {
    let root = repository(
        "closure-file-string",
        &[
            (
                "src/orphan.js",
                "export function orphan() {\n  return 1\n}\n",
            ),
            ("src/loader.js", "export const plugins = [\"orphan\"]\n"),
        ],
    );
    let id = file_id(&root, "src/orphan.js");
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": id, "scope": "exclusive"}),
    );
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn delete_closure_an_exclusive_rust_file_delete_its_parent_declares_is_not_planned() {
    let root = repository(
        "closure-file-mod",
        &[
            (
                "src/lib.rs",
                "mod gone;\n\npub fn keep() -> u32 {\n    1\n}\n",
            ),
            ("src/gone.rs", "pub fn gone_value() -> u32 {\n    2\n}\n"),
        ],
    );
    let id = file_id(&root, "src/gone.rs");
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": id, "scope": "exclusive"}),
    );
    assert!(
        matches!(status(&answer), "UNPROVEN" | "BLOCKED"),
        "deleting the file leaves `mod gone;` behind: {answer:?}"
    );
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn delete_closure_a_javascript_closure_only_the_lexical_gate_checked_is_partial() {
    let root = repository(
        "closure-lexical",
        &[(
            "src/service.js",
            "function unusedHelper() {\n  return inner()\n}\n\nfunction inner() {\n  return 2\n}\n\nexport function other() {\n  return 3\n}\n",
        )],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "unusedHelper", "scope": "exclusive"}),
    );
    assert_lexical_only(&answer);
    for stale in ["GRAPH_PROVEN_USES_ONLY", "NAME_OCCURRENCES_CHECKED"] {
        assert!(!has_warning(&answer, stale), "{answer:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// remove_duplicates
// ---------------------------------------------------------------------------------------------

const TWICE: &str = "fn twice(x: u32) -> u32 {\n    x * 2\n}\n";

fn twice_files<'a>(extra: &'a [(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut files = vec![
        ("src/lib.rs", "pub mod one;\npub mod two;\npub mod three;\n"),
        (
            "src/one.rs",
            "fn twice(x: u32) -> u32 {\n    x * 2\n}\n\npub fn run() -> u32 {\n    twice(2)\n}\n",
        ),
        ("src/two.rs", TWICE),
    ];
    files.extend_from_slice(extra);
    files
}

#[test]
fn remove_duplicates_a_proven_rust_removal_is_complete() {
    let files = twice_files(&[("src/three.rs", "pub fn three() {}\n")]);
    let root = repository("dupes-complete", &files);
    let answer = complete_and_compiles(&root, "remove_duplicates", &json!({}));
    let deleted = format!("{:?}", answer.get("deleted"));
    assert!(deleted.contains("src/two.rs"), "{answer:?}");
}

#[test]
fn remove_duplicates_a_selected_copy_kept_for_want_of_proof_is_unproven() {
    let files = twice_files(&[(
        "src/three.rs",
        "pub fn table() -> &'static str {\n    \"twice\"\n}\n",
    )]);
    let root = repository("dupes-unproven", &files);
    let id = node_id(&root, "src/two.rs", "twice");
    let answer = call(&root, "remove_duplicates", &json!({"symbol": id}));
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let kept = format!("{:?}", answer.get("kept"));
    assert!(kept.contains("unproven"), "{answer:?}");
}

#[test]
fn remove_duplicates_a_javascript_removal_only_the_lexical_gate_checked_is_partial() {
    let root = repository(
        "dupes-lexical",
        &[
            (
                "scripts/one.mjs",
                "function fmt(x) {\n  return x + 1\n}\n\nexport function runOne() {\n  return fmt(1)\n}\n",
            ),
            ("scripts/two.mjs", "function fmt(x) {\n  return x + 1\n}\n"),
        ],
    );
    let answer = call(&root, "remove_duplicates", &json!({}));
    assert_lexical_only(&answer);
    assert!(!has_warning(&answer, "INDEXED_FILES_ONLY"), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// extract_duplicate
// ---------------------------------------------------------------------------------------------

fn extract_files<'a>(body: &'a str, alpha: &'a str, beta: &'a str) -> Vec<(&'a str, String)> {
    vec![
        ("src/lib.rs", "pub mod alpha;\npub mod beta;\n".to_owned()),
        (
            "src/alpha.rs",
            format!(
                "{alpha}fn cap(x: u32) -> u32 {{\n    {body}\n}}\n\npub fn alpha_run() -> u32 {{\n    cap(1)\n}}\n"
            ),
        ),
        (
            "src/beta.rs",
            format!(
                "{beta}fn cap(x: u32) -> u32 {{\n    {body}\n}}\n\npub fn beta_run() -> u32 {{\n    cap(2)\n}}\n"
            ),
        ),
    ]
}

fn extract_repository(name: &str, files: &[(&str, String)]) -> PathBuf {
    let borrowed = files
        .iter()
        .map(|(path, text)| (*path, text.as_str()))
        .collect::<Vec<_>>();
    repository(name, &borrowed)
}

#[test]
fn extract_duplicate_a_family_without_method_calls_is_complete() {
    let root = extract_repository("extract-complete", &extract_files("x + 1", "", ""));
    complete_and_compiles(&root, "extract_duplicate", &json!({}));
}

/// Neither module imports anything: the traits a method call may resolve through are the
/// prelude's in both, compared exactly, not by name.
#[test]
fn extract_duplicate_a_method_call_where_no_import_is_read_by_name_is_complete() {
    let root = extract_repository("extract-no-imports", &extract_files("x.min(10)", "", ""));
    complete_and_compiles(&root, "extract_duplicate", &json!({}));
    let standard = "use std::fmt;\nuse std::collections::HashMap;\n\n";
    let root = extract_repository(
        "extract-std-imports",
        &extract_files("x.min(10)", standard, standard),
    );
    let answer = call(&root, "extract_duplicate", &json!({}));
    assert_complete(&answer);
}

/// `use crate::beta::beta_run;` is taken for no trait because its name is `lower_case`.
#[test]
fn extract_duplicate_a_method_call_matched_through_trait_imports_by_name_is_partial() {
    let root = extract_repository(
        "extract-partial",
        &extract_files("x.min(10)", "use crate::beta::beta_run;\n\n", ""),
    );
    let answer = call(&root, "extract_duplicate", &json!({}));
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(&answer, "TRAIT_IMPORTS_MATCHED_BY_NAME"),
        "{answer:?}"
    );
}

#[test]
fn extract_duplicate_a_selected_family_whose_names_differ_by_module_is_unproven() {
    let root = extract_repository(
        "extract-unproven",
        &extract_files(
            "x.min(LIMIT)",
            "const LIMIT: u32 = 10;\n\n",
            "const LIMIT: u32 = 99;\n\n",
        ),
    );
    let id = node_id(&root, "src/alpha.rs", "cap");
    let answer = call(&root, "extract_duplicate", &json!({"symbol": id}));
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn extract_duplicate_never_plans_a_language_only_the_lexical_gate_checks() {
    let body = "function cap(x) {\n  return x + 1\n}\n";
    let root = repository(
        "extract-lexical",
        &[
            (
                "scripts/a.mjs",
                &format!("{body}\nexport function runA() {{\n  return cap(1)\n}}\n"),
            ),
            (
                "scripts/b.mjs",
                &format!("{body}\nexport function runB() {{\n  return cap(2)\n}}\n"),
            ),
        ],
    );
    let answer = call(&root, "extract_duplicate", &json!({}));
    assert_ne!(status(&answer), "PLANNED", "{answer:?}");
    assert_ne!(completeness(&answer), "COMPLETE", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// extract_window
// ---------------------------------------------------------------------------------------------

fn window_function(name: &str, second: &str, tail: &str) -> String {
    format!(
        "pub fn {name}(a: u32, b: u32) -> u32 {{\n    let x: u32 = a + b;\n    let y: u32 = {second};\n    let z: u32 = y + 3;\n    let w: u32 = z * 4;\n    w + {tail}\n}}\n"
    )
}

#[test]
fn extract_window_a_typed_window_without_method_calls_is_complete() {
    let source = format!(
        "{}\n{}",
        window_function("first", "x * 2", "1"),
        window_function("second", "x * 2", "2")
    );
    let root = repository(
        "window-complete",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
    );
    complete_and_compiles(&root, "extract_window", &json!({}));
}

/// Neither module imports anything, so their traits are compared exactly.
#[test]
fn extract_window_a_method_call_shared_across_modules_without_imports_is_complete() {
    let first = window_function("first", "x.pow(2)", "1");
    let second = window_function("second", "x.pow(2)", "2");
    let root = repository(
        "window-no-imports",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", &first),
            ("src/b.rs", &second),
        ],
    );
    complete_and_compiles(&root, "extract_window", &json!({}));
}

/// `use crate::b::second;` in `a` is taken for no trait because its name is `lower_case`.
#[test]
fn extract_window_a_method_call_shared_across_modules_is_partial() {
    let first = format!(
        "use crate::b::second;\n\n{}",
        window_function("first", "x.pow(2)", "1")
    );
    let second = window_function("second", "x.pow(2)", "2");
    let root = repository(
        "window-partial",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", &first),
            ("src/b.rs", &second),
        ],
    );
    let answer = call(&root, "extract_window", &json!({}));
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(&answer, "TRAIT_IMPORTS_MATCHED_BY_NAME"),
        "{answer:?}"
    );
    assert!(!has_warning(&answer, "EXPLICIT_TYPES_ONLY"), "{answer:?}");
}

#[test]
fn extract_window_a_selected_window_with_an_untyped_binding_is_unproven() {
    // `x` comes from outside the window and has no written type.
    let untyped = |name: &str, op: &str, tail: &str| {
        format!(
            "pub fn {name}(a: u32, b: u32) -> u32 {{\n    let x = a {op} b;\n    let y: u32 = x * 2;\n    let z: u32 = y + 3;\n    let w: u32 = z * 4;\n    let v: u32 = w + x;\n    v + {tail}\n}}\n"
        )
    };
    let source = format!(
        "{}\n{}",
        untyped("first", "+", "1"),
        untyped("second", "*", "2")
    );
    let root = repository(
        "window-unproven",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
    );
    let id = node_id(&root, "src/a.rs", "first");
    let answer = call(&root, "extract_window", &json!({"symbol": id}));
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn extract_window_never_plans_a_language_only_the_lexical_gate_checks() {
    let function = |name: &str, tail: &str| {
        format!(
            "export function {name}(a, b) {{\n  const x = a + b\n  const y = x * 2\n  const z = y + 3\n  const w = z * 4\n  return w + {tail}\n}}\n"
        )
    };
    let source = format!("{}\n{}", function("first", "1"), function("second", "2"));
    let root = repository("window-lexical", &[("scripts/a.mjs", &source)]);
    let answer = call(&root, "extract_window", &json!({}));
    assert_ne!(status(&answer), "PLANNED", "{answer:?}");
    assert_ne!(completeness(&answer), "COMPLETE", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// share_method_body
// ---------------------------------------------------------------------------------------------

fn shape(name: &str, body: &str) -> String {
    format!(
        "pub struct {name} {{\n    pub w: u32,\n    pub h: u32,\n    pub label: String,\n}}\n\nimpl {name} {{\n    pub fn measure(&self) -> usize {{\n        {body}\n    }}\n}}\n"
    )
}

#[test]
fn share_method_body_a_field_arithmetic_body_is_complete() {
    let area = |name: &str| shape(name, "self.w * self.h").replace("-> usize", "-> u32");
    let source = format!("{}\n{}", area("A"), area("B"));
    let root = repository(
        "share-complete",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
    );
    let answer = complete_and_compiles(&root, "share_method_body", &json!({}));
    assert!(!has_warning(&answer, "FIELD_READS_ONLY"), "{answer:?}");
}

#[test]
fn share_method_body_a_method_call_resolved_in_another_module_is_partial() {
    let root = repository(
        "share-partial",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", &shape("A", "self.label.len()")),
            ("src/b.rs", &shape("B", "self.label.len()")),
        ],
    );
    let answer = call(&root, "share_method_body", &json!({}));
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(&answer, "TRAIT_IMPORTS_MATCHED_BY_NAME"),
        "{answer:?}"
    );
}

#[test]
fn share_method_body_never_plans_a_language_only_the_lexical_gate_checks() {
    let class = |name: &str| {
        format!("export class {name} {{\n  measure() {{\n    return this.w * this.h\n  }}\n}}\n")
    };
    let source = format!("{}\n{}", class("A"), class("B"));
    let root = repository("share-lexical", &[("scripts/a.mjs", &source)]);
    let answer = call(&root, "share_method_body", &json!({}));
    assert_ne!(status(&answer), "PLANNED", "{answer:?}");
    assert_ne!(completeness(&answer), "COMPLETE", "{answer:?}");
}
