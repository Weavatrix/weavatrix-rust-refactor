//! `bulk_replace` and the JSX reader on TypeScript type syntax in `.tsx` files.
//!
//! TypeScript reads `<T = U>(x) => x` and `<const T,>(x) => x` as arrow functions in a `.tsx`
//! file, and `type F = <T>(v: T) => T` is a function type. On 4f34d42 the first two turned the
//! rest of the file uncertain, and eight function types ahead of a large component spent the
//! reader's budget, so later sites were uncertain and the plan `PARTIAL`; 99d2770 planned each
//! `COMPLETE`. Nested pathological markup read in quadratic time, past the budget meant to bound
//! it.

use blazingly_json::{Value, json};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::lexical;
use weavatrix_rust_refactor::operations::RefactorSession;

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-tsxtypes-{}-{name}", std::process::id()));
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

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or_default()
}

/// The `bulk_replace` preview of `widget` -> `gadget` over one file.
fn widget_preview(label: &str, file: &str, source: &str) -> Value {
    let root = fixture(label, &[(file, source)]);
    let answer = call(
        &root,
        &json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false, "path_prefix": file}),
    );
    let _ = fs::remove_dir_all(&root);
    answer
}

#[test]
fn tsx_type_parameter_defaults_and_const_keep_a_complete_plan() {
    for (label, line) in [
        ("default", "export const a = <T = number>(x: T) => x;\n"),
        ("const", "export const b = <const T,>(x: T) => x;\n"),
        (
            "const-extends",
            "export const d = <const T extends string>(x: T) => x;\n",
        ),
    ] {
        let source = format!(
            "export function widget(x: number) {{ return x }}\n{line}export const c = widget(1);\nexport const V = () => <p>see http://x {{widget(2)}}</p>;\n"
        );
        let answer = widget_preview(label, "scripts/d.tsx", &source);
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("PREVIEW"),
            "{label}: {answer:?}"
        );
        assert_eq!(
            (number(&answer, "total"), number(&answer, "uncertainCount")),
            (3, 0),
            "{label}: {answer:?}"
        );
    }
}

#[test]
fn generic_signatures_before_a_large_component_keep_a_complete_plan() {
    let mut source = String::from("export function widget(x: number) { return x }\n");
    for index in 0..8 {
        let _ = writeln!(source, "export type F{index} = <T>(value: T) => T;");
    }
    source.push_str("export function View(props: { items: number[] }) {\n");
    for index in 0..300 {
        let _ = writeln!(
            source,
            "  const v{index} = props.items.map((x) => x + {index}).filter((y) => y > 2);"
        );
    }
    source.push_str(
        "  return <div><p>see {widget(v0[0])}</p></div>;\n}\nexport const tail = widget(3);\n",
    );
    let answer = widget_preview("budget", "scripts/s.tsx", &source);
    assert_eq!(
        (number(&answer, "total"), number(&answer, "uncertainCount")),
        (3, 0),
        "{answer:?}"
    );
    assert_eq!(lexical::reading("s.tsx", &source).unread_from, None);
}

/// The fastest of three reads of `source`.
fn fastest_read(source: &str) -> Duration {
    (0..3)
        .map(|_| {
            let started = Instant::now();
            let _ = lexical::context_ranges("x.jsx", source);
            started.elapsed()
        })
        .min()
        .unwrap_or_default()
}

#[test]
fn nested_pathological_markup_reads_in_linear_time() {
    // Each `<a>` fails as an element and is tried as a signature, whose paren scan runs to the
    // matching `)`: the budget bounds those scans too.
    let nest = |depth: usize| format!("x = {}x{};\n", "<a>(".repeat(depth), "): 1".repeat(depth));
    let small = fastest_read(&nest(10_000));
    let large = fastest_read(&nest(40_000));
    assert!(
        large.as_secs_f64() < small.as_secs_f64() * 6.0 + 0.5,
        "small {small:?} large {large:?}"
    );
    let source = nest(40_000);
    let reading = lexical::reading("x.jsx", &source);
    assert!(
        reading
            .ranges
            .iter()
            .all(|(_, _, context)| *context != lexical::Context::Comment),
        "what the budget leaves unread is code, never trivia"
    );
}
