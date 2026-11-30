//! A helper cut out of `const`, `unsafe`, `async` or `extern` functions must still compile.
//!
//! Each fixture crate pins, in its own tests, the values its functions compute — some of them in
//! a `const` item, which only a `const fn` may compute. The plan is applied and the crate's
//! tests run: a helper a `const fn` cannot call (E0015), or one that needs `unsafe` it lacks
//! (E0133), fails here.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";

/// A four-line window over `x: u32` that defines `total`, at the given indentation.
fn window(indent: &str) -> String {
    [
        "let base: u32 = x + 1;",
        "let twice: u32 = base * 2;",
        "let more: u32 = twice + 3;",
        "let total: u32 = more * 4;",
    ]
    .iter()
    .map(|line| [indent, line, "\n"].concat())
    .collect()
}

/// `head name(x: u32) -> u32` holding the window, ending in `total <op> tag`.
fn holder(indent: &str, head: &str, name: &str, tag: u32, op: &str) -> String {
    format!(
        "{indent}{head} {name}(x: u32) -> u32 {{\n{indent}    let tag: u32 = {tag};\n{}{indent}    total {op} tag\n{indent}}}\n",
        window(&format!("{indent}    "))
    )
}

fn tests_module(asserts: &[&str]) -> String {
    let body = asserts
        .iter()
        .map(|line| ["        ", line, "\n"].concat())
        .collect::<String>();
    format!("\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn values() {{\n{body}    }}\n}}\n")
}

