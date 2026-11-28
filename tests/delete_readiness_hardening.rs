//! `delete_readiness` against the defects an adversarial review of its first repair found.
//!
//! A declaration's extent and position decide which edges are its own and which sites it
//! explains, so a range stretched over the next function, or judged by whole lines, hides a live
//! caller and reports `safe: true` with a span that cuts that caller in half. Entry points a
//! runtime calls by name (`Main`, Go `init`), lookups through `globals()`, and attributes this
//! tool cannot read must never come back `safe: true` either; a generic constraint must not pass
//! for a supertype and turn a dead member into a needless `UNPROVEN`.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-ready-hard-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn readiness(root: &Path, symbol: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "delete_readiness",
            &json!({"symbol": symbol}),
        )
        .expect("declared tool")
}

fn text<'value>(value: &'value Value, key: &str) -> &'value str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The verdict as a string: `"true"`, `"false"` or `"UNPROVEN"`.
fn safe(answer: &Value) -> String {
    match answer.get("safe") {
        Some(value) if value.as_bool() == Some(true) => "true".to_owned(),
        Some(value) if value.as_bool() == Some(false) => "false".to_owned(),
        Some(value) => value.as_str().unwrap_or("?").to_owned(),
        None => "missing".to_owned(),
    }
}

fn ok(answer: &Value) {
    assert_eq!(text(answer, "status"), "OK", "{answer:?}");
    assert_eq!(text(answer, "verdict"), "REVIEW_REQUIRED", "{answer:?}");
}

/// Every `file:line` the answer names as a use: known references and unexplained occurrences.
fn sites(answer: &Value) -> Vec<String> {
    let mut found = Vec::new();
    let mut push = |list: Option<&Value>| {
        for item in list.and_then(Value::as_array).into_iter().flatten() {
            let line = item.get("line").and_then(Value::as_u64).unwrap_or_default();
            found.push(format!("{}:{line}", text(item, "file")));
        }
    };
    push(answer.get("knownReferences"));
    let net = answer.get("unexplainedOccurrences");
    push(net.and_then(|net| net.get("unexplainedCode")));
    push(net.and_then(|net| net.get("uncertainText")));
    found
}

/// Every `file:line` the graph's own edges name.
fn known(answer: &Value) -> Vec<String> {
    answer
        .get("knownReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let line = item.get("line").and_then(Value::as_u64).unwrap_or_default();
            format!("{}:{line}", text(item, "file"))
        })
        .collect()
}

fn deletion<'value>(answer: &'value Value, key: &str) -> Option<&'value Value> {
    answer
        .get("deletion")
        .and_then(|deletion| deletion.get(key))
}

