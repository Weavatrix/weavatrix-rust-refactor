//! `edit_symbol` against real files: where an insertion lands, what a replacement keeps, and what
//! the plan may claim about the result.
//!
//! Each case is one the evaluation of the tool on its own code found wrong. A missing graph node
//! fails the test instead of skipping it, because a skip would hide the gap again.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-edit-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
    )
    .expect("package");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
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

fn plan(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "edit_symbol",
            &json!({"symbol": symbol, "operation": operation, "content": content}),
        )
        .expect("declared tool")
}

/// The single edit of a planned answer.
fn only_edit(answer: &Value) -> Value {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| file.get("edits"))
        .and_then(Value::as_array)
        .and_then(|edits| edits.first())
        .cloned()
        .unwrap_or_else(|| panic!("one edit expected: {answer:?}"))
}

/// Plans, previews and applies, then returns the file as written.
fn plan_and_apply(root: &Path, symbol: &str, operation: &str, content: &str, file: &str) -> String {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state();
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            state,
            "edit_symbol",
            &json!({"symbol": symbol, "operation": operation, "content": content}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = text(&preview, "confirmToken").to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    fs::read_to_string(root.join(file)).expect("edited file")
}

const RUST_TRIVIA: &str = "pub fn keep() -> u32 {
    1
}

#[cfg(test)]
/// Helper only compiled in tests.
fn test_helper() -> u32 {
    41
}

/// Declares.
#[must_use]
pub fn declares() -> u32 {
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The square's area.
    #[test]
    fn square_area() {
        assert_eq!(test_helper() + declares(), 43);
    }
}
";

#[test]
fn insert_before_lands_above_attributes_and_doc_comments() {
    let root = repository("before-rust", &[("src/lib.rs", RUST_TRIVIA)]);
    let written = plan_and_apply(
        &root,
        "test_helper",
        "insert_before_symbol",
        "/// Production value.\npub fn production_value() -> u32 {\n    1\n}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "/// Production value.\npub fn production_value() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
             /// Helper only compiled in tests.\nfn test_helper()"
        ),
        "the new function must not inherit #[cfg(test)] or the helper's doc: {written}"
    );

    let written = plan_and_apply(
        &root,
        "declares",
        "insert_before_symbol",
        "pub fn other() -> u32 {\n    3\n}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "pub fn other() -> u32 {\n    3\n}\n\n/// Declares.\n#[must_use]\npub fn declares()"
        ),
        "declares must keep its doc and #[must_use]: {written}"
    );
}

#[test]
fn insert_before_an_indented_test_keeps_its_attribute_and_indents_the_new_code() {
    let root = repository("before-test", &[("src/lib.rs", RUST_TRIVIA)]);
    let written = plan_and_apply(
        &root,
        "square_area",
        "insert_before_symbol",
        "#[test]\nfn new_test() {}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "    #[test]\n    fn new_test() {}\n\n    /// The square's area.\n    #[test]\n    fn square_area()"
        ),
        "square_area must keep its own #[test] and the new test gets exactly one: {written}"
    );
}

const PYTHON: &str = "import functools


def plain(x):
    return x


# Cached because it is called in a hot loop.
@functools.lru_cache(
    maxsize=None,
)
@functools.wraps(plain)
def decorated(first: int, second: int = 2) -> int:
    return first + second


def tail():
    return decorated(1)
";

#[test]
fn insert_before_a_decorated_python_function_lands_above_its_decorators() {
    let root = repository("before-py", &[("pkg/mod.py", PYTHON)]);
    let written = plan_and_apply(
        &root,
        "decorated",
        "insert_before_symbol",
        "def helper():\n    return 0\n\n\n",
        "pkg/mod.py",
    );
    assert!(
        written.contains(
            "def helper():\n    return 0\n\n\n# Cached because it is called in a hot loop.\n\
             @functools.lru_cache("
        ),
        "the helper must not take decorated's decorators: {written}"
    );
}

const JAVASCRIPT: &str = "// Fixture.

/**
 * Adds two numbers. Braces in JSDoc: {number}
 * @param {number} a
 */
export function add(a, b) {
    return a + b
}

export function tail() {
    return add(1, 2)
}
";

