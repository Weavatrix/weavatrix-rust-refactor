//! `rename_related_symbols`: several renames, one transaction.
//!
//! The swap is the case worth building a batch for. Run `alpha -> beta` and then `beta -> alpha`
//! as two sequential renames and the second one undoes the first, leaving everything called
//! `alpha`. Applied as one positional batch they exchange, which is what was asked for.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const FILES: [(&str, &str); 3] = [
    ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
    (
        "src/core.rs",
        "pub fn alpha(value: u32) -> u32 {\n    value + 1\n}\n\npub fn beta(value: u32) -> u32 {\n    value + 2\n}\n",
    ),
    (
        "src/caller.rs",
        "use crate::core::alpha;\nuse crate::core::beta;\n\npub fn run() -> u32 {\n    alpha(1) + beta(2)\n}\n",
    ),
];

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-related-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in FILES {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The graph id of a function declared in `src/core.rs`, or `None` if the graph did not record it.
fn declared(state: &weavatrix_rust::RepositoryState, name: &str) -> Option<String> {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
}

/// Every test below resolves its symbols through the graph and steps aside when it cannot find
/// them, so a graph that stopped recording Rust functions would turn this file green while
/// testing nothing. This is the one test that has to fail in that case.
#[test]
fn the_fixture_symbols_are_actually_in_the_graph() {
    let root = repository("fixture");
    let engine = Weavatrix::open(&root).expect("opens");
    assert!(
        declared(engine.state(), "alpha").is_some() && declared(engine.state(), "beta").is_some(),
        "the fixture's declarations are missing from the graph, so every other test here is \
         silently passing without exercising anything"
    );
}

#[test]
fn a_missing_renames_array_is_invalid_args() {
    let root = repository("args");
    let engine = Weavatrix::open(&root).expect("opens");
    let answer = RefactorSession::read_only()
        .call(engine.state(), "rename_related_symbols", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&answer), "INVALID_ARGS");
}

#[test]
fn an_entry_without_a_new_name_is_named_in_the_refusal() {
    let root = repository("entry");
    let engine = Weavatrix::open(&root).expect("opens");
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [{"symbol": "alpha"}]}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "INVALID_ARGS");
    assert!(
        answer
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| reason.contains("renames[0]")),
        "the refusal has to say which entry is wrong: {answer:?}"
    );
}

#[test]
fn one_failing_sub_rename_blocks_the_whole_batch() {
    let root = repository("blocked");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(alpha) = declared(engine.state(), "alpha") else {
        return;
    };
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [
                {"symbol": alpha, "new_name": "first"},
                {"symbol": "src/core.rs#no_such_symbol", "new_name": "second"},
            ]}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_eq!(
        answer
            .get("cause")
            .and_then(|cause| cause.get("status"))
            .and_then(Value::as_str),
        Some("NOT_FOUND"),
        "the sub-rename's own refusal has to survive: {answer:?}"
    );
}

#[test]
fn two_symbols_given_one_name_is_a_conflict_not_a_plan() {
    let root = repository("collision");
    let engine = Weavatrix::open(&root).expect("opens");
    let (Some(alpha), Some(beta)) = (
        declared(engine.state(), "alpha"),
        declared(engine.state(), "beta"),
    ) else {
        return;
    };
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [
                {"symbol": alpha, "new_name": "same"},
                {"symbol": beta, "new_name": "same"},
            ]}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    let kinds = answer
        .get("conflicts")
        .and_then(Value::as_array)
        .expect("conflicts")
        .iter()
        .filter_map(|conflict| conflict.get("kind").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(kinds.contains(&"NAME_COLLISION"), "{kinds:?}");
}

#[test]
fn a_swap_is_reported_as_ordering_rather_than_refused() {
    let root = repository("swap-preview");
    let engine = Weavatrix::open(&root).expect("opens");
    let (Some(alpha), Some(beta)) = (
        declared(engine.state(), "alpha"),
        declared(engine.state(), "beta"),
    ) else {
        return;
    };
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [
                {"symbol": alpha, "new_name": "beta"},
                {"symbol": beta, "new_name": "alpha"},
            ]}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    let kinds = answer
        .get("ordering")
        .and_then(Value::as_array)
        .expect("ordering")
        .iter()
        .filter_map(|entry| entry.get("kind").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(
        kinds.iter().all(|kind| *kind == "SWAP") && !kinds.is_empty(),
        "an exchange has to be named as one: {kinds:?}"
    );
    assert!(answer.get("confirmToken").and_then(Value::as_str).is_some());
}

