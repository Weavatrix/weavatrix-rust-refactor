//! Uses no graph edge records, and the labels that must account for them.
//!
//! The group B planners label a plan `COMPLETE` only when every claim it makes is proven. These
//! are the claims an adversarial review found unproven under a `COMPLETE` label, each one a plan
//! that applied cleanly and then failed to build or silently shrank a public surface:
//!
//! * `organize_imports` removed a binding a macro expands to when the macro was imported under
//!   an alias, reached through another macro, or invoked from a child module through
//!   `use super::*`; and a trait imported under a snake-case alias. A binding is now held when
//!   any of those can reach it, and when a macro reached has no definition found and is not
//!   another crate's.
//! * `delete_closure` deleted the only crate root, which no `mod` line names (now `BLOCKED` in
//!   exclusive mode, `CRATE_ROOT` in connected mode), and deleted exported callees whose outside
//!   consumers are invisible (now `EXTERNAL_CONSUMERS_POSSIBLE`).
//! * `edit_symbol` inserted a declaration beside an import of the same name (now
//!   `NAME_ALREADY_DECLARED`).
//!
//! Each holds the property the label promises: a `COMPLETE` plan (no warning) applies and builds.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-hidden-{}-{name}", std::process::id()));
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

fn has_warning(value: &Value, warning: &str) -> bool {
    warnings(value).iter().any(|found| found == warning)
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

/// Plans with `tool` on a repository it leaves in place.
fn plan(root: &Path, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(&open(root), tool, arguments)
        .expect("declared tool")
}

/// Plans with `tool` and removes the repository.
fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let answer = plan(root, tool, arguments);
    let _ = fs::remove_dir_all(root);
    answer
}

