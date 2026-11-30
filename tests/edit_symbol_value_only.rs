//! A value-only change of a variable or field is no signature change.
//!
//! `count: number = 0` becoming `count: number = 5` was labelled `SIGNATURE_CHANGED` and listed
//! every occurrence of the name. What callers read, the name and the written type, is the same.
//! The reading is narrow: a literal for a literal of the same kind, in JavaScript, Python and
//! TypeScript, where the text before `=` is unchanged and a TypeScript declaration writes its
//! type. A Rust constant, a TypeScript literal with no written type, and a value of another
//! shape keep the plan `PARTIAL`.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-es-valueonly-{}-{name}", std::process::id()));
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

fn changed_signature(answer: &Value) -> bool {
    warnings(answer).contains(&"SIGNATURE_CHANGED".to_owned())
}

const COUNTER_TS: &str = "export class Counter {\n  count: number = 0;\n  limit = 3;\n\n  bump(): void {\n    this.count += 1;\n  }\n}\n";

const USER_TS: &str = "import { Counter } from './counter';\n\nexport function run(c: Counter): number {\n  c.bump();\n  return c.count + c.limit;\n}\n";

fn typescript(name: &str, newline: &str) -> PathBuf {
    repository(
        name,
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            ("src/counter.ts", &COUNTER_TS.replace('\n', newline)),
            ("src/user.ts", &USER_TS.replace('\n', newline)),
        ],
    )
}

#[test]
fn a_typed_typescript_field_may_take_another_number() {
    for (label, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let root = typescript(&format!("ts-typed-{label}"), newline);
        let answer = edit(&root, "count", "count: number = 5;");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
        assert!(!changed_signature(&answer), "{answer:?}");
        assert!(answer.get("uncertainReferences").is_none(), "{answer:?}");
    }
}

#[test]
fn a_typed_field_that_changes_its_type_is_still_a_signature_change() {
    let root = typescript("ts-retyped", "\n");
    let answer = edit(&root, "count", "count: string = '5';");
    let _ = fs::remove_dir_all(&root);
    assert!(changed_signature(&answer), "{answer:?}");
}

#[test]
fn a_typescript_field_with_no_written_type_keeps_its_value_as_its_type() {
    let root = typescript("ts-untyped", "\n");
    let answer = edit(&root, "limit", "limit = 4;");
    let _ = fs::remove_dir_all(&root);
    assert!(changed_signature(&answer), "{answer:?}");
}

#[test]
fn a_field_that_takes_a_value_of_another_shape_is_still_a_signature_change() {
    let root = typescript("ts-shape", "\n");
    let answer = edit(&root, "count", "count: number = this.start();");
    let _ = fs::remove_dir_all(&root);
    assert!(changed_signature(&answer), "{answer:?}");
}

#[test]
fn javascript_fields_and_constants_take_another_literal() {
    for (label, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let root = repository(
            &format!("js-{label}"),
            &[
                ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
                (
                    "src/counter.js",
                    &"export class Counter {\n  static total = 0;\n  step = 1;\n\n  bump() {\n    this.step += Counter.total;\n  }\n}\n\nexport const MASK = 1 << 4;\n"
                        .replace('\n', newline),
                ),
                (
                    "src/user.js",
                    &"import { Counter, MASK } from './counter.js';\n\nexport function run() {\n  return new Counter().step + Counter.total + MASK;\n}\n"
                        .replace('\n', newline),
                ),
            ],
        );
        let field = edit(&root, "total", "static total = 7;");
        let step = edit(&root, "step", "step = 2;");
        let mask = edit(&root, "MASK", "export const MASK = 1 << 5;");
        let other = edit(&root, "MASK", "export const MASK = 'a';");
        let _ = fs::remove_dir_all(&root);
        for answer in [&field, &step, &mask] {
            assert_eq!(text(answer, "status"), "PLANNED", "{answer:?}");
            assert!(!changed_signature(answer), "{answer:?}");
            assert!(answer.get("uncertainReferences").is_none(), "{answer:?}");
        }
        assert!(changed_signature(&other), "{other:?}");
    }
}

#[test]
fn a_rust_constant_keeps_its_value_as_part_of_what_users_depend_on() {
    let root = repository(
        "rust",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"vo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "src/lib.rs",
                "pub const LIMIT: u32 = 3;\n\npub fn table() -> [u8; LIMIT as usize] {\n    [0; LIMIT as usize]\n}\n",
            ),
        ],
    );
    let answer = edit(&root, "LIMIT", "pub const LIMIT: u32 = 4;");
    let _ = fs::remove_dir_all(&root);
    assert!(changed_signature(&answer), "{answer:?}");
}