#[test]
fn applying_without_the_token_writes_nothing() {
    let root = repository("untokened");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(alpha) = declared(engine.state(), "alpha") else {
        return;
    };
    let session = RefactorSession::new(true);
    let answer = session
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [{"symbol": alpha, "new_name": "first"}], "mode": "apply"}),
        )
        .expect("declared tool");
    assert_ne!(status(&answer), "APPLIED", "{answer:?}");
    let core = fs::read_to_string(root.join("src/core.rs")).expect("core");
    assert!(core.contains("pub fn alpha"), "got {core:?}");
}

#[test]
fn a_closed_write_gate_refuses_before_the_token_is_checked() {
    let root = repository("gate");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(alpha) = declared(engine.state(), "alpha") else {
        return;
    };
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({
                "renames": [{"symbol": alpha, "new_name": "first"}],
                "mode": "apply",
                "confirm_token": "anything",
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "WRITE_GATE_CLOSED", "{answer:?}");
}

#[test]
fn the_swap_exchanges_both_names_in_one_transaction() {
    let root = repository("swap-apply");
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let (Some(alpha), Some(beta)) = (declared(&state, "alpha"), declared(&state, "beta")) else {
        return;
    };
    let session = RefactorSession::new(true);
    let renames = json!([
        {"symbol": alpha, "new_name": "beta"},
        {"symbol": beta, "new_name": "alpha"},
    ]);

    let preview = session
        .call(
            &state,
            "rename_related_symbols",
            &json!({"renames": renames.clone()}),
        )
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();

    let applied = session
        .call(
            &state,
            "rename_related_symbols",
            &json!({"renames": renames, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    // Sequential renames would have collapsed both onto one name; the exchange is the proof that
    // the batch was applied positionally.
    let core = fs::read_to_string(root.join("src/core.rs")).expect("core");
    let beta_first = core.find("pub fn beta").expect("beta declared");
    let alpha_second = core.find("pub fn alpha").expect("alpha declared");
    assert!(
        beta_first < alpha_second,
        "the declarations should have exchanged names, got {core:?}"
    );
    assert!(
        core.contains("pub fn beta(value: u32) -> u32 {\n    value + 1")
            && core.contains("pub fn alpha(value: u32) -> u32 {\n    value + 2"),
        "each body must have kept its own declaration, got {core:?}"
    );
}

#[test]
fn a_consumed_token_cannot_apply_the_batch_twice() {
    let root = repository("replay");
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let Some(alpha) = declared(&state, "alpha") else {
        return;
    };
    let session = RefactorSession::new(true);
    let renames = json!([{"symbol": alpha, "new_name": "first"}]);
    let preview = session
        .call(
            &state,
            "rename_related_symbols",
            &json!({"renames": renames.clone()}),
        )
        .expect("declared tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        return;
    };
    let token = token.to_owned();
    let first = session
        .call(
            &state,
            "rename_related_symbols",
            &json!({"renames": renames.clone(), "mode": "apply", "confirm_token": token.clone()}),
        )
        .expect("declared tool");
    assert_eq!(status(&first), "APPLIED", "{first:?}");
    let second = session
        .call(
            &state,
            "rename_related_symbols",
            &json!({"renames": renames, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_ne!(
        status(&second),
        "APPLIED",
        "a single-use token must not apply twice: {second:?}"
    );
}

#[test]
fn a_rust_preview_puts_the_new_name_in_the_plan() {
    let root = repository("rust-plan");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(alpha) = declared(engine.state(), "alpha") else {
        panic!("alpha is missing from the graph");
    };
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [{"symbol": alpha, "new_name": "first"}]}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert!(answer.get("confirmToken").and_then(Value::as_str).is_some());
    let renames = answer
        .get("renames")
        .and_then(Value::as_array)
        .expect("renames");
    assert!(
        renames
            .iter()
            .any(|entry| entry.get("to").and_then(Value::as_str) == Some("first")),
        "{answer:?}"
    );
    let plan = format!("{:?}", answer.get("plan"));
    assert!(plan.contains("first"), "{plan}");
}

// ---------------------------------------------------------------------------------------------
// P0 gaps: collisions against the existing tree, scoped batch collisions, imports and methods.
// ---------------------------------------------------------------------------------------------

fn repository_with(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-related-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    root
}

fn id_in(state: &weavatrix_rust::RepositoryState, name: &str, file: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node.span.as_ref().is_some_and(|span| span.file == file)
        })
        .map_or_else(
            || panic!("{name} in {file} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

fn batch(root: &std::path::Path, renames: &[(&str, &str, &str)]) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    let entries = renames
        .iter()
        .map(|(name, file, new_name)| {
            json!({"symbol": id_in(engine.state(), name, file), "new_name": *new_name})
        })
        .collect::<Vec<_>>();
    RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": entries}),
        )
        .expect("declared tool")
}

fn planned_edits(answer: &Value) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    for file in answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let path = file
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        for edit in file
            .get("edits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            found.push((
                path.clone(),
                edit.get("startLine").and_then(Value::as_u64).unwrap_or(0),
            ));
        }
    }
    found
}

#[test]
fn a_batch_rename_onto_existing_names_is_a_conflict() {
    let root = repository_with(
        "existing",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod plan;\npub mod caller;\n",
            ),
            (
                "src/core.rs",
                "pub fn find_literal() -> u32 {\n    1\n}\n\npub fn line_text() -> u32 {\n    2\n}\n",
            ),
            ("src/plan.rs", "pub fn digest() -> u32 {\n    3\n}\n"),
            (
                "src/caller.rs",
                "use crate::core::find_literal;\nuse crate::plan::digest;\n\npub fn build_plan() -> u32 {\n    find_literal() + digest()\n}\n",
            ),
        ],
    );
    let answer = batch(
        &root,
        &[
            ("find_literal", "src/core.rs", "line_text"),
            ("build_plan", "src/caller.rs", "digest"),
        ],
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    let conflicts = answer
        .get("conflicts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        conflicts.iter().any(|conflict| {
            conflict.get("file").and_then(Value::as_str) == Some("src/core.rs")
                && conflict.get("line").and_then(Value::as_u64) == Some(5)
        }),
        "the existing fn line_text has to be named: {conflicts:?}"
    );
    assert!(
        conflicts.iter().any(|conflict| {
            conflict.get("file").and_then(Value::as_str) == Some("src/caller.rs")
                && conflict.get("line").and_then(Value::as_u64) == Some(2)
        }),
        "the digest import has to be named: {conflicts:?}"
    );
}

