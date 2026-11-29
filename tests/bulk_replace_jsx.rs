//! `bulk_replace` over JSX whose text holds `//`, `/*` or a quote.
//!
//! JSX text is not code: a URL (`see http://widget.example`), a glob (`copies src/* into dist`)
//! or prose (`a // b`) in it opens no comment. The scan read each as one, skipped the JSX
//! expression after it as trivia (an unclosed `/*` hid every later line of the file) and still
//! answered `PLANNED` / `COMPLETE`; the applied file kept a stale name and failed at runtime with
//! `ReferenceError`. Each test failed on 99d2770. JSX the scan cannot read with certainty is
//! listed as uncertain and keeps the plan `PARTIAL`, never skipped as trivia.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-bulkjsx-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    fs::write(root.join("src/lib.rs"), "\n").expect("lib");
    for (path, contents) in files {
        let target = root.join(path);
        fs::create_dir_all(target.parent().expect("parent")).expect("directories");
        fs::write(target, contents).expect("source");
    }
    root
}

fn call(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::new(true)
        .call(engine.state(), "bulk_replace", arguments)
        .expect("declared tool")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn with(arguments: &Value, key: &str, value: Value) -> Value {
    let mut extended = arguments.clone();
    if let Some(object) = extended.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
    extended
}

/// The line of every listed occurrence in `file`, in order.
fn lines_in(value: &Value, file: &str) -> Vec<u64> {
    let mut lines = value
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|occurrence| text(occurrence, "file") == file)
        .map(|occurrence| number(occurrence, "line").unwrap_or_default())
        .collect::<Vec<_>>();
    lines.sort_unstable();
    lines
}

/// The line of every uncertain reference in `file`, in order.
fn uncertain_lines(value: &Value, file: &str) -> Vec<u64> {
    let mut lines = value
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|site| text(site, "file") == file)
        .filter_map(|site| number(site, "line"))
        .collect::<Vec<_>>();
    lines.sort_unstable();
    lines
}

fn plan_everything(root: &Path, arguments: &Value) -> Value {
    let preview = call(root, arguments);
    let total = number(&preview, "total").unwrap_or_default();
    call(root, &with(arguments, "expected_count", json!(total)))
}

fn apply(root: &Path, planned: &Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let session = RefactorSession::new(true);
    let plan = planned.get("plan").expect("plan").clone();
    let checked = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan.clone()}),
        )
        .expect("declared tool");
    assert_eq!(text(&checked, "status"), "PREVIEW_OK", "{checked:?}");
    let token = text(&checked, "confirmToken").to_owned();
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).expect("source")
}

fn widget_in(file: &str) -> Value {
    json!({
        "pattern": "\\bwidget\\b",
        "replacement": "gadget",
        "literal": false,
        "path_prefix": file,
    })
}

const SLASH_TSX: &str = "export function widget() { return 1 }\n\
export const A = () => <p>see http://widget.example {widget()}</p>\n\
export const B = () => <p>/* not a comment */ {widget()} \"quote</p>\n\
export const C = () => <p>{`t ${widget()}`} it's</p>\n\
export const D = (x) => x < widget() ? <i>a</i> : <b>b</b>\n\
const a = widget()\n\
console.log(a)\n";

const SLASH_JSX: &str = "export function widget() { return 1 }\n\
export const A = () => <p>a // b {widget()}</p>\n\
export const B = () => <p>/* {widget()} */</p>\n\
export const C = () => <a href=\"http://x.example\">{widget()}</a>\n\
export const D = () => <p>\n  see https://example.com and {widget()}\n</p>\n\
const a = widget()\n\
console.log(a)\n";

const UNCLOSED: &str = "export function widget() { return 1 }\n\
export const A = () => <p>copies src/* into dist</p>\n\
export const B = () => widget()\n\
export function C() {\n  return widget() + 1\n}\n\
const a = widget()\n";

