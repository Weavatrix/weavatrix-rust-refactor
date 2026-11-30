//! A binding `organize_imports` leaves in place is held, not an uncertain reference.
//!
//! The planner answered `COMPLETE` for a Rust file `syn` proves while listing the bindings it
//! kept under `uncertain`; `apply_edit_plan` copied that list into the plan as its
//! `uncertainReferences`, then called the plan self-contradictory and reported it `PARTIAL`. A
//! kept binding is untouched by the plan, so it is listed under `held` with its reason, the plan
//! carries no uncertain reference for it, and the planner, the preview and the apply give the
//! same label.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const NUMBERS: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn two() -> u32 {\n    2\n}\n\npub fn three() -> u32 {\n    3\n}\n";

const CALL_TWO: &str =
    "#[macro_export]\nmacro_rules! call_two {\n    () => {\n        two()\n    };\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-oi-held-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    let rust = files.iter().any(|(path, _)| {
        Path::new(path)
            .extension()
            .is_some_and(|extension| extension == "rs")
    });
    if rust && !files.iter().any(|(path, _)| *path == "Cargo.toml") {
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

/// The `held` entry of `binding`.
fn held<'a>(answer: &'a Value, binding: &str) -> Option<&'a Value> {
    answer
        .get("held")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| text(entry, "binding") == binding)
}

fn removed(answer: &Value) -> Vec<String> {
    let mut names = answer
        .get("removed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// What one plan said at each step: the planner's answer, its preview and its apply.
struct Steps {
    planned: Value,
    preview: Value,
    applied: Value,
}

/// Plans `file`, previews the plan and applies it, all in one session.
fn plan_preview_apply(root: &Path, file: &str) -> Steps {
    let state = open(root);
    let session = RefactorSession::new(true);
    let planned = session
        .call(&state, "organize_imports", &json!({"file": file}))
        .expect("declared tool");
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").cloned().expect("plan");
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
    Steps {
        planned,
        preview,
        applied,
    }
}

/// The planner, the preview and the apply agree on `label`, and none of them lists a held
/// binding as uncertain or calls the plan contradictory.
fn assert_one_label(steps: &Steps, label: &str) {
    for (step, answer) in [
        ("planner", &steps.planned),
        ("preview", &steps.preview),
        ("apply", &steps.applied),
    ] {
        assert_eq!(text(answer, "completeness"), label, "{step}: {answer:?}");
        assert!(
            answer.get("uncertainReferences").is_none(),
            "{step}: a held binding is listed as an uncertain reference: {answer:?}"
        );
        assert!(
            answer.get("uncertain").is_none(),
            "{step}: held bindings are not uncertain: {answer:?}"
        );
        assert!(
            !warnings(answer)
                .iter()
                .any(|warning| warning.contains("claims COMPLETE")),
            "{step}: the plan contradicts itself: {answer:?}"
        );
    }
    let plan = steps.planned.get("plan").expect("plan");
    assert!(
        plan.get("uncertainReferences").is_none(),
        "the plan carries a held binding as uncertain: {plan:?}"
    );
}

fn cargo_check(root: &Path) -> (bool, String) {
    let output = Command::new("cargo")
        .args(["check", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

#[test]
fn a_complete_rust_plan_holding_a_macro_binding_previews_and_applies_complete() {
    let root = repository(
        "macro",
        &[
            ("src/lib.rs", "pub mod macros;\npub mod a;\npub mod b;\n"),
            ("src/macros.rs", CALL_TWO),
            ("src/b.rs", NUMBERS),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\n\npub fn run() -> u32 {\n    one() + crate::call_two!()\n}\n",
            ),
        ],
    );
    let steps = plan_preview_apply(&root, "src/a.rs");
    let (built, said) = cargo_check(&root);
    let _ = fs::remove_dir_all(&root);
    assert_one_label(&steps, "COMPLETE");
    assert_eq!(removed(&steps.planned), ["three"], "{:?}", steps.planned);
    let entry = held(&steps.planned, "two").expect("two is held");
    assert_eq!(text(entry, "kind"), "HELD", "{entry:?}");
    assert_eq!(text(entry, "macro"), "call_two", "{entry:?}");
    assert!(built, "{said}");
}

#[test]
fn a_crlf_rust_plan_holding_a_trait_and_a_renamed_macro_stays_complete() {
    // A CamelCase trait used only through its method, and `two` reached through a macro
    // imported under another name; `three` is the only removal.
    let source = "use std::fmt::Write;\nuse crate::macros_alias::ct;\nuse crate::b::{one, three, two};\n\npub fn run() -> String {\n    let mut text = String::new();\n    let _ = write!(text, \"{}\", one() + ct!());\n    text\n}\n";
    let root = repository(
        "crlf",
        &[
            (
                "src/lib.rs",
                "pub mod macros;\r\npub mod macros_alias;\r\npub mod a;\r\npub mod b;\r\n",
            ),
            ("src/macros.rs", &CALL_TWO.replace('\n', "\r\n")),
            ("src/macros_alias.rs", "pub use crate::call_two as ct;\r\n"),
            ("src/b.rs", &NUMBERS.replace('\n', "\r\n")),
            ("src/a.rs", &source.replace('\n', "\r\n")),
        ],
    );
    let steps = plan_preview_apply(&root, "src/a.rs");
    let (built, said) = cargo_check(&root);
    let _ = fs::remove_dir_all(&root);
    assert_one_label(&steps, "COMPLETE");
    assert_eq!(removed(&steps.planned), ["three"], "{:?}", steps.planned);
    assert!(
        held(&steps.planned, "Write").is_some(),
        "{:?}",
        steps.planned
    );
    assert!(held(&steps.planned, "two").is_some(), "{:?}", steps.planned);
    assert!(built, "{said}");
}

#[test]
fn a_held_binding_in_a_nested_test_module_keeps_the_plan_complete() {
    let root = repository(
        "nested",
        &[
            ("src/lib.rs", "pub mod b;\npub mod a;\n"),
            ("src/b.rs", NUMBERS),
            (
                "src/a.rs",
                "pub fn run() -> u32 {\n    crate::b::one()\n}\n\n#[cfg(test)]\nmod tests {\n    use std::io::Read;\n    use crate::b::{three, two};\n\n    #[test]\n    fn runs() {\n        assert_eq!(super::run() + two(), 3);\n    }\n}\n",
            ),
        ],
    );
    let steps = plan_preview_apply(&root, "src/a.rs");
    let (built, said) = cargo_check(&root);
    let _ = fs::remove_dir_all(&root);
    assert_one_label(&steps, "COMPLETE");
    assert_eq!(removed(&steps.planned), ["three"], "{:?}", steps.planned);
    assert!(
        held(&steps.planned, "Read").is_some(),
        "{:?}",
        steps.planned
    );
    assert!(built, "{said}");
}

#[test]
fn a_lexical_only_javascript_plan_is_partial_for_its_gate_not_for_its_held_default_import() {
    let root = repository(
        "js",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/lib.js",
                "export default function main() {\n  return 0\n}\nexport function one() {\n  return 1\n}\nexport function two() {\n  return 2\n}\n",
            ),
            (
                "src/a.js",
                "import main, { one, two } from './lib.js'\n\nexport function run() {\n  return one()\n}\n",
            ),
        ],
    );
    let steps = plan_preview_apply(&root, "src/a.js");
    let _ = fs::remove_dir_all(&root);
    assert_one_label(&steps, "PARTIAL");
    assert_eq!(removed(&steps.planned), ["two"], "{:?}", steps.planned);
    assert!(
        held(&steps.planned, "main").is_some(),
        "{:?}",
        steps.planned
    );
    for answer in [&steps.preview, &steps.applied] {
        assert!(
            warnings(answer)
                .iter()
                .any(|warning| warning == "SYNTAX_CHECK_LEXICAL_ONLY"),
            "the reason the plan is PARTIAL is carried: {answer:?}"
        );
    }
}

#[test]
fn a_lexical_only_python_plan_is_partial_for_its_gate_not_for_its_held_bare_import() {
    let root = repository(
        "py",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/a.py",
                "import os\r\nfrom os.path import join, sep\r\n\r\n\r\ndef run():\r\n    return join('a', 'b')\r\n",
            ),
        ],
    );
    let steps = plan_preview_apply(&root, "pkg/a.py");
    let a = fs::read_to_string(root.join("pkg/a.py")).expect("a.py");
    let _ = fs::remove_dir_all(&root);
    assert_one_label(&steps, "PARTIAL");
    assert_eq!(removed(&steps.planned), ["sep"], "{:?}", steps.planned);
    assert!(held(&steps.planned, "os").is_some(), "{:?}", steps.planned);
    assert!(
        a.starts_with("import os\r\nfrom os.path import join\r\n"),
        "{a:?}"
    );
}

