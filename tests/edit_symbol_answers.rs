//! What an `edit_symbol` answer claims about a plan, for the cases the re-check after P0 found
//! claimed wrongly: a duplicate JavaScript declaration it missed, signature changes it reported
//! for edits that change no signature, a report that listed every occurrence twice, and a
//! replacement that left its declaration's owner.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-answers-{}-{name}", std::process::id()));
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

fn edit(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "edit_symbol",
            &json!({"symbol": symbol, "operation": operation, "content": content}),
        )
        .expect("declared tool")
}

const MODULE: &str = "/** Doubles. */
export const double = (value) => {
    return value * 2
}

export const triple = (value) => value * 3

export function tail() {
    return double(1) + triple(1)
}
";

/// A replacement that also declares a name the module already declares does not load (`node`
/// reports the identifier as already declared): the plan is not complete and names it.
#[test]
fn a_javascript_replacement_that_redeclares_a_module_name_is_partial() {
    let root = repository("js-duplicate", &[("scripts/fixture.mjs", MODULE)]);
    let answer = edit(
        &root,
        "triple",
        "replace_symbol_body",
        "export const triple = (value) => value * 3\n\nexport const double = (value) => value * 2",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert_eq!(answer.get("alreadyDeclared"), Some(&json!(["double"])));
    assert!(
        warnings(&answer).contains(&"NAME_ALREADY_DECLARED".to_owned()),
        "{answer:?}"
    );

    let answer = edit(
        &root,
        "triple",
        "replace_symbol_body",
        "export const triple = (value) => value * 3 + 0",
    );
    assert!(
        answer.get("alreadyDeclared").is_none(),
        "the replaced declaration is no duplicate: {answer:?}"
    );
}

const CONSTANTS: &str = "pub const fn const_fn() -> u32 {
    20
}

pub fn caller() -> u32 {
    const_fn() + 1
}
";

/// The body of a `const fn` is not its signature: the parser records no `const_fn`, which must
/// not make the whole function count as the signature.
#[test]
fn a_const_fn_body_change_is_not_a_signature_change() {
    let root = repository("const-fn", &[("src/lib.rs", CONSTANTS)]);
    let answer = edit(
        &root,
        "const_fn",
        "replace_symbol_body",
        "pub const fn const_fn() -> u32 {\n    21\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(answer.get("uncertainReferences").is_none(), "{answer:?}");

    let answer = edit(
        &root,
        "const_fn",
        "replace_symbol_body",
        "pub const fn const_fn(extra: u32) -> u32 {\n    20 + extra\n}",
    );
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        warnings(&answer).contains(&"SIGNATURE_CHANGED".to_owned()),
        "a real signature change is still reported: {answer:?}"
    );
}

/// The parser has no record of a `const fn`, so its replacement is read back from the text it
/// writes: content that no longer declares `fn const_fn` is never `COMPLETE`.
#[test]
fn an_unrecorded_const_fn_replaced_by_another_name_is_not_reread() {
    let root = repository("const-fn-renamed", &[("src/lib.rs", CONSTANTS)]);
    let answer = edit(
        &root,
        "const_fn",
        "replace_symbol_body",
        "pub const fn other_fn() -> u32 {\n    20\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        warnings(&answer).contains(&"DECLARATION_NOT_REREAD".to_owned()),
        "{answer:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

const DECORATED: &str = "import functools


@functools.lru_cache(maxsize=None)
def cached(first, second):
    return first + second


def tail():
    return cached(1, 2)
";

/// A decorator or a parameter list only laid out differently, a trailing comma included, is
/// neither a removed attribute nor a changed signature.
#[test]
fn a_reformatted_python_decorator_and_signature_change_nothing_callers_see() {
    let root = repository("py-reformat", &[("pkg/mod.py", DECORATED)]);
    let answer = edit(
        &root,
        "cached",
        "replace_symbol_body",
        "@functools.lru_cache(\n    maxsize=None,\n)\ndef cached(\n    first,\n    second,\n):\n    return second + first\n",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let warnings = warnings(&answer);
    assert!(
        !warnings.contains(&"SIGNATURE_CHANGED".to_owned()),
        "{answer:?}"
    );
    assert!(
        !warnings.contains(&"ATTRIBUTES_REMOVED".to_owned()),
        "{answer:?}"
    );
    assert_eq!(warnings, ["SYNTAX_CHECK_LEXICAL_ONLY"], "{answer:?}");
}

/// A changed signature lists each unexplained occurrence once, under `uncertainReferences`, the
/// declaration's own language first; the occurrence report keeps only the counts.
#[test]
fn a_changed_signature_lists_each_occurrence_once() {
    let root = repository(
        "signature-once",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn used(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/b.rs",
                "/// Calls `used`.\npub fn run() -> u32 {\n    crate::a::used(1)\n}\n",
            ),
            (
                "scripts/call.mjs",
                "export function go(used) {\n    return used(1)\n}\n",
            ),
        ],
    );
    let answer = edit(
        &root,
        "used",
        "replace_symbol_body",
        "pub fn used(value: u32, extra: u32) -> u32 {\n    value + extra\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let listed = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertain references");
    let files = listed
        .iter()
        .map(|found| text(found, "file").to_owned())
        .collect::<Vec<_>>();
    assert!(files.contains(&"src/b.rs".to_owned()), "{answer:?}");
    let rust = |file: &String| file.starts_with("src/");
    let first_other = files.iter().position(|file| !rust(file));
    let last_rust = files.iter().rposition(rust);
    let (Some(first_other), Some(last_rust)) = (first_other, last_rust) else {
        panic!("Rust and script occurrences expected: {files:?}");
    };
    assert!(last_rust < first_other, "Rust files first: {files:?}");
    let report = answer
        .get("unexplainedOccurrences")
        .expect("occurrence report");
    assert!(report.get("unexplainedCode").is_none(), "{report:?}");
    assert!(report.get("uncertainText").is_none(), "{report:?}");
    assert_eq!(
        report.get("unexplainedCodeCount").and_then(Value::as_u64),
        u64::try_from(listed.len()).ok(),
        "{report:?}"
    );
}

const IMPLS: &str = "pub struct A;
pub struct B;

impl A {
    pub fn area(&self) -> u32 {
        1
    }
}

impl B {
    pub fn other(&self) -> u32 {
        2
    }
}
";

/// A replacement that parses but leaves its declaration in another owner is refused, not
/// planned as an edit of the same method.
#[test]
fn a_replacement_that_moves_the_declaration_to_another_owner_is_blocked() {
    let root = repository("owner-moves", &[("src/lib.rs", IMPLS)]);
    let answer = edit(
        &root,
        "area",
        "replace_symbol_body",
        "pub fn kept(&self) -> u32 {\n        1\n    }\n}\n\nimpl B {\n    pub fn area(&self) -> u32 {\n        3\n    }",
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert!(
        text(&answer, "reason").contains("moves `area` from `A` to `B`"),
        "{answer:?}"
    );
}

/// A body-only replacement identical to the body is nothing to apply.
#[test]
fn an_identical_body_is_no_change() {
    let source = "pub struct RiskSignal {\n    pub signal: &'static str,\n    blocking: bool,\n}\n";
    let root = repository("same-body", &[("src/lib.rs", source)]);
    let answer = edit(
        &root,
        "RiskSignal",
        "replace_symbol_body",
        "{\n    pub signal: &'static str,\n    blocking: bool,\n}",
    );
    assert_eq!(status(&answer), "NO_CHANGE", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}