#[test]
fn a_batch_rename_captured_by_a_local_binding_is_a_conflict() {
    let root = repository_with(
        "capture",
        &[
            ("src/lib.rs", "pub mod core;\n"),
            (
                "src/core.rs",
                "fn import_lines() -> u32 {\n    1\n}\n\npub fn sites() -> u32 {\n    let mut proven = 2;\n    proven += import_lines();\n    proven\n}\n",
            ),
        ],
    );
    let answer = batch(&root, &[("import_lines", "src/core.rs", "proven")]);
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        format!("{answer:?}").contains("CAPTURE"),
        "the capture has to be named: {answer:?}"
    );
}

#[test]
fn same_named_private_symbols_in_different_modules_may_share_a_new_name() {
    let root = repository_with(
        "scoped",
        &[
            ("src/lib.rs", "pub mod one;\npub mod two;\n"),
            (
                "src/one.rs",
                "fn preview() -> u32 {\n    1\n}\n\npub fn run_one() -> u32 {\n    preview()\n}\n",
            ),
            (
                "src/two.rs",
                "fn preview() -> u32 {\n    2\n}\n\npub fn run_two() -> u32 {\n    preview()\n}\n",
            ),
        ],
    );
    let answer = batch(
        &root,
        &[
            ("preview", "src/one.rs", "preview_answer"),
            ("preview", "src/two.rs", "preview_answer"),
        ],
    );
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
}

#[test]
fn an_import_of_a_same_named_symbol_from_another_module_is_not_rewritten() {
    let root = repository_with(
        "seed",
        &[
            (
                "src/lib.rs",
                "pub mod seed_a;\npub mod seed_b;\npub mod seed_c;\n",
            ),
            (
                "src/seed_a.rs",
                "pub fn helper() -> u8 {\n    1\n}\n\npub fn other() -> u8 {\n    3\n}\n",
            ),
            ("src/seed_b.rs", "pub fn helper() -> u8 {\n    2\n}\n"),
            (
                "src/seed_c.rs",
                "use crate::seed_a::other;\nuse crate::seed_b::helper;\n\npub fn combined() -> u8 {\n    helper() + other()\n}\n",
            ),
        ],
    );
    let answer = batch(&root, &[("helper", "src/seed_a.rs", "helper_a")]);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    let edits = planned_edits(&answer);
    assert!(
        edits.iter().all(|(path, _)| path == "src/seed_a.rs"),
        "seed_c imports seed_b's helper, not seed_a's: {edits:?}"
    );
}