#[test]
fn insert_before_a_documented_javascript_function_lands_above_its_jsdoc() {
    let root = repository("before-js", &[("scripts/fixture.mjs", JAVASCRIPT)]);
    let written = plan_and_apply(
        &root,
        "add",
        "insert_before_symbol",
        "export function sub(a, b) {\n    return a - b\n}\n\n",
        "scripts/fixture.mjs",
    );
    assert!(
        written.contains("return a - b\n}\n\n/**\n * Adds two numbers."),
        "the JSDoc must stay on add: {written}"
    );
}

#[test]
fn a_lexically_gated_result_is_never_complete() {
    let root = repository("lexical-js", &[("scripts/fixture.mjs", JAVASCRIPT)]);
    let answer = plan(
        &root,
        "add",
        "replace_symbol_body",
        "export function add(a, b) {\n    return a +* b\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        warnings(&answer)
            .iter()
            .any(|warning| warning == "SYNTAX_CHECK_LEXICAL_ONLY"),
        "{answer:?}"
    );
}

#[test]
fn replacing_a_decorated_python_function_with_a_non_declaration_is_blocked() {
    let root = repository("dangling-py", &[("pkg/mod.py", PYTHON)]);
    let answer = plan(&root, "decorated", "replace_symbol_body", "x = 1\n");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn body_only_content_replaces_only_the_body() {
    let root = repository("body-js", &[("scripts/fixture.mjs", JAVASCRIPT)]);
    let written = plan_and_apply(
        &root,
        "add",
        "replace_symbol_body",
        "{\n    return a - b\n}",
        "scripts/fixture.mjs",
    );
    assert!(
        written.contains(" */\nexport function add(a, b) {\n    return a - b\n}\n"),
        "the signature must survive a body-only replacement: {written}"
    );
}

#[test]
fn a_replacement_that_carries_its_own_attributes_replaces_the_old_ones() {
    let root = repository("replace-trivia", &[("src/lib.rs", RUST_TRIVIA)]);
    let written = plan_and_apply(
        &root,
        "declares",
        "replace_symbol_body",
        "/// Declares more.\n#[must_use]\npub fn declares() -> u32 {\n    4\n}",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "\n\n/// Declares more.\n#[must_use]\npub fn declares() -> u32 {\n    4\n}\n"
        ),
        "{written}"
    );
    assert_eq!(written.matches("#[must_use]").count(), 1, "{written}");
    assert!(!written.contains("/// Declares.\n"), "{written}");

    let written = plan_and_apply(
        &root,
        "declares",
        "replace_symbol_body",
        "pub fn declares() -> u32 {\n    5\n}",
        "src/lib.rs",
    );
    assert!(
        written.contains("/// Declares more.\n#[must_use]\npub fn declares() -> u32 {\n    5\n}\n"),
        "content without trivia keeps the declaration's own: {written}"
    );
}

#[test]
fn an_lf_payload_follows_a_crlf_file() {
    let source = RUST_TRIVIA.replace('\n', "\r\n");
    let root = repository("crlf", &[("src/lib.rs", &source)]);
    let written = plan_and_apply(
        &root,
        "declares",
        "replace_symbol_body",
        "pub fn declares() -> u32 {\n    let x = 2;\n    x\n}",
        "src/lib.rs",
    );
    let bare = written.matches('\n').count() - written.matches("\r\n").count();
    assert_eq!(bare, 0, "no bare LF may enter a CRLF file: {written:?}");
    assert!(written.contains("let x = 2;\r\n"), "{written:?}");
}

#[test]
fn an_ambiguous_name_says_so_and_lists_the_candidates() {
    let root = repository(
        "ambiguous",
        &[(
            "src/lib.rs",
            "pub struct A;\npub struct B;\n\nimpl A {\n    pub fn area(&self) -> u32 {\n        1\n    }\n}\n\nimpl B {\n    pub fn area(&self) -> u32 {\n        2\n    }\n}\n",
        )],
    );
    let answer = plan(&root, "area", "insert_after_symbol", "\n");
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert_eq!(
        answer.get("ambiguous").and_then(Value::as_bool),
        Some(true),
        "{answer:?}"
    );
    assert_eq!(
        answer.get("candidateCount").and_then(Value::as_u64),
        Some(2),
        "{answer:?}"
    );
}

