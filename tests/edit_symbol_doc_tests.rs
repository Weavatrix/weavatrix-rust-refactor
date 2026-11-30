//! A signature change `edit_symbol` plans is not `COMPLETE` while a Rust doc test still calls
//! the old signature.
//!
//! `cargo test --doc` compiles every fenced block of a `///` or `//!` comment, so a call there is
//! a caller. `edit_symbol` once checked a changed signature against code occurrences only: a doc
//! test was comment text, and the declaration's own doc comment was explained away with the
//! declaration. The plan said `COMPLETE`, applied, and the doc tests failed (E0061). The doc
//! test now goes through the same promotion `rename_symbol`, `change_signature` and
//! `move_symbol` use, is listed as a `DOC_TEST`, and keeps the plan `PARTIAL` through preview
//! and apply.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

/// `add` is called only by a doc test on another function of its file.
const CALLED_BY_A_DOC_TEST: &str = "/// Runs the adder.\n///\n/// ```\n/// assert_eq!(fixture::a::add(1, 2), 3);\n/// ```\npub fn other() -> u32 {\n    0\n}\n\npub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n";

/// `add` documents itself with a doc test.
const SELF_DOC_TESTED: &str = "pub fn other() -> u32 {\n    0\n}\n\n/// Adds.\n///\n/// ```\n/// assert_eq!(fixture::a::add(1, 2), 3);\n/// ```\npub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n";

const ONE_PARAMETER: &str = "pub fn add(a: u32) -> u32 {\n    a\n}";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-es-doctest-{}-{name}", std::process::id()));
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

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn warnings(value: &Value) -> Vec<String> {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// The `DOC_TEST` entries of an answer's `uncertainReferences`, as (file, line).
fn doc_tests(answer: &Value) -> Vec<(String, u64)> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| text(entry, "kind") == "DOC_TEST")
        .map(|entry| {
            (
                text(entry, "file").to_owned(),
                entry
                    .get("line")
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
            )
        })
        .collect()
}

fn edit(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    RefactorSession::read_only()
        .call(
            &open(root),
            "edit_symbol",
            &json!({"symbol": symbol, "operation": operation, "content": content}),
        )
        .expect("declared tool")
}

/// What one plan said at each step.
struct Steps {
    planned: Value,
    preview: Value,
    applied: Value,
}

/// Plans a replacement of `symbol`, previews it and applies it, in one session.
fn replace_and_apply(root: &Path, symbol: &str, content: &str) -> Steps {
    let state = open(root);
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "edit_symbol",
            &json!({"symbol": symbol, "operation": "replace_symbol_body", "content": content}),
        )
        .expect("declared tool");
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").cloned().expect("plan");
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    let token = text(&preview, "confirmToken").to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
    Steps {
        planned,
        preview,
        applied,
    }
}

/// `cargo test --doc` over a fixture.
fn doc_tests_pass(root: &Path) -> (bool, String) {
    let output = Command::new("cargo")
        .args(["test", "--doc", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// The planner, the preview and the apply all say `PARTIAL` and list the doc test.
fn partial_for_the_doc_test(steps: &Steps, file: &str, line: u64) {
    for (step, answer) in [
        ("planner", &steps.planned),
        ("preview", &steps.preview),
        ("apply", &steps.applied),
    ] {
        assert_eq!(
            text(answer, "completeness"),
            "PARTIAL",
            "{step}: {answer:?}"
        );
        assert!(
            doc_tests(answer).contains(&(file.to_owned(), line)),
            "{step}: the doc test at {file}:{line} is not listed: {answer:?}"
        );
    }
    assert!(
        warnings(&steps.planned).contains(&"SIGNATURE_CHANGED".to_owned()),
        "{:?}",
        steps.planned
    );
}

#[test]
fn a_doc_test_on_another_function_calling_the_old_signature_keeps_the_plan_partial() {
    let root = repository(
        "other",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", CALLED_BY_A_DOC_TEST),
        ],
    );
    let steps = replace_and_apply(&root, "add", ONE_PARAMETER);
    let (passed, said) = doc_tests_pass(&root);
    let _ = fs::remove_dir_all(&root);
    partial_for_the_doc_test(&steps, "src/a.rs", 4);
    assert!(!passed, "the label is right: the doc test breaks\n{said}");
    let listed = &steps.planned["uncertainReferences"][0];
    assert_eq!(text(listed, "kind"), "DOC_TEST", "listed first: {listed:?}");
}

#[test]
fn the_declarations_own_doc_test_is_a_caller_when_the_edit_keeps_it() {
    let root = repository(
        "own",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", SELF_DOC_TESTED),
        ],
    );
    let steps = replace_and_apply(&root, "add", ONE_PARAMETER);
    let _ = fs::remove_dir_all(&root);
    partial_for_the_doc_test(&steps, "src/a.rs", 8);
    assert_eq!(steps.planned["scope"], json!("declaration"));
}

#[test]
fn content_bringing_only_an_attribute_keeps_the_old_doc_test_and_the_plan_partial() {
    let root = repository(
        "attribute",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", SELF_DOC_TESTED),
        ],
    );
    let answer = edit(
        &root,
        "add",
        "replace_symbol_body",
        &format!("#[inline]\n{ONE_PARAMETER}"),
    );
    let _ = fs::remove_dir_all(&root);
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert_eq!(
        doc_tests(&answer),
        [("src/a.rs".to_owned(), 8)],
        "{answer:?}"
    );
}