#[test]
fn a_url_in_jsx_text_does_not_hide_the_expression_after_it() {
    let root = fixture("slash-tsx", &[("scripts/fx.tsx", SLASH_TSX)]);
    let found = call(&root, &widget_in("scripts/fx.tsx"));
    assert_eq!(
        lines_in(&found, "scripts/fx.tsx"),
        vec![1, 2, 3, 4, 5, 6],
        "{found:?}"
    );
    let planned = plan_everything(&root, &widget_in("scripts/fx.tsx"));
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let after = read(&root, "scripts/fx.tsx");
    assert!(
        after.contains("<p>see http://widget.example {gadget()}</p>"),
        "{after}"
    );
    assert!(!after.contains("widget("), "no stale call is left: {after}");
}

#[test]
fn prose_and_comment_markers_in_jsx_text_hide_no_expression() {
    for file in ["scripts/fx.jsx", "scripts/fx.js"] {
        let root = fixture(
            &format!("slash-{}", file.replace(['/', '.'], "-")),
            &[(file, SLASH_JSX)],
        );
        let found = call(&root, &widget_in(file));
        assert_eq!(
            lines_in(&found, file),
            vec![1, 2, 3, 4, 6, 8],
            "{file}: {found:?}"
        );
        let planned = plan_everything(&root, &widget_in(file));
        assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
        apply(&root, &planned);
        let after = read(&root, file);
        assert!(!after.contains("widget"), "{file}: {after}");
        assert!(after.contains("<p>a // b {gadget()}</p>"), "{after}");
        assert!(after.contains("<p>/* {gadget()} */</p>"), "{after}");
    }
}

#[test]
fn an_unclosed_block_comment_in_jsx_text_hides_no_later_line() {
    for file in ["scripts/fx.tsx", "scripts/fx.jsx"] {
        let root = fixture(
            &format!("unclosed-{}", file.replace(['/', '.'], "-")),
            &[(file, UNCLOSED)],
        );
        let found = call(&root, &widget_in(file));
        assert_eq!(
            lines_in(&found, file),
            vec![1, 3, 5, 7],
            "{file}: {found:?}"
        );
        let planned = plan_everything(&root, &widget_in(file));
        assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
        apply(&root, &planned);
        let after = read(&root, file);
        assert!(!after.contains("widget"), "{file}: {after}");
        assert!(after.contains("copies src/* into dist"), "{after}");
    }
}

#[test]
fn jsx_that_cannot_be_read_is_reported_and_keeps_the_plan_partial() {
    // No closing tag: whether `// b` opens a comment is unknown, so the expression after it and
    // every later line are listed as uncertain rather than skipped as trivia.
    let source = "export function widget() { return 1 }\n\
export const A = () => <p>a // b {widget()}\n\
export const B = () => widget()\n";
    let root = fixture("unreadable", &[("scripts/fx.jsx", source)]);
    let planned = plan_everything(&root, &widget_in("scripts/fx.jsx"));
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert_eq!(
        uncertain_lines(&planned, "scripts/fx.jsx"),
        vec![2, 3],
        "{planned:?}"
    );
    assert_eq!(
        number(&planned, "skippedTrivia").unwrap_or(0),
        0,
        "{planned:?}"
    );
}

#[test]
fn type_syntax_in_a_tsx_file_keeps_a_complete_plan() {
    let source = "export function widget<T,>(x: T) { return x }\n\
export const id = <T,>(x: T) => widget(x); // widget\n\
type F = <T>(x: T) => T; // widget\n\
export const f: F = (x) => widget(x);\n\
export const V = () => <p>widget's {widget(1)}</p>\n";
    let root = fixture("generics", &[("scripts/fx.tsx", source)]);
    let found = call(&root, &widget_in("scripts/fx.tsx"));
    assert_eq!(
        lines_in(&found, "scripts/fx.tsx"),
        vec![1, 2, 4, 5],
        "{found:?}"
    );
    let planned = plan_everything(&root, &widget_in("scripts/fx.tsx"));
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let after = read(&root, "scripts/fx.tsx");
    assert!(after.contains("=> gadget(x); // widget"), "{after}");
    assert!(after.contains("<p>widget's {gadget(1)}</p>"), "{after}");
}
