//! Adversarial checks of the completeness labels of `edit_symbol`, `organize_imports`,
//! `extract_window`, `extract_duplicate`, `share_method_body`, `delete_closure` and
//! `remove_duplicates`, written independently of the labels' own tests.
//!
//! Each check either holds a label to a result it must reach (a `COMPLETE` plan is applied and
//! built), or states a property any future planner must keep: a plan that is answered at all must
//! still build and keep the fixture's behaviour, which a test in the fixture pins.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-p1b-adv-{}-{name}", std::process::id()));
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

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let answer = RefactorSession::read_only()
        .call(&open(root), tool, arguments)
        .expect("declared tool");
    let _ = fs::remove_dir_all(root);
    answer
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn has_warning(value: &Value, warning: &str) -> bool {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(warning)))
}

fn assert_lexical_only(answer: &Value) {
    assert_eq!(text(answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(answer, "SYNTAX_CHECK_LEXICAL_ONLY"),
        "{answer:?}"
    );
}

/// Runs `cargo <command>` over the fixture; whether it succeeded, and what it printed.
fn cargo(root: &Path, command: &[&str]) -> (bool, String) {
    let output = Command::new("cargo")
        .args(command)
        .args(["--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), printed)
}

/// Plans with `tool`; a `PLANNED` answer is previewed and applied in the same session, and then
/// `cargo <command>` must pass over the result. Any other answer is returned untouched.
fn planned_result_passes(root: &Path, tool: &str, arguments: &Value, command: &[&str]) -> Value {
    let state = open(root);
    let session = RefactorSession::new(true);
    let answer = session
        .call(&state, tool, arguments)
        .expect("declared tool");
    if text(&answer, "status") == "PLANNED" {
        let plan = answer.get("plan").cloned().expect("plan");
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
        let (passed, printed) = cargo(root, command);
        assert!(passed, "{answer:?}\n{printed}");
    }
    let _ = fs::remove_dir_all(root);
    answer
}

fn file_id(root: &Path, file: &str) -> String {
    let state = open(root);
    let found = state
        .graph()
        .nodes()
        .iter()
        .find(|node| node.kind == NodeKind::File && node.label.replace('\\', "/") == file)
        .map(|node| node.id.as_str().to_owned());
    found.expect("the file is in the graph")
}

const ORGANIZE_B: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn two() -> u32 {\n    2\n}\n\npub fn three() -> u32 {\n    3\n}\n";

// ---------------------------------------------------------------------------------------------
// organize_imports
// ---------------------------------------------------------------------------------------------

#[test]
fn organize_imports_holds_a_binding_an_exported_macro_invoked_by_path_names() {
    let root = repository(
        "organize-path-macro",
        &[
            ("src/lib.rs", "pub mod macros;\npub mod a;\npub mod b;\n"),
            (
                "src/macros.rs",
                "#[macro_export]\nmacro_rules! call_two {\n    () => {\n        two()\n    };\n}\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\n\npub fn run() -> u32 {\n    one() + crate::call_two!()\n}\n",
            ),
        ],
    );
    let answer = planned_result_passes(
        &root,
        "organize_imports",
        &json!({"file": "src/a.rs"}),
        &["check"],
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(answer.get("removed"), Some(&json!(["three"])), "{answer:?}");
}

#[test]
fn organize_imports_a_crlf_rust_removal_is_complete_and_builds() {
    let root = repository(
        "organize-crlf",
        &[
            ("src/lib.rs", "pub mod a;\r\npub mod b;\r\n"),
            ("src/b.rs", &ORGANIZE_B.replace('\n', "\r\n")),
            (
                "src/a.rs",
                "use crate::b::{one, two};\r\n\r\npub fn run() -> u32 {\r\n    one()\r\n}\r\n",
            ),
        ],
    );
    let answer = planned_result_passes(
        &root,
        "organize_imports",
        &json!({"file": "src/a.rs"}),
        &["check"],
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(answer.get("removed"), Some(&json!(["two"])), "{answer:?}");
}

#[test]
fn organize_imports_typescript_and_go_plans_are_never_complete() {
    let root = repository(
        "organize-ts",
        &[
            (
                "src/a.ts",
                "import { a, b } from './x'\n\nexport function run(): number {\n  return a()\n}\n",
            ),
            (
                "src/x.ts",
                "export function a(): number { return 1 }\nexport function b(): number { return 2 }\n",
            ),
        ],
    );
    assert_lexical_only(&call(
        &root,
        "organize_imports",
        &json!({"file": "src/a.ts"}),
    ));
    let root = repository(
        "organize-go",
        &[(
            "src/a.go",
            "package a\n\nimport (\n\t\"fmt\"\n\t\"os\"\n)\n\nfunc Run() {\n\tfmt.Println(1)\n}\n",
        )],
    );
    let answer = call(&root, "organize_imports", &json!({"file": "src/a.go"}));
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// edit_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn edit_symbol_python_and_tsx_results_are_never_complete() {
    let root = repository(
        "edit-py",
        &[("pkg/m.py", "def add(a, b):\n    return a + b\n")],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "add",
            "operation": "replace_symbol_body",
            "content": "def add(a, b):\n    return b + a\n",
        }),
    );
    assert_lexical_only(&answer);
    let root = repository(
        "edit-tsx",
        &[(
            "src/a.tsx",
            "export function Add(a: number, b: number): number {\n  return a + b\n}\n",
        )],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "Add",
            "operation": "replace_symbol_body",
            "content": "export function Add(a: number, b: number): number {\n  return b + a\n}",
        }),
    );
    assert_lexical_only(&answer);
}

#[test]
fn edit_symbol_a_method_declared_again_in_another_impl_block_is_not_complete() {
    let root = repository(
        "edit-impl-twice",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub struct A;\n\nimpl A {\n    pub fn f(&self) -> u32 {\n        1\n    }\n}\n\nimpl A {\n    pub fn g(&self) -> u32 {\n        2\n    }\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "g",
            "operation": "insert_after_symbol",
            "content": "\n\n    pub fn f(&self) -> u32 {\n        3\n    }\n",
        }),
    );
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "NAME_ALREADY_DECLARED"), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// delete_closure
// ---------------------------------------------------------------------------------------------