#[test]
fn content_bringing_its_own_doc_comment_replaces_the_old_doc_test() {
    let root = repository(
        "replaced",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", SELF_DOC_TESTED),
        ],
    );
    let content = format!(
        "/// Returns its argument.\n///\n/// ```\n/// assert_eq!(fixture::a::add(3), 3);\n/// ```\n{ONE_PARAMETER}"
    );
    let steps = replace_and_apply(&root, "add", &content);
    let (passed, said) = doc_tests_pass(&root);
    let _ = fs::remove_dir_all(&root);
    for answer in [&steps.planned, &steps.preview, &steps.applied] {
        assert_eq!(text(answer, "completeness"), "COMPLETE", "{answer:?}");
        assert!(doc_tests(answer).is_empty(), "{answer:?}");
    }
    assert!(passed, "{said}");
}

#[test]
fn a_crate_doc_test_in_a_crlf_root_calling_through_a_re_export_is_listed() {
    let root = repository(
        "crlf",
        &[
            (
                "src/lib.rs",
                "//! The crate.\r\n//!\r\n//! ```\r\n//! assert_eq!(fixture::add(1, 2), 3);\r\n//! ```\r\n\r\npub mod a;\r\npub use a::add;\r\n",
            ),
            (
                "src/a.rs",
                "pub fn add(a: u32, b: u32) -> u32 {\r\n    a + b\r\n}\r\n",
            ),
        ],
    );
    let answer = edit(&root, "add", "replace_symbol_body", ONE_PARAMETER);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        doc_tests(&answer).contains(&("src/lib.rs".to_owned(), 4)),
        "{answer:?}"
    );
}

#[test]
fn a_doc_test_calling_a_method_in_an_impl_block_is_listed() {
    let root = repository(
        "method",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub struct Counter(u32);\n\nimpl Counter {\n    /// Starts at zero.\n    ///\n    /// ```\n    /// assert_eq!(fixture::a::Counter::new().bump(2), 2);\n    /// ```\n    pub fn new() -> Self {\n        Self(0)\n    }\n\n    pub fn bump(&mut self, by: u32) -> u32 {\n        self.0 += by;\n        self.0\n    }\n}\n",
            ),
        ],
    );
    let answer = edit(
        &root,
        "bump",
        "replace_symbol_body",
        "pub fn bump(&mut self) -> u32 {\n    self.0 += 1;\n    self.0\n}",
    );
    let _ = fs::remove_dir_all(&root);
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        doc_tests(&answer).contains(&("src/a.rs".to_owned(), 7)),
        "{answer:?}"
    );
}

#[test]
fn a_field_a_struct_body_drops_is_listed_where_its_doc_test_writes_it() {
    let root = repository(
        "field",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "/// A point.\n///\n/// ```\n/// let p = fixture::a::Point { x: 1, y: 2 };\n/// assert_eq!(p.y, 2);\n/// ```\npub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n",
            ),
        ],
    );
    let answer = edit(
        &root,
        "Point",
        "replace_symbol_body",
        "{\n    pub x: u32,\n}",
    );
    let _ = fs::remove_dir_all(&root);
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let listed = doc_tests(&answer);
    assert!(
        listed.contains(&("src/a.rs".to_owned(), 5)),
        "`p.y` is a doc-test use of the dropped field: {answer:?}"
    );
}

#[test]
fn prose_and_blocks_rustdoc_does_not_compile_leave_the_plan_complete() {
    let root = repository(
        "prose",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "/// Calls add twice.\n///\n/// ```text\n/// add(1, 2)\n/// ```\n///\n/// ```ignore\n/// fixture::a::add(1, 2);\n/// ```\n///\n/// ```compile_fail\n/// fixture::a::add();\n/// ```\npub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n",
            ),
        ],
    );
    let steps = replace_and_apply(&root, "add", ONE_PARAMETER);
    let (passed, said) = doc_tests_pass(&root);
    let _ = fs::remove_dir_all(&root);
    for answer in [&steps.planned, &steps.preview, &steps.applied] {
        assert_eq!(text(answer, "completeness"), "COMPLETE", "{answer:?}");
    }
    assert!(passed, "{said}");
}

#[test]
fn a_body_change_under_a_doc_test_is_no_signature_change() {
    let root = repository(
        "body",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", SELF_DOC_TESTED),
        ],
    );
    let answer = edit(
        &root,
        "add",
        "replace_symbol_body",
        "pub fn add(a: u32, b: u32) -> u32 {\n    b + a\n}",
    );
    let _ = fs::remove_dir_all(&root);
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(warnings(&answer).is_empty(), "{answer:?}");
}