fn repository(name: &str, files: &[(&str, String)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-qualifiers-{}-{name}", std::process::id()));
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

/// Runs `tool` unscoped and returns its plan, which must be complete.
fn planned(state: &RepositoryState, tool: &str) -> Value {
    let answer = RefactorSession::read_only()
        .call(state, tool, &json!({}))
        .expect("tool answers");
    assert_eq!(status_of(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("COMPLETE"),
        "{answer:?}"
    );
    answer.get("plan").cloned().expect("plan")
}

/// Previews and applies `plan`.
fn apply(state: &RepositoryState, plan: &Value) {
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
}

/// Runs the fixture crate's own tests.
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

/// Plans `tool` over `files`, applies the plan, runs the crate's tests, and returns `file`.
fn applied(name: &str, tool: &str, files: &[(&str, String)], file: &str) -> String {
    let root = repository(name, files);
    fixture_tests_pass(&root);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let plan = planned(engine.state(), tool);
    apply(engine.state(), &plan);
    fixture_tests_pass(&root);
    let text = fs::read_to_string(root.join(file)).expect("applied file");
    let _ = fs::remove_dir_all(&root);
    text
}

#[test]
fn extract_window_from_const_fns_their_constants_call_keeps_building() {
    let source = format!(
        "{}\n{}\npub const A: u32 = pa(1);\npub const B: u32 = pb(1);\n{}",
        holder("", "pub const fn", "pa", 1, "+"),
        holder("", "pub const fn", "pb", 2, "*"),
        tests_module(&[
            "assert_eq!(super::A, 29);",
            "assert_eq!(super::B, 56);",
            "assert_eq!(super::pa(2), 37);",
        ])
    );
    let text = applied(
        "const-fn",
        "extract_window",
        &[
            ("src/lib.rs", "pub mod cf;\n".to_owned()),
            ("src/cf.rs", source),
        ],
        "src/cf.rs",
    );
    assert!(
        text.contains("\nconst fn total_block(x: u32) -> u32 {"),
        "{text}"
    );
}

#[test]
fn extract_window_from_a_const_and_a_plain_method_in_crlf_keeps_building() {
    let source = format!(
        "pub struct Calc;\n\nimpl Calc {{\n{}\n{}}}\n\npub const A: u32 = Calc::pa(1);\n{}",
        holder("    ", "pub const fn", "pa", 1, "+"),
        holder("    ", "pub fn", "pb", 2, "*"),
        tests_module(&[
            "assert_eq!(super::A, 29);",
            "assert_eq!(super::Calc::pb(1), 56);",
        ])
    )
    .replace('\n', "\r\n");
    let text = applied(
        "const-method-crlf",
        "extract_window",
        &[
            ("src/lib.rs", "pub mod cm;\n".to_owned()),
            ("src/cm.rs", source),
        ],
        "src/cm.rs",
    );
    assert!(
        text.contains("\r\nconst fn total_block(x: u32) -> u32 {\r\n"),
        "{text:?}"
    );
    assert!(!text.replace("\r\n", "").contains('\n'), "{text:?}");
}

#[test]
fn extract_window_from_const_fns_in_two_files_keeps_building() {
    let lib = format!(
        "pub mod p;\npub mod r;\n\npub const SUM: u32 = p::first(1) + r::second(1);\n{}",
        tests_module(&["assert_eq!(super::SUM, 85);"])
    );
    let text = applied(
        "const-two-files",
        "extract_window",
        &[
            ("src/lib.rs", lib),
            ("src/p.rs", holder("", "pub const fn", "first", 1, "+")),
            ("src/r.rs", holder("", "pub const fn", "second", 2, "*")),
        ],
        "src/p.rs",
    );
    assert!(
        text.contains("pub(crate) const fn total_block(x: u32) -> u32"),
        "{text}"
    );
}

#[test]
fn extract_window_from_unsafe_fns_reading_a_union_keeps_building() {
    let holder = |name: &str, tag: u32| {
        format!(
            "pub unsafe fn {name}(b: Bits) -> u32 {{\n    let tag: u32 = {tag};\n    let base: u32 = b.i + 1;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n    total + tag\n}}\n"
        )
    };
    let source = format!(
        "#[derive(Clone, Copy)]\npub union Bits {{\n    pub i: u32,\n    pub f: f32,\n}}\n\n{}\n{}{}",
        holder("pa", 1),
        holder("pb", 2),
        tests_module(&[
            "assert_eq!(unsafe { super::pa(super::Bits { i: 1 }) }, 29);",
            "assert_eq!(unsafe { super::pb(super::Bits { i: 1 }) }, 30);",
        ])
    );
    let text = applied(
        "unsafe-union",
        "extract_window",
        &[
            ("src/lib.rs", "pub mod un;\n".to_owned()),
            ("src/un.rs", source),
        ],
        "src/un.rs",
    );
    assert!(text.contains("\nunsafe fn total_block("), "{text}");
    assert_eq!(text.matches("= unsafe { total_block(").count(), 2, "{text}");
}

#[test]
fn extract_window_from_unsafe_async_and_extern_fns_keeps_building() {
    let block_on = "    fn block_on<F: std::future::Future>(future: F) -> F::Output {\n        let mut future = std::pin::pin!(future);\n        let mut context = std::task::Context::from_waker(std::task::Waker::noop());\n        match future.as_mut().poll(&mut context) {\n            std::task::Poll::Ready(value) => value,\n            std::task::Poll::Pending => unreachable!(),\n        }\n    }\n";
    let checks = tests_module(&[
        "assert_eq!(unsafe { super::pa(1) }, 29);",
        "assert_eq!(block_on(super::pb(1)), 56);",
        "assert_eq!(super::pc(1), 25);",
    ])
    .replace("mod tests {\n", &format!("mod tests {{\n{block_on}\n"));
    let source = format!(
        "{}\n{}\n{}{checks}",
        holder("", "pub unsafe fn", "pa", 1, "+"),
        holder("", "pub async fn", "pb", 2, "*"),
        holder("", "pub extern \"C\" fn", "pc", 3, "-"),
    );
    let text = applied(
        "plain-mix",
        "extract_window",
        &[
            ("src/lib.rs", "pub mod pm;\n".to_owned()),
            ("src/pm.rs", source),
        ],
        "src/pm.rs",
    );
    assert!(text.contains("\nfn total_block(x: u32) -> u32 {"), "{text}");
}

/// `Rect` and `Square` with `area` methods headed `rect` and `square`, then `extra`.
fn shapes(rect: &str, square: &str, extra: &str) -> String {
    let method =
        |head: &str| format!("    {head} area(&self) -> u32 {{\n        self.w * self.h\n    }}\n");
    format!(
        "pub struct Rect {{\n    pub w: u32,\n    pub h: u32,\n}}\n\nimpl Rect {{\n{}}}\n\npub struct Square {{\n    pub w: u32,\n    pub h: u32,\n}}\n\nimpl Square {{\n{}}}\n{extra}",
        method(rect),
        method(square)
    )
}

#[test]
fn share_method_body_from_a_const_method_a_constant_calls_keeps_building() {
    let source = shapes(
        "pub const fn",
        "pub fn",
        &format!(
            "\npub const AREA: u32 = Rect {{ w: 2, h: 3 }}.area();\n{}",
            tests_module(&[
                "assert_eq!(super::AREA, 6);",
                "assert_eq!(super::Square { w: 4, h: 4 }.area(), 16);",
            ])
        ),
    );
    let text = applied(
        "share-const",
        "share_method_body",
        &[
            ("src/lib.rs", "pub mod shapes;\n".to_owned()),
            ("src/shapes.rs", source),
        ],
        "src/shapes.rs",
    );
    assert!(
        text.contains("\nconst fn area_of(w: u32, h: u32) -> u32 {"),
        "{text}"
    );
}

#[test]
fn share_method_body_from_unsafe_methods_keeps_building() {
    let source = shapes(
        "pub unsafe fn",
        "pub const unsafe fn",
        &tests_module(&[
            "assert_eq!(unsafe { super::Rect { w: 2, h: 3 }.area() }, 6);",
            "assert_eq!(unsafe { super::Square { w: 4, h: 4 }.area() }, 16);",
        ]),
    );
    let text = applied(
        "share-unsafe",
        "share_method_body",
        &[
            ("src/lib.rs", "pub mod shapes;\n".to_owned()),
            ("src/shapes.rs", source),
        ],
        "src/shapes.rs",
    );
    assert!(
        text.contains("\nconst unsafe fn area_of(w: u32, h: u32) -> u32 {"),
        "{text}"
    );
    assert_eq!(
        text.matches("unsafe { area_of(self.w, self.h) }").count(),
        2,
        "{text}"
    );
}

#[test]
fn extract_duplicate_of_const_fns_constants_call_keeps_building() {
    let copy = |constant: &str, argument: u32| {
        format!(
            "const fn twice(x: u32) -> u32 {{\n    x * 2\n}}\n\npub const {constant}: u32 = twice({argument});\n"
        )
    };
    let lib = format!(
        "pub mod alpha;\npub mod beta;\n{}",
        tests_module(&[
            "assert_eq!(crate::alpha::A, 4);",
            "assert_eq!(crate::beta::B, 6);",
        ])
    );
    let text = applied(
        "dup-const",
        "extract_duplicate",
        &[
            ("src/lib.rs", lib),
            ("src/alpha.rs", copy("A", 2)),
            ("src/beta.rs", copy("B", 3)),
        ],
        "src/beta.rs",
    );
    assert!(text.contains("use crate::alpha::twice;"), "{text}");
}
