//! A JavaScript or TypeScript variable holding a function has a signature, not a shape.
//!
//! `const make = (): { a: number } => { ... }` was compared whole, body included, as if it were
//! a type, so replacing only its body was labelled `SIGNATURE_CHANGED` and listed every
//! occurrence of `make` in the repository. Its callers depend on what comes before the body, as
//! a function's do. An object literal keeps its braces as its shape.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MAKE: &str = "export const make = (): { a: number } => {\n  return { a: 1 }\n}\n\nexport const twice = function (n: number): number {\n  return n * 2\n}\n";

const USER: &str = "import { make, twice } from './make'\n\nexport function run(): number {\n  return make().a + twice(2)\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-es-fnvalue-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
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

fn edit(root: &Path, symbol: &str, content: &str) -> Value {
    RefactorSession::read_only()
        .call(
            Weavatrix::open(root).expect("opens").state(),
            "edit_symbol",
            &json!({"symbol": symbol, "operation": "replace_symbol_body", "content": content}),
        )
        .expect("declared tool")
}

fn typescript(name: &str, newline: &str) -> PathBuf {
    repository(
        name,
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            ("src/make.ts", &MAKE.replace('\n', newline)),
            ("src/user.ts", &USER.replace('\n', newline)),
        ],
    )
}

/// Planned, and `PARTIAL` only for the lexical gate: no signature change, nothing listed.
fn body_only(answer: &Value) {
    assert_eq!(text(answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(
        warnings(answer),
        ["SYNTAX_CHECK_LEXICAL_ONLY"],
        "only the gate keeps it PARTIAL: {answer:?}"
    );
    assert!(answer.get("uncertainReferences").is_none(), "{answer:?}");
}

#[test]
fn a_body_replacement_of_an_arrow_function_constant_is_no_signature_change() {
    for (label, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let root = typescript(&format!("arrow-body-{label}"), newline);
        let body = edit(&root, "make", "{\n  return { a: 2 }\n}");
        let whole = edit(
            &root,
            "make",
            "export const make = (): { a: number } => {\n  return { a: 3 }\n}",
        );
        let _ = fs::remove_dir_all(&root);
        body_only(&body);
        body_only(&whole);
    }
}

#[test]
fn a_body_replacement_of_a_function_expression_is_no_signature_change() {
    let root = typescript("function-expression", "\n");
    let answer = edit(&root, "twice", "{\n  return n + n\n}");
    let _ = fs::remove_dir_all(&root);
    body_only(&answer);
}

#[test]
fn a_changed_parameter_list_is_still_a_signature_change() {
    let root = typescript("arrow-params", "\n");
    let answer = edit(
        &root,
        "make",
        "export const make = (seed: number): { a: number } => {\n  return { a: seed }\n}",
    );
    let _ = fs::remove_dir_all(&root);
    assert!(
        warnings(&answer).contains(&"SIGNATURE_CHANGED".to_owned()),
        "{answer:?}"
    );
    let listed = format!("{:?}", answer.get("uncertainReferences"));
    assert!(listed.contains("src/user.ts"), "{answer:?}");
}

#[test]
fn an_object_literal_keeps_its_braces_as_its_shape() {
    let root = repository(
        "object",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/point.js",
                "export const point = {\n  x: 1,\n  y: 2,\n}\n",
            ),
            (
                "src/user.js",
                "import { point } from './point.js'\n\nexport function run() {\n  return point.x + point.y\n}\n",
            ),
        ],
    );
    let answer = edit(&root, "point", "{\n  x: 1,\n}");
    let _ = fs::remove_dir_all(&root);
    assert!(
        warnings(&answer).contains(&"SIGNATURE_CHANGED".to_owned()),
        "dropping `y` is a change of shape: {answer:?}"
    );
}
