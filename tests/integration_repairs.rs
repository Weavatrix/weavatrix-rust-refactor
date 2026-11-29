//! Defects found in the `integrate/p0b` merges, each reproduced through a public entry point
//! and pinned once repaired: where a P0b fix and a P1 label rule met, both must hold.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-integ-repair-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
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

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(&open(root), tool, arguments)
        .expect("declared tool")
}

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

/// Applies whatever plan the answer carries and returns whether the fixture still builds.
fn applied_and_built(root: &Path, answer: &Value) -> (bool, String) {
    let state = open(root);
    let session = RefactorSession::new(true);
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
    builds(root)
}

// organize_imports (merge 111c365, p0b/lex + p1/honestB). The unified `rust_imports/macros.rs`
// read a name after `$m::` as qualified, since only a literal `self::`/`super::` counted as
// relative. A caller that binds the macro variable to `self` or `super` (`call_in!(self)`
// expanding `$m::gamma()`) starts the path in the invoking module, where it resolves through
// its `use crate::fixture::gamma;`. p1/honestB's word match held that import; the merged
// reading removed it under COMPLETE, and the applied plan failed `cargo check` with E0425 in
// the macro. A path rooted at a macro variable other than `$crate` now holds its first segment.

/// Organizes `src/user.rs` and checks that whatever plan comes back still builds, and that
/// `gamma` is never removed.
fn organize_and_build(label: &str, macros: &str, user: &str) {
    let root = repository(
        label,
        &[
            (
                "src/lib.rs",
                "pub mod fixture;\n#[macro_use]\nmod macros;\npub mod user;\n",
            ),
            ("src/fixture.rs", "pub fn gamma() -> u32 {\n    3\n}\n"),
            ("src/macros.rs", macros),
            ("src/user.rs", user),
        ],
    );
    let (ok, said) = builds(&root);
    assert!(ok, "the fixture builds as written: {said}");
    let answer = call(&root, "organize_imports", &json!({"file": "src/user.rs"}));
    assert!(
        !list(&answer, "removed")
            .iter()
            .any(|removed| removed.as_str() == Some("gamma")),
        "{answer:?}"
    );
    if answer.get("plan").is_some() {
        let (ok, said) = applied_and_built(&root, &answer);
        assert!(
            ok,
            "labelled {}, the applied plan does not build: {answer:?}\n{said}",
            text(&answer, "completeness")
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_macro_path_rooted_at_a_metavariable_bound_to_self_keeps_the_import() {
    organize_and_build(
        "mvar-self",
        "macro_rules! call_in {\n    ($m:ident) => {\n        $m::gamma()\n    };\n}\n",
        "use crate::fixture::gamma;\n\npub fn f() -> u32 {\n    call_in!(self)\n}\n",
    );
}

#[test]
fn a_macro_path_rooted_at_a_tt_bound_to_super_keeps_the_import() {
    organize_and_build(
        "mvar-super",
        "macro_rules! call_up {\n    ($m:tt) => {\n        $m::gamma()\n    };\n}\n",
        "use crate::fixture::gamma;\n\npub mod child {\n    pub fn g() -> u32 {\n        call_up!(super)\n    }\n}\n",
    );
}

// rename_symbol (merges 5ef4283 + 86985ef, p0b/rename + p1/honestA). `settle_symbols` runs
// p1/honestA's `promote_doc_tests` before p0b/rename's `call_forms`, so a `.name(..)` call in a
// method's own doc example counted as an unproven call site and the rename was BLOCKED, its
// reason blaming paths or member reads. `call_forms` now passes doc tests over: `cargo check`
// never compiles them, and the plan stays PARTIAL with the DOC_TEST listed, as for a free
// function.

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

const GAUGE: &str = "pub struct Gauge {\n    pub level: u8,\n}\n\nimpl Gauge {\n    /// ```\n    /// let g = fixture::a::Gauge { level: 3 };\n    /// assert!(g.overloaded_now());\n    /// ```\n    pub fn overloaded_now(&self) -> bool {\n        self.level > 2\n    }\n\n    pub fn twice(&self) -> bool {\n        self.overloaded_now() && self.overloaded_now()\n    }\n}\n";

#[test]
fn a_method_s_own_doc_test_keeps_its_rename_partial_rather_than_refusing_it() {
    let root = repository(
        "method-doc-test",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", GAUGE)],
    );
    let id = id_of(&open(&root), "overloaded_now", "src/a.rs");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "overloaded"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        list(&answer, "uncertainReferences")
            .iter()
            .any(|entry| text(entry, "kind") == "DOC_TEST"),
        "{answer:?}"
    );
    let (ok, said) = applied_and_built(&root, &answer);
    assert!(ok, "the declaration and both `self.` calls: {said}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_method_called_through_an_unresolved_path_beside_its_doc_test_is_still_refused() {
    // The doc test is passed over, not the code beside it: `Handle::overloaded_now` through a
    // type alias is a call site no scope resolves, and still refuses, counted alone.
    let user = "use crate::a::Gauge;\n\ntype Handle = Gauge;\n\npub fn check(g: &Gauge) -> bool {\n    Handle::overloaded_now(g)\n}\n";
    let root = repository(
        "method-doc-test-and-path",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", GAUGE),
            ("src/b.rs", user),
        ],
    );
    let id = id_of(&open(&root), "overloaded_now", "src/a.rs");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "overloaded"}),
    );
    assert_eq!(text(&answer, "status"), "BLOCKED", "{answer:?}");
    assert_eq!(
        answer.get("callSites").and_then(Value::as_u64),
        Some(1),
        "the alias path, not the doc test: {answer:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

// edit_symbol (p0b/editpy, carried through 535b945 unchanged). The signature of a function the
// parser does not record (`pub const fn`) was read from the replacement's first code byte, so an
// attribute the replacement adds became part of it: SIGNATURE_CHANGED and PARTIAL, while the same
// edit of a recorded `pub fn` is COMPLETE. Attributes and comments the replacement opens with are
// now passed over, as the recorded path does.

fn const_fn_edit(label: &str, content: &str) -> Value {
    let root = repository(
        label,
        &[(
            "src/lib.rs",
            "pub const fn const_fn() -> u32 {\n    20\n}\n\npub fn caller() -> u32 {\n    const_fn() + 1\n}\n",
        )],
    );
    let answer = call(
        &root,
        "edit_symbol",
        &json!({
            "symbol": "const_fn",
            "operation": "replace_symbol_body",
            "content": content,
        }),
    );
    let _ = fs::remove_dir_all(&root);
    answer
}

#[test]
fn an_attribute_added_to_an_unrecorded_const_fn_is_no_signature_change() {
    let answer = const_fn_edit(
        "const-fn-inline",
        "#[inline]\npub const fn const_fn() -> u32 {\n    21\n}",
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
}

#[test]
fn an_attributed_unrecorded_const_fn_whose_parameters_change_is_still_a_signature_change() {
    let answer = const_fn_edit(
        "const-fn-inline-param",
        "#[inline]\npub const fn const_fn(x: u32) -> u32 {\n    x\n}",
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        list(&answer, "warnings")
            .iter()
            .any(|warning| warning.as_str() == Some("SIGNATURE_CHANGED")
                || text(warning, "code") == "SIGNATURE_CHANGED"),
        "{answer:?}"
    );
}