#[test]
fn an_answer_that_removes_nothing_lists_its_holds_under_held() {
    let root = repository(
        "none",
        &[
            ("src/lib.rs", "pub mod b;\npub mod a;\n"),
            ("src/b.rs", NUMBERS),
            (
                "src/a.rs",
                "use std::fmt::Write as fmt_write;\n\npub fn run() -> String {\n    let mut text = String::new();\n    let _ = text.write_str(\"x\");\n    text\n}\n",
            ),
        ],
    );
    let answer = RefactorSession::read_only()
        .call(
            &open(&root),
            "organize_imports",
            &json!({"file": "src/a.rs"}),
        )
        .expect("declared tool");
    let _ = fs::remove_dir_all(&root);
    assert_eq!(text(&answer, "status"), "NO_UNUSED_IMPORTS", "{answer:?}");
    assert!(answer.get("uncertain").is_none(), "{answer:?}");
    assert!(held(&answer, "fmt_write").is_some(), "{answer:?}");
    assert!(text(&answer, "reason").contains("see held"), "{answer:?}");
}

#[test]
fn a_snake_case_alias_of_a_camel_case_item_is_held_for_what_it_renames() {
    // `fmt_write` and `read_trait` are not CamelCase; the items they rename are. `Write` is.
    let root = repository(
        "alias",
        &[
            ("src/lib.rs", "pub mod b;\npub mod a;\n"),
            ("src/b.rs", NUMBERS),
            (
                "src/a.rs",
                "use std::fmt::Write as fmt_write;\nuse std::{io::Read as read_trait, fmt::Debug};\nuse crate::b::{one, two};\n\npub fn run() -> String {\n    let mut text = String::new();\n    let _ = text.write_str(\"x\");\n    let _ = one();\n    text\n}\n",
            ),
        ],
    );
    let answer = RefactorSession::read_only()
        .call(
            &open(&root),
            "organize_imports",
            &json!({"file": "src/a.rs"}),
        )
        .expect("declared tool");
    let _ = fs::remove_dir_all(&root);
    assert_eq!(removed(&answer), ["two"], "{answer:?}");
    for alias in ["fmt_write", "read_trait"] {
        let reason = held(&answer, alias).map_or("", |entry| text(entry, "reason"));
        assert!(
            reason.starts_with("it renames a CamelCase item"),
            "{alias}: {answer:?}"
        );
    }
    let reason = held(&answer, "Debug").map_or("", |entry| text(entry, "reason"));
    assert!(
        reason.starts_with("a CamelCase import can be a trait"),
        "{answer:?}"
    );
}