/// A method is not importable: the module `edits` sharing its name must not be rewritten, and
/// the call sites the graph does not edge are listed so the batch stays partial.
#[test]
fn a_method_rename_lists_its_call_sites_and_leaves_module_imports_alone() {
    let root = repository_with(
        "method",
        &[
            (
                "src/lib.rs",
                "pub mod edits;\npub mod rename;\npub mod user;\n",
            ),
            ("src/edits.rs", "pub fn shift() -> usize {\n    1\n}\n"),
            (
                "src/rename.rs",
                "pub struct Rename;\n\nimpl Rename {\n    pub fn edits(&self) -> usize {\n        2\n    }\n}\n",
            ),
            (
                "src/user.rs",
                "use crate::edits::shift;\nuse crate::rename::Rename;\n\npub fn total(found: &Rename) -> usize {\n    found.edits() + shift()\n}\n",
            ),
        ],
    );
    let answer = batch(&root, &[("edits", "src/rename.rs", "edit_count")]);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    let edits = planned_edits(&answer);
    assert!(
        !edits
            .iter()
            .any(|(path, line)| path == "src/user.rs" && *line == 1),
        "the module import is not the method: {edits:?}"
    );
    let uncertain = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let renamed = edits
        .iter()
        .any(|(path, line)| path == "src/user.rs" && *line == 5);
    let listed = uncertain.iter().any(|entry| {
        entry.get("file").and_then(Value::as_str) == Some("src/user.rs")
            && entry.get("line").and_then(Value::as_u64) == Some(5)
    });
    assert!(renamed || listed, "the call site is lost: {answer:?}");
    if !renamed {
        assert_eq!(
            answer.get("completeness").and_then(Value::as_str),
            Some("PARTIAL"),
            "{answer:?}"
        );
    }
}

/// The module `edits` is used through `use crate::edits::{self}` and `edits::shift()`. Those
/// paths name the module; whatever the graph links them to, the method `edits` is not renamed
/// there.
#[test]
fn a_module_path_sharing_a_method_name_is_not_renamed_with_the_method() {
    let root = repository_with(
        "module-path",
        &[
            (
                "src/lib.rs",
                "pub mod edits;\npub mod rename;\npub mod user;\n",
            ),
            ("src/edits.rs", "pub fn shift() -> usize {\n    1\n}\n"),
            (
                "src/rename.rs",
                "pub struct Rename;\n\nimpl Rename {\n    pub fn edits(&self) -> usize {\n        2\n    }\n}\n",
            ),
            (
                "src/user.rs",
                "use crate::edits::{self};\nuse crate::rename::Rename;\n\npub fn total(found: &Rename) -> usize {\n    found.edits() + edits::shift()\n}\n\npub fn again() -> usize {\n    edits::shift() + edits::shift()\n}\n",
            ),
        ],
    );
    let answer = batch(&root, &[("edits", "src/rename.rs", "edit_count")]);
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    let edits = planned_edits(&answer);
    assert!(
        !edits
            .iter()
            .any(|(path, line)| path == "src/user.rs" && *line != 5),
        "only the method call may be touched in user.rs: {edits:?}"
    );
}

/// `edits` is a module and a method. A bare name that a person would read either way is refused
/// with both candidates rather than resolved to the method.
#[test]
fn a_bare_name_shared_by_a_module_and_a_method_is_refused() {
    let root = repository_with(
        "ambiguous",
        &[
            ("src/lib.rs", "pub mod edits;\npub mod rename;\n"),
            ("src/edits.rs", "pub fn shift() -> usize {\n    1\n}\n"),
            (
                "src/rename.rs",
                "pub struct Rename;\n\nimpl Rename {\n    pub fn edits(&self) -> usize {\n        2\n    }\n}\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_related_symbols",
            &json!({"renames": [{"symbol": "edits", "new_name": "edit_count"}]}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    let cause = answer.get("cause").cloned().unwrap_or(Value::Null);
    assert_eq!(
        cause.get("status").and_then(Value::as_str),
        Some("NOT_FOUND"),
        "{answer:?}"
    );
    assert!(
        cause
            .get("candidates")
            .and_then(Value::as_array)
            .is_some_and(|candidates| candidates.len() >= 2),
        "{answer:?}"
    );
}
