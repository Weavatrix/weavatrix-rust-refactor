//! Adversarial checks of the `integrate/p0b` merges: each case sits on a seam between a P0b fix
//! and a P1 label rule, and holds on the integrated tree.
//!
//! * `organize_imports` (p0b/lex + p1/honestB): an unknown macro a child module file invokes, and
//!   a repository macro whose expansion invokes a generated macro, still hold every binding.
//! * `rename_symbol` (p0b/rename + p1/honestA): a method called only on `self` inside its own
//!   `impl` stays `COMPLETE` with no by-name warning; a path in an attribute string is listed as
//!   `ATTRIBUTE_PATH`, never as a doc test; a free function's doc test keeps the plan `PARTIAL`
//!   rather than refusing it; JSX text is reported as text (p0b/lex) while the tags stay open.
//! * `edit_symbol` (p0b/editpy + p0b/decl + p1/honestB): a qualifier on the line above `fn` is
//!   replaced and inserted before as part of the declaration, `COMPLETE` and building; an
//!   unrecorded `const fn` is read back only from code, never from a comment that names it.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-integ-adv-{}-{name}", std::process::id()));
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
    Weavatrix::open(root).expect("opens").state().clone()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn list(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn warnings(value: &Value) -> Vec<String> {
    list(value, "warnings")
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect()
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(&open(root), tool, arguments)
        .expect("declared tool")
}

fn id_of(state: &RepositoryState, name: &str, file: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()").rsplit(['.', ':']).next() == Some(name)
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .map_or_else(
            || panic!("{name} in {file} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

/// `cargo check` over the fixture: whether it builds, and what it said.
fn builds(root: &Path) -> (bool, String) {
    let output = Command::new("cargo")
        .args(["check", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), said)
}

/// Previews and applies the plan an answer carries through `apply_edit_plan`.
fn apply(root: &Path, answer: &Value) -> Value {
    let state = open(root);
    let session = RefactorSession::new(true);
    let plan = answer.get("plan").cloned().expect("plan");
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    let token = text(&preview, "confirmToken").to_owned();
    session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply")
}

// ---------------------------------------------------------------------------------------------
// organize_imports: p0b/lex's transcriber reading with p1/honestB's hold-all rules
// ---------------------------------------------------------------------------------------------

const FIXTURE: &str = "pub fn gamma() -> u32 {\n    3\n}\n\npub fn delta() -> u32 {\n    4\n}\n";

const GENERATOR: &str = "macro_rules! make {\n    ($name:ident) => {\n        macro_rules! $name {\n            () => {\n                gamma()\n            };\n        }\n    };\n}\n\nmake!(generated);\n";

fn held(answer: &Value) -> Vec<(String, String)> {
    let mut found = list(answer, "uncertain")
        .iter()
        .map(|entry| {
            (
                text(entry, "binding").to_owned(),
                text(entry, "reason").to_owned(),
            )
        })
        .collect::<Vec<_>>();
    found.sort();
    found
}

#[test]
fn an_unknown_macro_a_child_module_file_invokes_holds_every_binding() {
    let root = repository(
        "child-unknown",
        &[
            (
                "src/lib.rs",
                "pub mod fixture;\n#[macro_use]\nmod macros;\npub mod user;\n",
            ),
            ("src/fixture.rs", FIXTURE),
            ("src/macros.rs", GENERATOR),
            (
                "src/user.rs",
                "use crate::fixture::{delta, gamma};\n\nmod child;\n\npub fn f() -> u32 {\n    child::g()\n}\n",
            ),
            (
                "src/user/child.rs",
                "use super::*;\n\npub fn g() -> u32 {\n    generated!()\n}\n",
            ),
        ],
    );
    assert!(builds(&root).0, "the fixture builds as written");
    let answer = call(&root, "organize_imports", &json!({"file": "src/user.rs"}));
    assert_eq!(text(&answer, "status"), "NO_UNUSED_IMPORTS", "{answer:?}");
    let kept = held(&answer);
    assert_eq!(kept.len(), 2, "{answer:?}");
    for (binding, reason) in &kept {
        assert!(
            reason.contains("src/user/child.rs") && reason.contains("`generated!`"),
            "{binding}: {reason}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_macro_whose_expansion_invokes_a_generated_macro_holds_every_binding() {
    let root = repository(
        "nested-unknown",
        &[
            (
                "src/lib.rs",
                "pub mod fixture;\n#[macro_use]\nmod macros;\npub mod user;\n",
            ),
            ("src/fixture.rs", FIXTURE),
            (
                "src/macros.rs",
                &format!(
                    "{GENERATOR}\nmacro_rules! outer {{\n    () => {{\n        generated!()\n    }};\n}}\n"
                ),
            ),
            (
                "src/user.rs",
                "use crate::fixture::{delta, gamma};\n\npub fn f() -> u32 {\n    outer!()\n}\n",
            ),
        ],
    );
    assert!(builds(&root).0, "the fixture builds as written");
    let answer = call(&root, "organize_imports", &json!({"file": "src/user.rs"}));
    assert_eq!(text(&answer, "status"), "NO_UNUSED_IMPORTS", "{answer:?}");
    let kept = held(&answer);
    assert_eq!(
        kept.iter()
            .map(|(binding, _)| binding.as_str())
            .collect::<Vec<_>>(),
        ["delta", "gamma"],
        "{answer:?}"
    );
    assert!(
        kept.iter()
            .all(|(_, reason)| reason.contains("`outer!`") && reason.contains("`generated!`")),
        "{answer:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// rename_symbol: p0b/rename's call proofs with p1/honestA's evidence labels
// ---------------------------------------------------------------------------------------------

fn rename(root: &Path, name: &str, file: &str, new_name: &str) -> Value {
    let id = id_of(&open(root), name, file);
    call(
        root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": new_name}),
    )
}

fn provenances(answer: &Value) -> Vec<String> {
    answer
        .get("plan")
        .map(|plan| list(plan, "files"))
        .unwrap_or_default()
        .iter()
        .flat_map(|file| list(file, "edits"))
        .map(|edit| text(&edit, "provenance").to_owned())
        .collect()
}

/// `self.name()` inside the owning `impl` is proven by its receiver (p1/honestA), so the
/// by-name proof p0b/rename adds for the same calls must not weaken it: the plan stays
/// `COMPLETE`, carries no warning, and no edit is `LEXICAL_EXACT`.
#[test]
fn a_method_called_only_on_self_inside_its_impl_stays_complete() {
    let root = repository(
        "self-only",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub struct Gauge {\n    pub level: u8,\n}\n\nimpl Gauge {\n    pub fn overloaded_now(&self) -> bool {\n        self.level > 2\n    }\n\n    pub fn twice(&self) -> bool {\n        self.overloaded_now() && self.overloaded_now()\n    }\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "overloaded_now", "src/a.rs", "overloaded");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(warnings(&answer).is_empty(), "{answer:?}");
    assert!(
        list(&answer, "uncertainReferences").is_empty(),
        "{answer:?}"
    );
    let labels = provenances(&answer);
    assert_eq!(labels.len(), 3, "{answer:?}");
    assert!(
        labels.iter().all(|label| label != "LEXICAL_EXACT"),
        "{answer:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// `is_doc_test` now reads a comment context only: the attribute string p0b/rename holds as code
/// is listed as `ATTRIBUTE_PATH` and keeps the plan `PARTIAL`, and is never called a doc test.
#[test]
fn an_attribute_string_path_is_listed_as_such_and_never_as_a_doc_test() {
    let root = repository(
        "attr-path",
        &[
            (
                "src/lib.rs",
                "pub mod a;\n\npub fn default_port() -> u16 {\n    8080\n}\n",
            ),
            (
                "src/a.rs",
                "#[derive(serde::Deserialize)]\npub struct Raw {\n    #[serde(default = \"crate::default_port\")]\n    pub port: u16,\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "default_port", "src/lib.rs", "fallback_port");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let open = list(&answer, "uncertainReferences");
    assert!(
        open.iter()
            .any(|entry| text(entry, "kind") == "ATTRIBUTE_PATH"
                && text(entry, "file") == "src/a.rs"
                && entry.get("line").and_then(Value::as_u64) == Some(3)),
        "{answer:?}"
    );
    assert!(
        open.iter().all(|entry| text(entry, "kind") != "DOC_TEST"),
        "{answer:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// A free function's doc test is a `DOC_TEST` open point (p1/honestA): the rename is planned
/// `PARTIAL` with it listed, not refused by p0b/rename's unproven-call-site rule, which is for
/// methods.
#[test]
fn a_free_function_s_doc_test_keeps_the_rename_partial() {
    let root = repository(
        "fn-doc-test",
        &[(
            "src/lib.rs",
            "/// ```\n/// assert_eq!(fixture::scaled_twice(2), 4);\n/// ```\npub fn scaled_twice(v: u32) -> u32 {\n    v * 2\n}\n\npub fn run() -> u32 {\n    scaled_twice(1)\n}\n",
        )],
    );
    let answer = rename(&root, "scaled_twice", "src/lib.rs", "doubled");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let open = list(&answer, "uncertainReferences");
    assert!(
        open.iter().any(|entry| text(entry, "kind") == "DOC_TEST"
            && entry.get("line").and_then(Value::as_u64) == Some(2)),
        "{answer:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// p0b/lex reads JSX text as string text: `Card text // not a comment` is a text occurrence that
/// keeps nothing `PARTIAL`. The element's tags read the imported binding the plan renames, so
/// they are renamed with it: leaving them would render a component nothing binds.
#[test]
fn jsx_text_is_reported_as_text_while_the_tags_are_renamed() {
    let root = repository(
        "jsx-card",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/card.jsx",
                "export function Card({ children }) {\n  return <div className=\"card\">{children}</div>\n}\n",
            ),
            (
                "src/app.jsx",
                "import { Card } from './card.jsx'\n\nexport function App() {\n  return (\n    <Card>\n      Card text // not a comment\n    </Card>\n  )\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "Card", "src/card.jsx", "Panel");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    let lines = |key: &str| {
        list(&answer, key)
            .iter()
            .filter(|entry| text(entry, "file") == "src/app.jsx")
            .filter_map(|entry| entry.get("line").and_then(Value::as_u64))
            .collect::<Vec<_>>()
    };
    assert!(lines("uncertainReferences").is_empty(), "{answer:?}");
    assert_eq!(lines("textOccurrences"), [6], "{answer:?}");
    let edited = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|file| text(file, "path") == "src/app.jsx")
        .flat_map(|file| {
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|edit| edit.get("startLine").and_then(Value::as_u64))
        .collect::<Vec<_>>();
    assert_eq!(edited, [1, 5, 7], "{answer:?}");
    let _ = fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// edit_symbol: p0b/decl ranges, p0b/editpy placement, p1/honestB labels
// ---------------------------------------------------------------------------------------------

const QUALIFIED: &str =
    "pub fn other() -> u32 {\n    0\n}\n\npub(crate)\nfn helper() -> u32 {\n    1\n}\n";

const QUALIFIED_LIB: &str = "pub mod a;\n\npub fn run() -> u32 {\n    a::helper()\n}\n";

fn edit(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    call(
        root,
        "edit_symbol",
        &json!({"symbol": symbol, "operation": operation, "content": content}),
    )
}

/// `pub(crate)` alone on the line above `fn` belongs to the declaration (p0b/decl): a whole
/// replacement takes it with it, and an insertion goes above it. Both are parsed `COMPLETE`
/// (p1/honestB) and build.
#[test]
fn a_qualifier_on_the_line_above_is_part_of_the_replaced_declaration() {
    let cases = [
        (
            "replace_symbol_body",
            "pub(crate) fn helper() -> u32 {\n    2\n}\n",
            "pub(crate) fn helper() -> u32 {\n    2\n}\n",
        ),
        (
            "insert_before_symbol",
            "pub fn added() -> u32 {\n    5\n}\n",
            "pub fn added() -> u32 {\n    5\n}\npub(crate)\nfn helper() -> u32 {\n    1\n}\n",
        ),
    ];
    for (operation, content, expected) in cases {
        let root = repository(
            &format!("qualified-{operation}"),
            &[("src/lib.rs", QUALIFIED_LIB), ("src/a.rs", QUALIFIED)],
        );
        let answer = edit(&root, "helper", operation, content);
        assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
        assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
        assert_eq!(text(&answer, "syntaxCheck"), "PARSED", "{answer:?}");
        assert!(warnings(&answer).is_empty(), "{answer:?}");
        let applied = apply(&root, &answer);
        assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
        let written = fs::read_to_string(root.join("src/a.rs")).expect("readable");
        assert!(written.contains(expected), "{operation}: {written}");
        assert!(
            !written.contains("pub(crate)\npub(crate)"),
            "{operation}: {written}"
        );
        let (ok, said) = builds(&root);
        assert!(ok, "{operation}: {said}");
        let _ = fs::remove_dir_all(&root);
    }
}

const CONST_FN: &str = "pub const fn const_fn() -> u32 {\n    20\n}\n\npub fn caller() -> u32 {\n    const_fn() + 1\n}\n";

/// The merge's read-back of an unrecorded `const fn` (51a20ee) reads code tokens only: content
/// that names `fn const_fn` in a comment but declares another function is not read back as
/// declaring it, and is never `COMPLETE`. A doc comment in front of the real declaration does
/// not stop the read-back.
#[test]
fn an_unrecorded_const_fn_is_read_back_from_code_only() {
    let root = repository("const-fn-comment", &[("src/lib.rs", CONST_FN)]);
    let answer = edit(
        &root,
        "const_fn",
        "replace_symbol_body",
        "// fn const_fn moved below\npub const fn other_fn() -> u32 {\n    20\n}",
    );
    assert_ne!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    if text(&answer, "status") == "PLANNED" {
        assert!(
            warnings(&answer).contains(&"DECLARATION_NOT_REREAD".to_owned()),
            "{answer:?}"
        );
    }
    let answer = edit(
        &root,
        "const_fn",
        "replace_symbol_body",
        "/// Twenty-one.\npub const fn const_fn() -> u32 {\n    21\n}",
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    let applied = apply(&root, &answer);
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
    let (ok, said) = builds(&root);
    assert!(ok, "{said}");
    let _ = fs::remove_dir_all(&root);
}
