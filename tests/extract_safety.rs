//! The extract planners must never change behaviour, lose code, or break the build.
//!
//! Each case is a gap the self-evaluation found. A plan is applied to a fixture crate whose own
//! tests pin the values the code computes, and those tests run afterwards: a plan that compiles
//! but computes something else fails here, and so does one that does not compile. Every file a
//! plan touches must parse with `syn` once applied.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-extract-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

fn status_of(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn node_id(state: &RepositoryState, kind: &NodeKind, file: &str, label: &str) -> String {
    let found = state.graph().nodes().iter().find(|node| {
        node.kind == *kind
            && node.label.trim_end_matches("()") == label
            && node.span.as_ref().is_some_and(|span| span.file == file)
    });
    let Some(node) = found else {
        let seen = state
            .graph()
            .nodes()
            .iter()
            .map(|node| format!("{:?} {} {:?}", node.kind, node.label, node.span))
            .collect::<Vec<_>>();
        panic!("missing {kind:?} {label} in {file}: {seen:?}");
    };
    node.id.as_str().to_owned()
}

fn call(state: &RepositoryState, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(state, tool, arguments)
        .expect("tool answers")
}

/// Previews and applies `plan`, then checks every file it touched still parses.
fn apply(root: &Path, state: &RepositoryState, plan: &Value) {
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan.clone(), "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
    for file in plan_files(plan) {
        let text = fs::read_to_string(root.join(&file)).expect("applied file");
        if let Err(error) = syn::parse_file(&text) {
            panic!("{file} no longer parses: {error}\n{text}");
        }
    }
}

fn plan_files(plan: &Value) -> Vec<String> {
    plan.get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.get("path").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Runs the fixture crate's tests — every target, integration tests included.
fn fixture_tests_pass(root: &Path) {
    let output = std::process::Command::new("cargo")
        .args(["test", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo test");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).expect("fixture file")
}

fn plan_of(answer: &Value) -> &Value {
    assert_eq!(status_of(answer), "PLANNED", "{answer:?}");
    answer.get("plan").expect("plan")
}

fn refused(answer: &Value) {
    assert!(
        matches!(status_of(answer), "NO_EDITS" | "UNPROVEN" | "BLOCKED"),
        "{answer:?}"
    );
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

const WINDOWS: &str = r#"//! Adversarial repeated windows.

pub fn label_a(name: String, n: u32) -> usize {
    let marker: usize = 1;
    let len: usize = name.len();
    let wide: usize = len * 2;
    let padded: usize = wide + 3;
    let total: usize = padded + n as usize;
    name.len() + total + marker
}

pub fn label_b(name: String, n: u32) -> usize {
    let marker: usize = 2;
    let len: usize = name.len();
    let wide: usize = len * 2;
    let padded: usize = wide + 3;
    let total: usize = padded + n as usize;
    name.len() * total * marker
}

pub fn shadow_a(x: u32) -> u32 {
    let total: u32 = 0;
    let base: u32 = x + 1;
    let scaled: u32 = base * 2;
    let shifted: u32 = scaled + 3;
    let total: u32 = shifted * 4;
    let picked = vec![total, 1];
    picked[0]
}

pub fn shadow_b(x: u32) -> u32 {
    let total: u32 = 5;
    let base: u32 = x + 1;
    let scaled: u32 = base * 2;
    let shifted: u32 = scaled + 3;
    let total: u32 = shifted * 4;
    let picked = vec![total, 2];
    picked[0] + picked[1]
}

pub fn widen_a<T: Into<u64> + Copy>(x: T) -> u64 {
    let k: u64 = 1;
    let raw: T = x;
    let wide: u64 = raw.into();
    let bumped: u64 = wide + 7;
    let out: u64 = bumped * 3;
    out + k
}

pub fn widen_b<T: Into<u64> + Copy>(x: T) -> u64 {
    let k: u64 = 2;
    let raw: T = x;
    let wide: u64 = raw.into();
    let bumped: u64 = wide + 7;
    let out: u64 = bumped * 3;
    out * k
}

pub fn build_a(seed: u32) -> u32 {
    let mut buf: String = String::new();
    buf.push_str("head;");
    buf.push_str("body;");
    buf.push_str("tail;");
    buf.push_str("end;");
    buf.len() as u32 + seed
}

pub fn build_b(seed: u32) -> u32 {
    let mut buf: String = String::from("x");
    buf.push_str("head;");
    buf.push_str("body;");
    buf.push_str("tail;");
    buf.push_str("end;");
    buf.len() as u32 * seed
}

pub fn printed_a(x: u32) -> String {
    let lead: u32 = 0;
    let one: u32 = x + 1;
    let two: u32 = one * 2;
    let three: u32 = two + 3;
    let lead: u32 = three * 4;
    format!("{lead}")
}

pub fn printed_b(x: u32) -> String {
    let lead: u32 = 9;
    let one: u32 = x + 1;
    let two: u32 = one * 2;
    let three: u32 = two + 3;
    let lead: u32 = three * 4;
    format!("{lead}!")
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::shadow_a(1), 28);
        assert_eq!(super::shadow_b(1), 30);
        assert_eq!(super::label_a("ab".to_owned(), 1), 11);
        assert_eq!(super::label_b("ab".to_owned(), 1), 32);
        assert_eq!(super::build_a(1), 20);
        assert_eq!(super::build_b(2), 40);
        assert_eq!(super::widen_a(2_u32), 28);
        assert_eq!(super::widen_b(2_u32), 54);
        assert_eq!(super::printed_a(1), "28");
        assert_eq!(super::printed_b(1), "28!");
    }
}
"#;

fn windows(name: &str) -> (PathBuf, Weavatrix) {
    let root = repository(
        name,
        &[
            ("src/lib.rs", "pub mod win_adv;\n"),
            ("src/win_adv.rs", WINDOWS),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    (root, engine)
}

fn window_for(name: &str, function: &str) -> (PathBuf, Weavatrix, Value) {
    let (root, engine) = windows(name);
    let id = node_id(
        engine.state(),
        &NodeKind::Function,
        "src/win_adv.rs",
        function,
    );
    let answer = call(engine.state(), "extract_window", &json!({"symbol": id}));
    (root, engine, answer)
}

#[test]
fn extract_window_keeps_an_output_read_only_inside_a_macro() {
    let (root, engine, answer) = window_for("win-macro", "shadow_a");
    let plan = plan_of(&answer);
    let text = format!("{plan:?}");
    assert!(text.contains("let total = "), "{text}");
    apply(&root, engine.state(), plan);
    fixture_tests_pass(&root);
}

#[test]
fn extract_window_keeps_an_output_read_only_by_a_format_capture() {
    let (root, engine, answer) = window_for("win-capture", "printed_a");
    let plan = plan_of(&answer);
    assert!(format!("{plan:?}").contains("let lead = "), "{plan:?}");
    apply(&root, engine.state(), plan);
    fixture_tests_pass(&root);
}

#[test]
fn extract_window_borrows_a_parameter_read_after_the_window() {
    let (root, engine, answer) = window_for("win-borrow", "label_a");
    let plan = plan_of(&answer);
    let text = format!("{plan:?}");
    assert!(text.contains("name: &String"), "{text}");
    assert!(text.contains("(&name, n)"), "{text}");
    apply(&root, engine.state(), plan);
    fixture_tests_pass(&root);
}

#[test]
fn extract_window_borrows_mutably_a_binding_a_method_mutates() {
    let (root, engine, answer) = window_for("win-mutate", "build_a");
    let plan = plan_of(&answer);
    let text = format!("{plan:?}");
    assert!(text.contains("buf: &mut String"), "{text}");
    assert!(text.contains("(&mut buf)"), "{text}");
    apply(&root, engine.state(), plan);
    fixture_tests_pass(&root);
}

#[test]
fn extract_window_refuses_a_window_typed_by_a_generic_parameter() {
    let (_root, _engine, answer) = window_for("win-generic", "widen_a");
    refused(&answer);
    assert!(format!("{answer:?}").contains("generic"), "{answer:?}");
}

#[test]
fn extract_window_unscoped_plan_keeps_behaviour() {
    let (root, engine) = windows("win-all");
    let answer = call(engine.state(), "extract_window", &json!({}));
    let plan = plan_of(&answer);
    assert!(!format!("{plan:?}").contains("<T>"), "{plan:?}");
    apply(&root, engine.state(), plan);
    fixture_tests_pass(&root);
}

fn test_crate(name: &str, lead: u32, tail: &str) -> String {
    format!(
        "fn score_{name}(a: u32, b: u32) -> u32 {{\n    let lead: u32 = {lead};\n    let joined: u32 = a + b;\n    let squared: u32 = joined * joined;\n    let trimmed: u32 = squared % 97;\n    let mixed: u32 = trimmed ^ 5;\n    {tail}\n}}\n\n#[test]\nfn {name}() {{\n    assert_eq!(score_{name}(2, 3), score_{name}(3, 2));\n}}\n"
    )
}

#[test]
fn extract_window_never_shares_across_integration_test_crates() {
    let a = test_crate("a", 1, "mixed + lead");
    let b = test_crate("b", 2, "mixed * lead");
    let root = repository(
        "win-tests",
        &[
            ("src/lib.rs", "pub fn present() {}\n"),
            ("tests/fx_win_a.rs", &a),
            ("tests/fx_win_b.rs", &b),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = call(engine.state(), "extract_window", &json!({}));
    refused(&answer);
    assert!(format!("{answer:?}").contains("crate"), "{answer:?}");
}

#[test]
fn extract_window_refuses_a_type_name_that_differs_between_modules() {
    let body = "    let more: Unit = seed + 1;\n    let most: Unit = more * 2;\n    let again: Unit = most + 3;\n    let total: Unit = again * 5;\n";
    let left = format!(
        "pub type Unit = u32;\n\npub fn left(seed: Unit) -> u64 {{\n    let tag: u64 = 1;\n{body}    u64::from(total) + tag\n}}\n"
    );
    let right = format!(
        "pub type Unit = u64;\n\npub fn right(seed: Unit) -> u64 {{\n    let tag: u64 = 2;\n{body}    total * tag\n}}\n"
    );
    let root = repository(
        "win-alias",
        &[
            ("src/lib.rs", "pub mod left;\npub mod right;\n"),
            ("src/left.rs", &left),
            ("src/right.rs", &right),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = call(engine.state(), "extract_window", &json!({}));
    refused(&answer);
    assert!(format!("{answer:?}").contains("Unit"), "{answer:?}");
}

const PLATFORM: &str = r"pub fn platform_base(a: u64, b: u64) -> u64 {
    a + b
}

#[cfg(unix)]
pub fn platform_score(a: u64, b: u64) -> u64 {
    let unix_bias: u64 = 3;
    let sum: u64 = a + b;
    let spread: u64 = sum * 4;
    let folded: u64 = spread ^ 0xff;
    let score: u64 = folded % 1000;
    score + unix_bias
}

#[cfg(windows)]
pub fn platform_score(a: u64, b: u64) -> u64 {
    let windows_bias: u64 = 5;
    let sum: u64 = a + b;
    let spread: u64 = sum * 4;
    let folded: u64 = spread ^ 0xff;
    let score: u64 = folded % 1000;
    score + windows_bias
}

#[cfg(windows)]
pub fn platform_score_alt(a: u64, b: u64) -> u64 {
    let alt_bias: u64 = 11;
    let sum: u64 = a + b;
    let spread: u64 = sum * 4;
    let folded: u64 = spread ^ 0xff;
    let score: u64 = folded % 1000;
    score * alt_bias
}
";

#[test]
fn extract_window_shares_the_copies_under_one_cfg() {
    let root = repository(
        "win-cfg",
        &[("src/lib.rs", "pub mod win;\n"), ("src/win.rs", PLATFORM)],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let id = node_id(
        engine.state(),
        &NodeKind::Function,
        "src/win.rs",
        "platform_score_alt",
    );
    let answer = call(engine.state(), "extract_window", &json!({"symbol": id}));
    let plan = plan_of(&answer);
    let text = format!("{plan:?}");
    assert!(text.contains("#[cfg(windows)]\\nfn score_block"), "{text}");
    let extracted = answer
        .get("extracted")
        .and_then(Value::as_array)
        .expect("extracted");
    assert_eq!(extracted[0].get("sites").and_then(Value::as_u64), Some(2));
    apply(&root, engine.state(), plan);
    let after = read(&root, "src/win.rs");
    assert!(
        after.contains("let unix_bias: u64 = 3;\n    let sum: u64 = a + b;"),
        "{after}"
    );
    fixture_tests_pass(&root);
}

#[test]
fn unscoped_extract_window_summarizes_what_it_kept() {
    let source = (0..25)
        .flat_map(|index| {
            ["left", "right"].map(|side| {
                format!(
                    "fn {side}_{index}() -> u32 {{\n    let scale = 3;\n    let banner = \"{side}\";\n    let width: u32 = scale;\n    let height: u32 = {index};\n    let area: u32 = width * height;\n    let padded: u32 = area + height;\n    banner.len() as u32 + padded\n}}\n\n"
                )
            })
        })
        .collect::<String>();
    let root = repository("win-noise", &[("src/lib.rs", &source)]);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = call(engine.state(), "extract_window", &json!({}));
    assert_eq!(status_of(&answer), "NO_EDITS", "{answer:?}");
    let listed = answer
        .get("kept")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert!(listed <= 20, "{listed} rows: {answer:?}");
    assert_eq!(answer.get("keptCount").and_then(Value::as_u64), Some(25));
    let by_reason = answer.get("keptByReason").expect("keptByReason");
    assert_eq!(
        by_reason
            .get("a binding has no written type")
            .and_then(Value::as_u64),
        Some(25),
        "{by_reason:?}"
    );
}

const ALPHA: &str = r"//! Duplicate fixtures, first module.

const LIMIT: u32 = 10;

fn cap(x: u32) -> u32 {
    x.min(LIMIT)
}

mod nested {
    fn tripled(x: u32) -> u32 { x * 3 }

    pub(super) fn run(x: u32) -> u32 {
        tripled(x)
    }
}

fn halve(x: u32) -> u32 {
    x / 2
}

pub(super) fn shout(s: &str) -> String {
    s.to_uppercase()
}

pub fn alpha_cap(x: u32) -> u32 {
    cap(x)
}

pub fn alpha_nested(x: u32) -> u32 {
    nested::run(x)
}

pub fn alpha_halve(x: u32) -> u32 {
    halve(x)
}

pub fn alpha_shout(s: &str) -> String {
    shout(s)
}
";

const BETA: &str = r"//! Duplicate fixtures, second module.

const LIMIT: u32 = 99;

fn cap(x: u32) -> u32 {
    x.min(LIMIT)
}

fn tripled(x: u32) -> u32 { x * 3 }

fn hidden_twin(x: u64) -> u64 {
    x.rotate_left(3) ^ 0x5a
}

/// Halves.
#[inline]
fn halve(x: u32) -> u32 {
    x / 2
}

pub(super) fn shout(s: &str) -> String {
    s.to_uppercase()
}

pub fn beta_cap(x: u32) -> u32 {
    cap(x)
}

pub fn beta_tripled(x: u32) -> u32 {
    tripled(x)
}

pub fn beta_hidden(x: u64) -> u64 {
    hidden_twin(x)
}

pub fn halve_checked(x: u32) -> u32 {
    let h = halve(x);
    assert_eq!(halve(x), h);
    h
}

pub fn beta_shout(s: &str) -> String {
    shout(s)
}

#[cfg(test)]
mod tests {
    use super::halve;

    #[test]
    fn halves() {
        assert_eq!(halve(8), 4);
    }
}
";

const GAMMA: &str = "//! A third module that imports beta's copy.\n\nuse super::beta::shout;\n\npub fn gamma_shout(s: &str) -> String {\n    shout(s)\n}\n";

const INNER: &str = "//! The first copy by place, behind a private module.\n\nfn hidden_twin(x: u64) -> u64 {\n    x.rotate_left(3) ^ 0x5a\n}\n\npub(super) fn hidden_entry(x: u64) -> u64 {\n    hidden_twin(x)\n}\n";

const CHECKS: &str = r#"use crate::fx::{alpha, beta, gamma};

#[test]
fn behaviour_is_unchanged() {
    assert_eq!(alpha::alpha_cap(50), 10);
    assert_eq!(beta::beta_cap(50), 50);
    assert_eq!(alpha::alpha_nested(2), 6);
    assert_eq!(beta::beta_tripled(2), 6);
    assert_eq!(beta::beta_hidden(1), crate::fx::hidden(1));
    assert_eq!(alpha::alpha_halve(8), 4);
    assert_eq!(beta::halve_checked(8), 4);
    assert_eq!(beta::beta_shout("a"), "A");
    assert_eq!(alpha::alpha_shout("c"), "C");
    assert_eq!(gamma::gamma_shout("b"), "B");
}
"#;

fn duplicates(name: &str) -> (PathBuf, Weavatrix) {
    let status = "fn status() -> u32 {\n    7\n}\n";
    let it_a = format!(
        "{status}\n#[test]\nfn a() {{\n    let value = status();\n    assert_eq!(value, 7);\n}}\n"
    );
    let it_b = format!(
        "{status}\n#[test]\nfn b() {{\n    let value = status();\n    assert_eq!(value, 7);\n}}\n"
    );
    let root = repository(
        name,
        &[
            ("src/lib.rs", "pub mod fx;\n\n#[cfg(test)]\nmod checks;\n"),
            ("src/checks.rs", CHECKS),
            (
                "src/fx/mod.rs",
                "pub mod alpha;\nmod a_priv;\npub mod beta;\npub mod gamma;\n\npub fn hidden(x: u64) -> u64 {\n    a_priv::use_inner(x)\n}\n",
            ),
            ("src/fx/alpha.rs", ALPHA),
            ("src/fx/beta.rs", BETA),
            ("src/fx/gamma.rs", GAMMA),
            (
                "src/fx/a_priv/mod.rs",
                "//! A private module with a private child.\nmod inner;\n\npub(super) fn use_inner(x: u64) -> u64 {\n    inner::hidden_entry(x)\n}\n",
            ),
            ("src/fx/a_priv/inner.rs", INNER),
            ("tests/it_a.rs", &it_a),
            ("tests/it_b.rs", &it_b),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    (root, engine)
}

fn duplicate_of(name: &str, file: &str, function: &str) -> (PathBuf, Weavatrix, Value) {
    let (root, engine) = duplicates(name);
    let id = node_id(engine.state(), &NodeKind::Function, file, function);
    let answer = call(engine.state(), "extract_duplicate", &json!({"symbol": id}));
    (root, engine, answer)
}

#[test]
fn extract_duplicate_refuses_a_body_whose_names_differ_per_module() {
    let (_root, _engine, answer) = duplicate_of("dup-limit", "src/fx/alpha.rs", "cap");
    refused(&answer);
    assert!(format!("{answer:?}").contains("LIMIT"), "{answer:?}");
}

#[test]
fn extract_duplicate_keeps_calls_inside_macros_working() {
    let (root, engine, answer) = duplicate_of("dup-macro", "src/fx/alpha.rs", "halve");
    let plan = plan_of(&answer);
    apply(&root, engine.state(), plan);
    let beta = read(&root, "src/fx/beta.rs");
    assert!(beta.contains("use crate::fx::alpha::halve;"), "{beta}");
    assert!(!beta.contains("fn halve("), "{beta}");
    assert!(beta.contains("let h = halve(x);"), "{beta}");
    assert!(!beta.contains("\n\n\n"), "{beta}");
    fixture_tests_pass(&root);
}

#[test]
fn extract_duplicate_keeps_imports_of_the_removed_copy_working() {
    let (root, engine, answer) = duplicate_of("dup-import", "src/fx/alpha.rs", "shout");
    let plan = plan_of(&answer);
    apply(&root, engine.state(), plan);
    let beta = read(&root, "src/fx/beta.rs");
    assert!(
        beta.contains("pub(super) use crate::fx::alpha::shout;"),
        "{beta}"
    );
    assert_eq!(read(&root, "src/fx/gamma.rs"), GAMMA);
    fixture_tests_pass(&root);
}

#[test]
fn extract_duplicate_keeps_a_copy_every_module_can_reach() {
    let (root, engine, answer) = duplicate_of("dup-reach", "src/fx/beta.rs", "tripled");
    let plan = plan_of(&answer);
    apply(&root, engine.state(), plan);
    let alpha = read(&root, "src/fx/alpha.rs");
    assert!(
        alpha.contains("    use crate::fx::beta::tripled;"),
        "{alpha}"
    );
    fixture_tests_pass(&root);
}

#[test]
fn extract_duplicate_does_not_keep_a_copy_behind_a_private_module() {
    let (root, engine, answer) = duplicate_of("dup-private", "src/fx/beta.rs", "hidden_twin");
    let plan = plan_of(&answer);
    apply(&root, engine.state(), plan);
    let inner = read(&root, "src/fx/a_priv/inner.rs");
    assert!(
        inner.contains("use crate::fx::beta::hidden_twin;"),
        "{inner}"
    );
    fixture_tests_pass(&root);
}

#[test]
fn extract_duplicate_never_shares_across_test_crates() {
    let (_root, engine) = duplicates("dup-crates");
    let answer = call(engine.state(), "extract_duplicate", &json!({}));
    let text = format!("{answer:?}");
    if let Some(plan) = answer.get("plan") {
        assert!(
            plan_files(plan)
                .iter()
                .all(|file| !file.starts_with("tests/")),
            "{text}"
        );
    }
    assert!(text.contains("another crate"), "{text}");
}

#[test]
fn extract_duplicate_unscoped_plan_keeps_behaviour() {
    let (root, engine) = duplicates("dup-all");
    let answer = call(engine.state(), "extract_duplicate", &json!({}));
    let plan = plan_of(&answer);
    apply(&root, engine.state(), plan);
    let alpha = read(&root, "src/fx/alpha.rs");
    assert!(alpha.contains("fn cap(x: u32)"), "{alpha}");
    fixture_tests_pass(&root);
}