const TYPESCRIPT: &str = "export abstract class Base {
  abstract run(): void
  handler = (x: number) => {
    return x + 1
  }
  other(): number {
    return 1
  }
}

declare function ext(x: number): number

export function keep(): number {
  return ext(1)
}
";

#[test]
fn a_bodyless_typescript_declaration_does_not_swallow_the_next_one() {
    let root = repository("bodyless-ts", &[("scripts/probe.ts", TYPESCRIPT)]);
    let answer = plan(
        &root,
        "run",
        "replace_symbol_body",
        "abstract run(): Promise<void>",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edit = only_edit(&answer);
    assert_eq!(text(&edit, "before"), "abstract run(): void", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");

    let answer = plan(
        &root,
        "ext",
        "replace_symbol_body",
        "declare function ext(x: number): string",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edit = only_edit(&answer);
    assert_eq!(
        text(&edit, "before"),
        "declare function ext(x: number): number",
        "{answer:?}"
    );
}

const RUST_MODIFIERS: &str = "pub extern \"C\" fn extern_fn() -> u32 {
    5
}

/// Doc.
#[inline]
pub(crate) const unsafe fn modded(x: u32) -> u32 {
    x
}

pub fn trailing() -> u32 { 1 } // trailing note about trailing
";

#[test]
fn rust_abi_and_qualifier_modifiers_belong_to_the_declaration() {
    let root = repository("modifiers", &[("src/lib.rs", RUST_MODIFIERS)]);
    let answer = plan(
        &root,
        "extern_fn",
        "replace_symbol_body",
        "pub extern \"C\" fn extern_fn() -> u32 {\n    50\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        text(&only_edit(&answer), "before").starts_with("pub extern \"C\" fn extern_fn()"),
        "{answer:?}"
    );

    let written = plan_and_apply(
        &root,
        "modded",
        "insert_before_symbol",
        "pub fn first() -> u32 {\n    0\n}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "pub fn first() -> u32 {\n    0\n}\n\n/// Doc.\n#[inline]\npub(crate) const unsafe fn modded"
        ),
        "{written}"
    );
}

#[test]
fn insert_after_keeps_a_trailing_comment_on_its_item() {
    let root = repository("trailing", &[("src/lib.rs", RUST_MODIFIERS)]);
    let written = plan_and_apply(
        &root,
        "trailing",
        "insert_after_symbol",
        "\n\npub fn inserted_after_trailing() -> u32 {\n    5\n}",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "pub fn trailing() -> u32 { 1 } // trailing note about trailing\n\npub fn inserted_after_trailing()"
        ),
        "{written}"
    );
}

#[test]
fn insert_after_on_a_line_with_multi_byte_text_lands_at_its_end() {
    let root = repository(
        "utf16",
        &[(
            "src/lib.rs",
            "pub fn cafe() -> &'static str { \"café\" } // naïve\n",
        )],
    );
    let written = plan_and_apply(
        &root,
        "cafe",
        "insert_after_symbol",
        "\n\npub fn two() {}",
        "src/lib.rs",
    );
    assert_eq!(
        written,
        "pub fn cafe() -> &'static str { \"café\" } // naïve\n\npub fn two() {}\n"
    );
}

#[test]
fn a_rust_result_that_does_not_parse_is_blocked() {
    let root = repository("rust-broken", &[("src/lib.rs", RUST_TRIVIA)]);
    let answer = plan(
        &root,
        "declares",
        "replace_symbol_body",
        "pub fn declares() -> u32 {\n    2 +\n}",
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_changed_signature_with_callers_elsewhere_is_partial_and_lists_them() {
    let root = repository(
        "signature",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn used(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/b.rs",
                "pub fn run() -> String {\n    format!(\"{}\", crate::a::used(1))\n}\n",
            ),
        ],
    );
    let answer = plan(
        &root,
        "used",
        "replace_symbol_body",
        "pub fn used(value: u32, extra: u32) -> u32 {\n    value + extra\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("src/b.rs"), "{answer:?}");

    let answer = plan(
        &root,
        "used",
        "replace_symbol_body",
        "pub fn used(value: u32) -> u32 {\n    value + 1\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        text(&answer, "completeness"),
        "COMPLETE",
        "an unchanged signature affects no caller: {answer:?}"
    );
}