fn end_line(answer: &Value) -> u64 {
    deletion(answer, "endLine")
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

/// `source` with the reported deletion applied, by line and character column when the
/// declaration shares a line, by whole lines otherwise.
fn applied(source: &str, answer: &Value) -> String {
    let number = |key: &str| {
        deletion(answer, key)
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .expect(key)
    };
    let line_start = |line: usize| {
        if line == 1 {
            0
        } else {
            source.match_indices('\n').nth(line - 2).expect("line").0 + 1
        }
    };
    let at = |line: usize, column: usize| {
        let start = line_start(line);
        start
            + source[start..]
                .char_indices()
                .map(|(offset, _)| offset)
                .chain(std::iter::once(source.len() - start))
                .nth(column - 1)
                .expect("column")
    };
    let (from, to) = if deletion(answer, "wholeLines").and_then(Value::as_bool) == Some(false) {
        (
            at(number("startLine"), number("startColumn")),
            at(number("endLine"), number("endColumn")),
        )
    } else {
        let last = number("endLine");
        let to = source
            .match_indices('\n')
            .nth(last - 1)
            .map_or(source.len(), |(index, _)| index + 1);
        (line_start(number("startLine")), to)
    };
    format!("{}{}", &source[..from], &source[to..])
}

// A Rust byte string with an escaped quote (`b"\""`) or a raw byte string ending in a backslash
// (`br"\"`) makes the tokenizer open a phantom string, so the body's `}` was matched to a `}`
// inside a later string literal: the range covered half of the next function, its call edge was
// dropped as internal, and the answer was `safe: true` with a span cutting the caller in half.
#[test]
fn a_byte_string_with_an_escaped_quote_does_not_stretch_the_declaration_over_its_caller() {
    let root = repository(
        "byte-quote",
        &[
            MANIFEST,
            (
                "src/lib.rs",
                "mod q;\nmod r;\npub use q::caller;\npub use r::user;\n",
            ),
            (
                "src/q.rs",
                "fn quote() -> u8 {\n    let _q = b\"\\\"\";\n    1\n}\n\npub fn caller() -> u8 {\n    let n = quote();\n    let s = \"}\";\n    n + s.len() as u8\n}\n",
            ),
            (
                "src/r.rs",
                "fn raw() -> usize {\n    br\"\\\".len()\n}\n\npub fn user() -> usize {\n    let n = raw();\n    let s = \"}\";\n    n + s.len()\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "quote");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "caller() calls quote(): {answer:?}");
    assert!(
        known(&answer).iter().any(|site| site == "src/q.rs:7"),
        "{answer:?}"
    );
    assert!(
        end_line(&answer) <= 5,
        "the span must stop at quote's own closing brace, not inside caller: {answer:?}"
    );
    let answer = readiness(&root, "raw");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "user() calls raw(): {answer:?}");
    assert!(
        known(&answer).iter().any(|site| site == "src/r.rs:6"),
        "{answer:?}"
    );
    assert!(end_line(&answer) <= 4, "{answer:?}");
}

// Whole-line judgement dropped a call after the declaration's closing brace on its own line as
// internal and explained its occurrence, so a used function was `safe: true` and the reported
// lines deleted the caller with it.
#[test]
fn a_use_on_the_declarations_own_line_is_still_a_use() {
    let root = repository(
        "same-line",
        &[
            PACKAGE,
            (
                "src/a.mjs",
                "function helper() { return 1 } export function user() { return helper() }\n",
            ),
            MANIFEST,
            ("src/lib.rs", "mod l;\npub use l::two;\n"),
            (
                "src/l.rs",
                "fn one() -> u32 { 1 } pub fn two() -> u32 { one() }\n",
            ),
            (
                "src/A.java",
                "class A {\n  private int a() { return 1; } int b() { return a(); }\n}\n",
            ),
        ],
    );
    for (symbol, site) in [
        ("helper", "src/a.mjs:1"),
        ("one", "src/l.rs:1"),
        ("a", "src/A.java:2"),
    ] {
        let answer = readiness(&root, symbol);
        ok(&answer);
        assert_ne!(safe(&answer), "true", "{symbol}: {answer:?}");
        assert!(
            sites(&answer).iter().any(|named| named == site),
            "{symbol}: the call at {site} must be named: {answer:?}"
        );
        assert_eq!(
            deletion(&answer, "wholeLines").and_then(Value::as_bool),
            Some(false),
            "{symbol}: the line holds other code: {answer:?}"
        );
    }
    let source = "function helper() { return 1 } export function user() { return helper() }\n";
    assert_eq!(
        applied(source, &readiness(&root, "helper")),
        "export function user() { return helper() }\n"
    );
}

// Graph columns count characters. Read as bytes, a call after a literal of multi-byte
// characters on the declaration's line lands inside the declaration and is dropped as internal.
#[test]
fn a_use_after_multibyte_text_on_the_same_line_is_a_known_reference() {
    // Twelve three-byte characters: 24 bytes more than characters, more than the 20 characters
    // between the closing brace and the call.
    let source =
        "fn a() -> u8 { let _s = \"日本語日本語日本語日本語\"; 1 } pub fn b() -> u8 { a() }\n";
    let root = repository(
        "same-line-utf8",
        &[
            MANIFEST,
            ("src/lib.rs", "mod l;\npub use l::b;\n"),
            ("src/l.rs", source),
        ],
    );
    let answer = readiness(&root, "a");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    assert!(
        known(&answer).iter().any(|site| site == "src/l.rs:1"),
        "{answer:?}"
    );
    assert_eq!(
        applied(source, &answer),
        "pub fn b() -> u8 { a() }\n",
        "{answer:?}"
    );
}

// A dead declaration sharing its line is still deletable, by columns, without its neighbour.
#[test]
fn an_unused_declaration_sharing_a_line_is_cut_by_columns() {
    let source = "function unused() { return 1 } export function user() { return 2 }\n";
    let root = repository("same-line-dead", &[PACKAGE, ("src/a.mjs", source)]);
    let answer = readiness(&root, "unused");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    assert_eq!(
        applied(source, &answer),
        "export function user() { return 2 }\n",
        "{answer:?}"
    );
}

// The entry-point check knew only `main`. A C# `static void Main` was `safe: true`; deleting it
// fails the build (CS5001, no entry point).
#[test]
fn a_csharp_main_is_a_program_entry_point() {
    let root = repository(
        "csharp-main",
        &[(
            "Program.cs",
            "class Program\n{\n    static void Main(string[] args)\n    {\n        System.Console.WriteLine(1);\n    }\n}\n",
        )],
    );
    let answer = readiness(&root, "Main");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    assert!(
        text(&answer, "reason").contains("entry point"),
        "{answer:?}"
    );
}

// A Go `func init()` is run by the runtime before `main` and is never named; it was
// `safe: true`, and deleting it silently drops the initialisation.
#[test]
fn a_go_init_function_is_called_by_the_runtime() {
    let root = repository(
        "go-init",
        &[
            ("go.mod", "module x\n\ngo 1.22\n"),
            (
                "main.go",
                "package main\n\nfunc init() {\n\tsetup = 1\n}\n\nvar setup int\n\nfunc main() {\n\tprintln(setup)\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "init");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    assert!(text(&answer, "reason").contains("Go runtime"), "{answer:?}");
}

// The reflection scan knew `getattr(` but not `globals()`, so a handler reached through
// `globals()["_handle_" + kind]` in its own file was `safe: true`.
#[test]
fn a_python_name_reached_through_globals_is_not_safe() {
    let root = repository(
        "py-globals",
        &[
            (
                "src/handlers.py",
                "def _handle_create():\n    return 1\n\n\ndef _dispatch(kind):\n    return globals()[\"_handle_\" + kind]()\n",
            ),
            (
                "src/run.py",
                "from src.handlers import _dispatch\n\nprint(_dispatch(\"create\"))\n",
            ),
        ],
    );
    let answer = readiness(&root, "_handle_create");
    ok(&answer);
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
    assert!(text(&answer, "reason").contains("REFLECTION"), "{answer:?}");
}

// Any attribute or decorator outside the inert lists was a certain binding, so a dead function
// under `#[tracing::instrument]` or a plain wrapper decorator was `false, high`. Nothing is known
// to break; an attribute this tool cannot read makes the answer `UNPROVEN`.
#[test]
fn an_unknown_attribute_or_wrapper_decorator_is_unproven_not_a_certain_binding() {
    let root = repository(
        "unknown-binding",
        &[
            MANIFEST,
            ("src/lib.rs", "mod d;\n"),
            (
                "src/d.rs",
                "#[tracing::instrument]\nfn traced_unused() {}\n\n#[test]\nfn a_test() {}\n",
            ),
            (
                "pkg/m.py",
                "def log_calls(f):\n    return f\n\n\n@log_calls\ndef _unused():\n    return 1\n",
            ),
        ],
    );
    for symbol in ["traced_unused", "_unused"] {
        let answer = readiness(&root, symbol);
        ok(&answer);
        assert_eq!(safe(&answer), "UNPROVEN", "{symbol}: {answer:?}");
        assert!(
            text(&answer, "reason").contains("does not recognise"),
            "{symbol}: {answer:?}"
        );
    }
    let answer = readiness(&root, "a_test");
    ok(&answer);
    assert_eq!(
        safe(&answer),
        "false",
        "a #[test] is still bound: {answer:?}"
    );
}

// `extends` inside a generic parameter list was read as a supertype, so a dead private member of
// `class Box<T extends object>`, which extends nothing, was a needless `UNPROVEN`. A Python
// name-mangled `__member` cannot be reached by its base class either.
#[test]
fn a_generic_constraint_is_not_a_supertype() {
    let root = repository(
        "ts-generic",
        &[
            PACKAGE,
            (
                "src/box.ts",
                "export class Box<T extends object> {\n  private unusedHelper(): number {\n    return 1\n  }\n}\n",
            ),
            (
                "src/child.ts",
                "class Base {}\nexport class Child<T> extends Base {\n  private unusedHook(): number {\n    return 2\n  }\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "unusedHelper");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    let answer = readiness(&root, "unusedHook");
    ok(&answer);
    assert_eq!(
        safe(&answer),
        "UNPROVEN",
        "a real supertype still may call it: {answer:?}"
    );
}