#[test]
fn delete_closure_a_python_closure_is_never_complete() {
    let root = repository(
        "closure-py",
        &[(
            "pkg/svc.py",
            "def unused_helper():\n    return inner()\n\n\ndef inner():\n    return 2\n\n\ndef other():\n    return 3\n",
        )],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "unused_helper", "scope": "exclusive"}),
    );
    assert_lexical_only(&answer);
}

#[test]
fn delete_closure_a_connected_rust_file_delete_that_leaves_its_mod_is_partial() {
    let root = repository(
        "closure-connected-file",
        &[
            (
                "src/lib.rs",
                "mod gone;\n\npub fn keep() -> u32 {\n    1\n}\n",
            ),
            ("src/gone.rs", "pub fn gone_value() -> u32 {\n    2\n}\n"),
        ],
    );
    let id = file_id(&root, "src/gone.rs");
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": id, "scope": "connected"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "AFFECTED_USES_REMAIN"), "{answer:?}");
    assert!(
        has_warning(&answer, "UNEXPLAINED_OCCURRENCES"),
        "{answer:?}"
    );
}

#[test]
fn delete_closure_an_exclusive_file_delete_package_json_names_is_unproven() {
    let root = repository(
        "closure-package-main",
        &[
            (
                "package.json",
                "{\n  \"name\": \"x\",\n  \"main\": \"src/entry.js\"\n}\n",
            ),
            ("src/entry.js", "export function entry() {\n  return 1\n}\n"),
            ("src/other.js", "export function other() {\n  return 2\n}\n"),
        ],
    );
    let id = file_id(&root, "src/entry.js");
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": id, "scope": "exclusive"}),
    );
    assert_eq!(text(&answer, "status"), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn delete_closure_a_function_only_an_example_calls_is_unproven() {
    let root = repository(
        "closure-example",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn helper() -> u32 {\n    1\n}\n\npub fn other() -> u32 {\n    2\n}\n",
            ),
            (
                "examples/demo.rs",
                "fn main() {\n    println!(\"{}\", fixture::a::helper());\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "helper", "scope": "exclusive"}),
    );
    assert_eq!(text(&answer, "status"), "UNPROVEN", "{answer:?}");
}

#[test]
fn delete_closure_selecting_the_program_entry_point_is_blocked() {
    let root = repository(
        "closure-main",
        &[("src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n")],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "main", "scope": "exclusive"}),
    );
    assert_eq!(text(&answer, "status"), "BLOCKED", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// remove_duplicates
// ---------------------------------------------------------------------------------------------

#[test]
fn remove_duplicates_a_crlf_rust_removal_is_complete_and_builds() {
    let root = repository(
        "dupes-crlf",
        &[
            ("src/lib.rs", "pub mod one;\r\npub mod two;\r\n"),
            (
                "src/one.rs",
                "fn twice(x: u32) -> u32 {\r\n    x * 2\r\n}\r\n\r\npub fn run() -> u32 {\r\n    twice(2)\r\n}\r\n",
            ),
            (
                "src/two.rs",
                "fn twice(x: u32) -> u32 {\r\n    x * 2\r\n}\r\n\r\npub fn keep() {}\r\n",
            ),
        ],
    );
    let answer = planned_result_passes(&root, "remove_duplicates", &json!({}), &["check"]);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
}

#[test]
fn remove_duplicates_keeps_copies_outside_callers_may_reach() {
    let root = repository(
        "dupes-exported",
        &[
            ("src/lib.rs", "pub mod one;\npub mod two;\n"),
            (
                "src/one.rs",
                "pub fn twice(x: u32) -> u32 {\n    x * 2\n}\n\npub fn run() -> u32 {\n    twice(2)\n}\n",
            ),
            (
                "src/two.rs",
                "pub fn twice(x: u32) -> u32 {\n    x * 2\n}\n",
            ),
        ],
    );
    let answer = call(&root, "remove_duplicates", &json!({}));
    assert_ne!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert!(
        format!("{:?}", answer.get("kept")).contains("exported"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// extract_duplicate, extract_window, share_method_body
// ---------------------------------------------------------------------------------------------

/// Two traits named `Size`, whose `size` differ by 99.
const T1: &str = "pub trait Size {\n    fn size(&self) -> u32;\n}\n\nimpl Size for u32 {\n    fn size(&self) -> u32 {\n        *self + 1\n    }\n}\n";
const T2: &str = "pub trait Size {\n    fn size(&self) -> u32;\n}\n\nimpl Size for u32 {\n    fn size(&self) -> u32 {\n        *self + 100\n    }\n}\n";

#[test]
fn extract_duplicate_copies_whose_local_macros_differ_keep_their_behaviour() {
    let copy = |value: &str, run: &str, arg: &str| {
        format!(
            "macro_rules! k {{\n    () => {{\n        {value}\n    }};\n}}\n\nfn cap(x: u32) -> u32 {{\n    x + k!()\n}}\n\npub fn {run}() -> u32 {{\n    cap({arg})\n}}\n"
        )
    };
    let root = repository(
        "extract-macros",
        &[
            ("src/lib.rs", "pub mod alpha;\npub mod beta;\n"),
            ("src/alpha.rs", &copy("1", "alpha_run", "1")),
            ("src/beta.rs", &copy("2", "beta_run", "2")),
            (
                "tests/values.rs",
                "#[test]\nfn values() {\n    assert_eq!(fixture::alpha::alpha_run(), 2);\n    assert_eq!(fixture::beta::beta_run(), 4);\n}\n",
            ),
        ],
    );
    let answer = planned_result_passes(&root, "extract_duplicate", &json!({}), &["test"]);
    assert_ne!(text(&answer, "status"), "PLANNED", "{answer:?}");
}

#[test]
fn extract_window_windows_whose_traits_differ_by_inline_module_keep_their_behaviour() {
    let function = |name: &str, tail: &str| {
        format!(
            "pub fn {name}(a: u32, b: u32) -> u32 {{\n    let x: u32 = a + b;\n    let y: u32 = x.size();\n    let z: u32 = y + 3;\n    let w: u32 = z * 4;\n    w + {tail}\n}}\n"
        )
    };
    let source = format!(
        "use crate::t1::Size;\n\n{}\npub mod inner {{\n    use crate::t2::Size;\n\n{}}}\n",
        function("first", "1"),
        function("second", "2")
    );
    let root = repository(
        "window-inline",
        &[
            ("src/lib.rs", "pub mod t1;\npub mod t2;\npub mod a;\n"),
            ("src/t1.rs", T1),
            ("src/t2.rs", T2),
            ("src/a.rs", &source),
            (
                "tests/values.rs",
                "#[test]\nfn values() {\n    assert_eq!(fixture::a::first(1, 2), 29);\n    assert_eq!(fixture::a::inner::second(1, 2), 426);\n}\n",
            ),
        ],
    );
    planned_result_passes(&root, "extract_window", &json!({}), &["test"]);
}

#[test]
fn share_method_body_bodies_whose_traits_differ_by_inline_module_keep_their_behaviour() {
    let shape = |module: &str, traits: &str, name: &str| {
        format!(
            "pub mod {module} {{\n    use crate::{traits}::Size;\n\n    pub struct {name} {{\n        pub w: u32,\n        pub h: u32,\n    }}\n\n    impl {name} {{\n        pub fn measure(&self) -> u32 {{\n            self.w.size() + self.h\n        }}\n    }}\n}}\n"
        )
    };
    let source = format!("{}\n{}", shape("m1", "t1", "A"), shape("m2", "t2", "B"));
    let root = repository(
        "share-inline",
        &[
            ("src/lib.rs", "pub mod t1;\npub mod t2;\npub mod a;\n"),
            ("src/t1.rs", T1),
            ("src/t2.rs", T2),
            ("src/a.rs", &source),
            (
                "tests/values.rs",
                "#[test]\nfn values() {\n    assert_eq!(fixture::a::m1::A { w: 1, h: 2 }.measure(), 4);\n    assert_eq!(fixture::a::m2::B { w: 1, h: 2 }.measure(), 103);\n}\n",
            ),
        ],
    );
    planned_result_passes(&root, "share_method_body", &json!({}), &["test"]);
}