/// Plans with `tool`, asserts the plan is genuinely complete, applies it and runs `cargo check`:
/// a `COMPLETE` label on a plan that does not build is the claim this file refuses.
fn complete_and_compiles(root: &Path, tool: &str, arguments: &Value) -> Value {
    let state = open(root);
    let session = RefactorSession::new(true);
    let answer = session
        .call(&state, tool, arguments)
        .expect("declared tool");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(warnings(&answer).is_empty(), "{answer:?}");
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
    let output = Command::new("cargo")
        .args(["check", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "labelled COMPLETE, but the applied plan does not build: {answer:?}\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_dir_all(root);
    answer
}

/// The reason `organize_imports` gave for leaving `binding` in place.
fn held_because(answer: &Value, binding: &str) -> String {
    answer
        .get("uncertain")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|row| text(row, "binding") == binding)
        .map(|row| text(row, "reason").to_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// organize_imports
// ---------------------------------------------------------------------------------------------

const ORGANIZE_B: &str = "pub fn one() -> u32 {\n    1\n}\n\npub fn two() -> u32 {\n    2\n}\n\npub fn three() -> u32 {\n    3\n}\n";

#[test]
fn organize_imports_a_macro_imported_under_an_alias_keeps_its_binding() {
    let root = repository(
        "organize-alias-macro",
        &[
            ("src/lib.rs", "pub mod macros;\npub mod a;\npub mod b;\n"),
            (
                "src/macros.rs",
                "macro_rules! call_two {\n    () => {\n        two()\n    };\n}\npub(crate) use call_two;\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\nuse crate::macros::call_two as ct;\n\npub fn run() -> u32 {\n    one() + ct!()\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["three"])), "{answer:?}");
    assert!(
        held_because(&answer, "two").contains("renames"),
        "`ct!` is `call_two!`, whose body names `two`: {answer:?}"
    );
}

#[test]
fn organize_imports_a_macro_reached_through_another_macro_keeps_its_binding() {
    let root = repository(
        "organize-nested-macro",
        &[
            (
                "src/lib.rs",
                "#[macro_use]\nmod macros;\npub mod a;\npub mod b;\n",
            ),
            (
                "src/macros.rs",
                "macro_rules! outer {\n    () => {\n        inner!()\n    };\n}\n\nmacro_rules! inner {\n    () => {\n        two()\n    };\n}\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\n\npub fn run() -> u32 {\n    one() + outer!()\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["three"])), "{answer:?}");
    assert!(
        held_because(&answer, "two").contains("another macro"),
        "{answer:?}"
    );
}

#[test]
fn organize_imports_a_child_module_invoking_a_macro_that_names_the_binding_keeps_it() {
    let root = repository(
        "organize-child-macro",
        &[
            (
                "src/lib.rs",
                "#[macro_use]\nmod macros;\npub mod a;\npub mod b;\n",
            ),
            (
                "src/macros.rs",
                "macro_rules! call_two {\n    () => {\n        two()\n    };\n}\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\n\nmod kid;\n\npub fn run() -> u32 {\n    one() + kid::k()\n}\n",
            ),
            (
                "src/a/kid.rs",
                "use super::*;\n\npub fn k() -> u32 {\n    call_two!()\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["three"])), "{answer:?}");
    assert!(
        held_because(&answer, "two").contains("child module"),
        "{answer:?}"
    );
}

#[test]
fn organize_imports_a_trait_imported_under_a_snake_case_alias_is_kept() {
    let root = repository(
        "organize-trait-alias",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "use std::fmt::Write as fmt_write;\nuse std::mem::swap;\n\npub fn run() -> String {\n    let mut s = String::new();\n    s.write_str(\"x\").ok();\n    s\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["swap"])), "{answer:?}");
    assert!(
        held_because(&answer, "fmt_write").contains("trait"),
        "`fmt_write` renames the trait `Write`: {answer:?}"
    );
}

#[test]
fn organize_imports_holds_every_binding_a_macro_with_no_definition_found_could_reach() {
    // `generated!` is defined by the expansion of `make!`: no `macro_rules! generated` is spelled
    // anywhere, so what it expands to is unknown, and nothing it could name is removed.
    let root = repository(
        "organize-unresolved-macro",
        &[
            (
                "src/lib.rs",
                "#[macro_use]\nmod macros;\npub mod a;\npub mod b;\n",
            ),
            (
                "src/macros.rs",
                "macro_rules! make {\n    ($name:ident) => {\n        macro_rules! $name {\n            () => {\n                two()\n            };\n        }\n    };\n}\n\nmake!(generated);\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\n\npub fn run() -> u32 {\n    one() + generated!()\n}\n",
            ),
        ],
    );
    let answer = call(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(text(&answer, "status"), "NO_UNUSED_IMPORTS", "{answer:?}");
    for binding in ["two", "three"] {
        assert!(
            held_because(&answer, binding).contains("no `macro_rules!` definition"),
            "{binding}: {answer:?}"
        );
    }
}

#[test]
fn organize_imports_a_macro_re_exported_under_another_name_is_followed_to_its_definition() {
    // `renamed!` is `call_two!` re-exported under another name. The `call_two as renamed` the
    // repository spells leads to its definition, so the binding its transcriber names is held,
    // the one nothing names is removed, and the plan builds.
    let root = repository(
        "organize-renamed-macro",
        &[
            ("src/lib.rs", "pub mod macros;\npub mod a;\npub mod b;\n"),
            (
                "src/macros.rs",
                "macro_rules! call_two {\n    () => {\n        two()\n    };\n}\npub(crate) use call_two as renamed;\n",
            ),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, three, two};\nuse crate::macros::renamed;\n\npub fn run() -> u32 {\n    one() + renamed!()\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["three"])), "{answer:?}");
    let reason = held_because(&answer, "two");
    assert!(
        reason.contains("renames") && reason.contains("call_two"),
        "`renamed!` is `call_two!`, whose transcriber names `two`: {answer:?}"
    );
}

#[test]
fn organize_imports_a_macro_another_crate_provides_holds_nothing() {
    // `addr_of!` comes from `std`; the standard library's macros cannot name this file's
    // private imports, so `two` is removed and the plan builds.
    let root = repository(
        "organize-external-macro",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/b.rs", ORGANIZE_B),
            (
                "src/a.rs",
                "use crate::b::{one, two};\nuse std::ptr::addr_of;\n\nstatic LIMIT: u32 = 3;\n\npub fn run() -> u32 {\n    let _at = addr_of!(LIMIT);\n    if !(one() > 0) {\n        return 0;\n    }\n    one()\n}\n",
            ),
        ],
    );
    let answer = complete_and_compiles(&root, "organize_imports", &json!({"file": "src/a.rs"}));
    assert_eq!(answer.get("removed"), Some(&json!(["two"])), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// delete_closure
// ---------------------------------------------------------------------------------------------

#[test]
fn delete_closure_an_exclusive_delete_of_a_crate_root_is_blocked() {
    for (name, file, contents) in [
        (
            "closure-bin-root",
            "src/main.rs",
            "fn main() {\n    println!(\"hi\");\n}\n",
        ),
        (
            "closure-lib-root",
            "src/lib.rs",
            "pub fn alone() -> u32 {\n    1\n}\n",
        ),
        (
            "closure-bin-target",
            "src/bin/tool.rs",
            "fn main() {\n    println!(\"tool\");\n}\n",
        ),
    ] {
        let root = repository(name, &[(file, contents)]);
        let id = file_id(&root, file);
        let answer = call(
            &root,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        );
        assert_eq!(text(&answer, "status"), "BLOCKED", "{file}: {answer:?}");
        assert!(
            text(&answer, "reason").contains("crate root"),
            "{file}: {answer:?}"
        );
        assert!(answer.get("plan").is_none(), "{file}: {answer:?}");
    }
}

#[test]
fn delete_closure_a_connected_delete_of_a_crate_root_is_partial() {
    let root = repository(
        "closure-connected-root",
        &[
            (
                "src/lib.rs",
                "pub mod a;\n\npub fn alone() -> u32 {\n    1\n}\n",
            ),
            ("src/a.rs", "pub fn value() -> u32 {\n    2\n}\n"),
        ],
    );
    let id = file_id(&root, "src/lib.rs");
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": id, "scope": "connected"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "CRATE_ROOT"), "{answer:?}");
    assert!(
        has_warning(&answer, "CHILD_MODULES_LEFT"),
        "`pub mod a;` goes with the file and leaves src/a.rs compiled by nothing: {answer:?}"
    );
    assert_eq!(
        answer.get("childModules"),
        Some(&json!(["a"])),
        "{answer:?}"
    );
}

#[test]
fn delete_closure_a_file_that_declares_child_modules_is_partial() {
    let root = repository(
        "closure-child-modules",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "mod kid;\n\npub fn f() -> u32 {\n    kid::k()\n}\n",
            ),
            ("src/a/kid.rs", "pub fn k() -> u32 {\n    1\n}\n"),
        ],
    );
    let id = file_id(&root, "src/a.rs");
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": id, "scope": "connected"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "CHILD_MODULES_LEFT"), "{answer:?}");
    assert!(!has_warning(&answer, "CRATE_ROOT"), "{answer:?}");
}

#[test]
fn delete_closure_an_exported_callee_keeps_the_plan_partial() {
    let root = repository(
        "closure-pub-callee",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "fn unused_helper() -> u32 {\n    inner()\n}\n\npub fn inner() -> u32 {\n    2\n}\n\npub fn other() -> u32 {\n    3\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "unused_helper", "scope": "exclusive"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(&answer, "EXTERNAL_CONSUMERS_POSSIBLE"),
        "{answer:?}"
    );
    let consumers = answer
        .get("externalConsumers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(consumers.len(), 1, "{answer:?}");
    assert_eq!(text(&consumers[0], "symbol"), "inner", "{answer:?}");
}

#[test]
fn delete_closure_an_exported_javascript_callee_names_both_open_points() {
    let root = repository(
        "closure-js-export",
        &[(
            "src/service.js",
            "function unusedHelper() {\n  return inner()\n}\n\nexport function inner() {\n  return 2\n}\n\nexport function other() {\n  return 3\n}\n",
        )],
    );
    let answer = call(
        &root,
        "delete_closure",
        &json!({"symbol": "unusedHelper", "scope": "exclusive"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(&answer, "SYNTAX_CHECK_LEXICAL_ONLY"),
        "{answer:?}"
    );
    assert!(
        has_warning(&answer, "EXTERNAL_CONSUMERS_POSSIBLE"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// edit_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn edit_symbol_an_insertion_that_collides_with_an_import_is_partial() {
    let root = repository(
        "edit-import-collision",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/b.rs", "pub fn helper() -> u32 {\n    7\n}\n"),
            (
                "src/a.rs",
                "use crate::b::helper;\n\npub fn value() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "value",
            "operation": "insert_after_symbol",
            "content": "\n\npub fn helper() -> u32 {\n    2\n}\n",
        }),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(has_warning(&answer, "NAME_ALREADY_DECLARED"), "{answer:?}");
    assert_eq!(
        answer.get("alreadyDeclared"),
        Some(&json!(["helper"])),
        "{answer:?}"
    );
}

#[test]
fn edit_symbol_a_name_an_outer_scope_imports_is_no_collision() {
    // A method, and a function in an inline module, live in other namespaces than the file's
    // `use crate::b::helper;`: both insertions are complete and build.
    let files = [
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/b.rs", "pub fn helper() -> u32 {\n    7\n}\n"),
        (
            "src/a.rs",
            "use crate::b::helper;\n\npub struct Meter;\n\nimpl Meter {\n    pub fn reading(&self) -> u32 {\n        helper()\n    }\n}\n\npub mod inner {\n    pub fn inner_value() -> u32 {\n        1\n    }\n}\n",
        ),
    ];
    let root = repository("edit-method-beside-import", &files);
    complete_and_compiles(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "reading",
            "operation": "insert_after_symbol",
            "content": "\n\n    pub fn helper(&self) -> u32 {\n        2\n    }\n",
        }),
    );
    let root = repository("edit-module-beside-import", &files);
    complete_and_compiles(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "inner_value",
            "operation": "insert_after_symbol",
            "content": "\n\npub fn helper() -> u32 {\n    2\n}\n",
        }),
    );
}

#[test]
fn edit_symbol_a_javascript_declaration_beside_its_import_is_partial() {
    let root = repository(
        "edit-js-import-collision",
        &[
            ("src/b.js", "export function helper() {\n  return 7\n}\n"),
            (
                "src/a.js",
                "import { helper } from './b.js'\n\nexport function value() {\n  return helper()\n}\n",
            ),
        ],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "value",
            "operation": "insert_after_symbol",
            "content": "\n\nfunction helper() {\n  return 2\n}\n",
        }),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        has_warning(&answer, "SYNTAX_CHECK_LEXICAL_ONLY"),
        "{answer:?}"
    );
    assert!(has_warning(&answer, "NAME_ALREADY_DECLARED"), "{answer:?}");
}
