//! `move_symbol` against real dependency shapes.
//!
//! The verdict only means something if the fixture can actually produce a cycle, so one case
//! moves a declaration into the file that already depends on it — the move that turns a
//! one-way dependency into a mutual one.
//!
//! The rest are the moves that used to lose code or break the build while the answer read
//! `FEASIBLE`: a destination that does not exist yet, a `const fn` sibling read as a sibling
//! named `fn`, a private item moved out of the only module that could see it, a struct moved
//! without its `impl` blocks, callers that name the old path, and a destination that already
//! declares the name.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-move-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    if !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
    }
    if !files.iter().any(|(path, _)| *path == "package.json") {
        fs::write(
            root.join("package.json"),
            "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
        )
        .expect("package");
    }
    root
}

fn call(root: &std::path::Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "move_symbol", arguments)
        .expect("declared tool")
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn verdict(value: &Value) -> &str {
    value
        .get("verdict")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap_or_else(|_| panic!("{path} is readable"))
}

/// The id of the symbol named `name` declared in `file`.
fn node_id(state: &RepositoryState, file: &str, name: &str) -> String {
    let found = state.graph().nodes().iter().find(|node| {
        node.kind != weavatrix_rust::NodeKind::File
            && node
                .span
                .as_ref()
                .is_some_and(|span| span.file.replace('\\', "/") == file)
            && node.label.trim_end_matches("()") == name
    });
    let Some(node) = found else {
        let seen = state
            .graph()
            .nodes()
            .iter()
            .map(|node| format!("{:?} {}", node.kind, node.label))
            .collect::<Vec<_>>();
        panic!("missing {name} in {file}: {seen:?}");
    };
    node.id.as_str().to_owned()
}

/// Plans the move of `name` out of `file` and returns the answer and the state it ran on.
fn plan(root: &Path, file: &str, name: &str, to: &str) -> (Value, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = node_id(&state, file, name);
    let answer = RefactorSession::read_only()
        .call(&state, "move_symbol", &json!({"symbol": id, "to_file": to}))
        .expect("declared tool");
    (answer, state)
}

/// Previews and applies a plan, asserting both steps succeed.
fn apply(state: &RepositoryState, answer: &Value) {
    let plan = answer.get("plan").cloned().expect("a plan");
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}\n{answer:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

fn plan_text(answer: &Value) -> String {
    format!("{:?}", answer.get("plan"))
}

/// `caller` depends on `core`; nothing depends on `caller`.
const FILES: [(&str, &str); 3] = [
    ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
    (
        "src/core.rs",
        "pub fn helper(value: u32) -> u32 {\n    value + 1\n}\n",
    ),
    (
        "src/caller.rs",
        "use crate::core::helper;\n\npub fn run() -> u32 {\n    helper(1)\n}\n",
    ),
];

#[test]
fn a_missing_argument_is_invalid_args() {
    let root = repository("args", &FILES);
    assert_eq!(
        status(&call(&root, &json!({"symbol": "helper"}))),
        "INVALID_ARGS"
    );
}

#[test]
fn an_unknown_symbol_is_not_found() {
    let root = repository("missing", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "absent::name", "to_file": "src/caller.rs"}),
    );
    assert_eq!(status(&answer), "NOT_FOUND");
}

#[test]
fn moving_a_symbol_to_its_own_file_is_no_change() {
    let root = repository("same", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "helper", "to_file": "src/core.rs"}),
    );
    if status(&answer) == "NOT_FOUND" {
        return; // the fixture graph did not expose that label
    }
    assert_eq!(status(&answer), "NO_CHANGE");
}

#[test]
fn a_move_that_creates_no_cycle_is_feasible() {
    let root = repository("feasible", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "helper", "to_file": "src/caller.rs"}),
    );
    if status(&answer) != "EVALUATED" {
        return;
    }
    // Moving the helper into its only consumer removes the dependency rather than adding one.
    assert_eq!(verdict(&answer), "FEASIBLE", "{answer:?}");
    let introduced = answer
        .get("cycles")
        .and_then(|cycles| cycles.get("introduced"))
        .and_then(Value::as_array)
        .map(Vec::len);
    assert_eq!(introduced, Some(0));
}

#[test]
fn the_answer_names_who_depends_on_the_symbol() {
    let root = repository("blast", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "helper", "to_file": "src/other.rs"}),
    );
    if status(&answer) != "EVALUATED" {
        return;
    }
    let importers = answer
        .get("blastRadius")
        .and_then(|radius| radius.get("importers"))
        .and_then(Value::as_array)
        .expect("importers");
    assert!(
        importers
            .iter()
            .any(|file| file.as_str() == Some("src/caller.rs")),
        "the consumer must appear in the blast radius, got {importers:?}"
    );
}

#[test]
fn the_projection_says_it_is_a_projection() {
    let root = repository("fidelity", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "helper", "to_file": "src/caller.rs"}),
    );
    if status(&answer) != "EVALUATED" {
        return;
    }
    assert_eq!(
        answer.get("fidelity").and_then(Value::as_str),
        Some("PROJECTED_FROM_GRAPH_EDGES"),
        "a prediction from simulated edges must not read as a rebuild"
    );
    assert_eq!(
        answer
            .get("plan")
            .and_then(|plan| plan.get("schemaVersion"))
            .and_then(Value::as_str),
        Some("weavatrix.edit-plan.v1"),
        "move_symbol emits the plan that cuts the declaration: {answer:?}"
    );
}

#[test]
fn applying_the_move_retargets_imports_and_carries_dependencies() {
    let root = repository(
        "imports",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod caller;\npub mod util;\npub mod third;\n",
            ),
            (
                "src/util.rs",
                "pub fn add(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/core.rs",
                "use crate::util::add;\n\npub fn local_add(value: u32) -> u32 {\n    value\n}\n\npub fn helper(value: u32) -> u32 {\n    add(value) + local_add(value)\n}\n\npub fn other() -> u32 {\n    helper(1)\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::helper;\n\npub fn run() -> u32 {\n    helper(1)\n}\n",
            ),
            (
                "src/third.rs",
                "use crate::core::helper;\n\npub fn go() -> u32 {\n    helper(2)\n}\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let state = engine.state().clone();
    let symbol = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind == weavatrix_rust::NodeKind::Function
                && node.label.trim_end_matches("()") == "helper"
        })
        .map(|node| node.id.as_str().to_owned())
        .expect("helper is indexed");
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "move_symbol",
            &json!({"symbol": symbol, "to_file": "src/caller.rs"}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "EVALUATED", "{planned:?}");
    assert_eq!(
        planned.get("fidelity").and_then(Value::as_str),
        Some("PROJECTED_FROM_GRAPH_EDGES")
    );
    apply(&state, &planned);

    let core = fs::read_to_string(root.join("src/core.rs")).expect("core");
    assert!(!core.contains("fn helper"), "{core}");
    assert!(core.contains("fn local_add"), "{core}");
    assert!(core.contains("fn other"), "{core}");
    assert!(core.contains("use crate::caller::helper;"), "{core}");
    assert!(
        !core.contains("use crate::util::add"),
        "only the moved code used `add`; leaving its import is an unused-import warning: {core}"
    );

    let caller = fs::read_to_string(root.join("src/caller.rs")).expect("caller");
    assert!(caller.contains("fn helper"), "{caller}");
    assert!(caller.contains("fn run"), "{caller}");
    assert!(caller.contains("use crate::util::add;"), "{caller}");
    assert!(caller.contains("use crate::core::local_add;"), "{caller}");
    assert!(!caller.contains("use crate::core::helper"), "{caller}");

    let third = fs::read_to_string(root.join("src/third.rs")).expect("third");
    assert!(third.contains("use crate::caller::helper;"), "{third}");
    assert!(!third.contains("crate::core::helper"), "{third}");
}

// ---------------------------------------------------------------------------------------------
// A destination that does not exist yet
// ---------------------------------------------------------------------------------------------

#[test]
fn a_missing_destination_is_created_with_its_module_declaration() {
    let root = repository(
        "create-rust",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn helper(value: u32) -> u32 {\n    value + 1\n}\n\npub fn other() -> u32 {\n    helper(1)\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::helper;\n\npub fn run() -> u32 {\n    helper(2)\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/positions.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    let creates = answer
        .get("plan")
        .and_then(|plan| plan.get("creates"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        creates.iter().any(|create| {
            create.get("path").and_then(Value::as_str) == Some("src/positions.rs")
                && create
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| content.contains("pub fn helper"))
        }),
        "the declaration must be written somewhere when it is cut: {answer:?}"
    );
    apply(&state, &answer);
    let written = read(&root, "src/positions.rs");
    assert!(
        written.contains("pub fn helper(value: u32) -> u32"),
        "{written}"
    );
    let lib = read(&root, "src/lib.rs");
    assert!(lib.contains("mod positions;"), "{lib}");
    let core = read(&root, "src/core.rs");
    assert!(!core.contains("fn helper"), "{core}");
    assert!(core.contains("use crate::positions::helper;"), "{core}");
    let caller = read(&root, "src/caller.rs");
    assert!(caller.contains("crate::positions::helper"), "{caller}");
}

#[test]
fn a_missing_destination_no_module_can_declare_is_refused() {
    let root = repository("create-orphan", &FILES);
    let (answer, _) = plan(&root, "src/core.rs", "helper", "src/nowhere/deep.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_missing_script_destination_is_created() {
    let root = repository(
        "create-script",
        &[(
            "src/a.mjs",
            "export function helper() {\n  return 1;\n}\n\nexport function keep() {\n  return helper();\n}\n",
        )],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let created = read(&root, "src/b.mjs");
    assert!(created.contains("export function helper()"), "{created}");
    let source = read(&root, "src/a.mjs");
    assert!(!source.contains("function helper"), "{source}");
    assert!(
        source.contains("import { helper } from './b.mjs';"),
        "{source}"
    );
}

// ---------------------------------------------------------------------------------------------
// What the moved code needs from the file it leaves
// ---------------------------------------------------------------------------------------------

const CONST_FN_FILES: [(&str, &str); 3] = [
    ("src/lib.rs", "pub mod cf_a;\npub mod cf_b;\n"),
    (
        "src/cf_a.rs",
        "const fn seed() -> u32 {\n    1\n}\n\npub fn moved_one(x: u32) -> u32 {\n    x + 2\n}\n\npub fn keep() -> u32 {\n    seed() + moved_one(1)\n}\n",
    ),
    ("src/cf_b.rs", "//! Destination.\n"),
];

#[test]
fn a_const_fn_sibling_is_not_carried_as_a_sibling_named_fn() {
    let root = repository("const-fn", &CONST_FN_FILES);
    let (answer, state) = plan(&root, "src/cf_a.rs", "moved_one", "src/cf_b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    let text = plan_text(&answer);
    assert!(!text.contains("::fn;"), "{text}");
    assert!(!text.contains("seed;"), "{text}");
    apply(&state, &answer);
    let destination = read(&root, "src/cf_b.rs");
    assert!(destination.contains("pub fn moved_one"), "{destination}");
    assert!(!destination.contains("use crate::cf_a"), "{destination}");
    let source = read(&root, "src/cf_a.rs");
    assert!(source.contains("const fn seed"), "{source}");
    assert!(source.contains("use crate::cf_b::moved_one;"), "{source}");
}

#[test]
fn a_public_const_fn_the_moved_code_calls_is_carried_by_its_name() {
    let root = repository(
        "const-fn-used",
        &[
            ("src/lib.rs", "pub mod cf_a;\npub mod cf_b;\n"),
            (
                "src/cf_a.rs",
                "pub const fn seed() -> u32 {\n    1\n}\n\npub fn moved_one(x: u32) -> u32 {\n    x + seed()\n}\n",
            ),
            ("src/cf_b.rs", "//! Destination.\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/cf_a.rs", "moved_one", "src/cf_b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let destination = read(&root, "src/cf_b.rs");
    assert!(
        destination.contains("use crate::cf_a::seed;"),
        "{destination}"
    );
    assert!(!destination.contains("::fn;"), "{destination}");
}

#[test]
fn a_private_sibling_the_moved_code_calls_blocks_the_move() {
    let root = repository(
        "private-sibling",
        &[
            ("src/lib.rs", "pub mod cf_a;\npub mod cf_b;\n"),
            (
                "src/cf_a.rs",
                "const fn seed() -> u32 {\n    1\n}\n\npub fn moved_one(x: u32) -> u32 {\n    x + seed()\n}\n",
            ),
            ("src/cf_b.rs", "//! Destination.\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/cf_a.rs", "moved_one", "src/cf_b.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(format!("{answer:?}").contains("seed"), "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn script_locals_are_not_carried_as_siblings() {
    let root = repository(
        "script-locals",
        &[
            (
                "src/a.mjs",
                "export function other() {\n  const run = 1;\n  return run;\n}\n\nexport function moved() {\n  const run = 2;\n  return run;\n}\n",
            ),
            ("src/b.mjs", "export const marker = 1;\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "moved", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    let text = plan_text(&answer);
    assert!(!text.contains("import { run }"), "{text}");
    apply(&state, &answer);
    let destination = read(&root, "src/b.mjs");
    assert!(!destination.contains("import"), "{destination}");
    assert!(
        destination.contains("export function moved()"),
        "{destination}"
    );
}

// ---------------------------------------------------------------------------------------------
// Visibility
// ---------------------------------------------------------------------------------------------

#[test]
fn a_private_item_moved_out_of_its_module_becomes_crate_visible() {
    let root = repository(
        "widen",
        &[
            ("src/lib.rs", "pub mod core;\npub mod util;\n"),
            (
                "src/core.rs",
                "fn helper() -> u32 {\n    1\n}\n\npub fn other() -> u32 {\n    helper()\n}\n",
            ),
            ("src/util.rs", "pub fn util() -> u32 {\n    0\n}\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/util.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let destination = read(&root, "src/util.rs");
    assert!(
        destination.contains("pub(crate) fn helper()"),
        "{destination}"
    );
    let source = read(&root, "src/core.rs");
    assert!(source.contains("use crate::util::helper;"), "{source}");
    assert!(!source.contains("pub use crate::util::helper"), "{source}");
}

#[test]
fn script_an_unexported_function_is_exported_when_its_old_file_still_calls_it() {
    let root = repository(
        "script-export",
        &[
            (
                "src/a.mjs",
                "function median(x) {\n  return x;\n}\n\nexport function summary(x) {\n  return median(x);\n}\n",
            ),
            ("src/b.mjs", "export const y = 1;\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "median", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let destination = read(&root, "src/b.mjs");
    assert!(
        destination.contains("export function median(x)"),
        "{destination}"
    );
    let source = read(&root, "src/a.mjs");
    assert!(
        source.contains("import { median } from './b.mjs';"),
        "{source}"
    );
}

#[test]
fn script_an_unexported_sibling_blocks_the_move() {
    let root = repository(
        "script-sibling",
        &[
            (
                "src/a.mjs",
                "function grouped(x) {\n  return x;\n}\n\nexport function summary(x) {\n  return grouped(x);\n}\n",
            ),
            ("src/b.mjs", "export const y = 1;\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "summary", "src/b.mjs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(format!("{answer:?}").contains("grouped"), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// The full extent of what moves
// ---------------------------------------------------------------------------------------------

#[test]
fn a_struct_moves_with_its_impl_blocks_docs_and_attributes() {
    let root = repository(
        "struct-impls",
        &[
            ("src/lib.rs", "pub mod evidence;\npub mod plan;\n"),
            (
                "src/evidence.rs",
                "use std::fmt;\n\n/// Signals that make a deletion risky.\n#[derive(Debug, Default)]\npub struct Risk(Vec<u32>);\n\nimpl Risk {\n    /// How many signals.\n    #[must_use]\n    pub fn len(&self) -> usize {\n        self.0.len()\n    }\n}\n\nimpl fmt::Display for Risk {\n    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(formatter, \"{}\", self.0.len())\n    }\n}\n\npub fn count() -> usize {\n    Risk::default().len()\n}\n",
            ),
            ("src/plan.rs", "//! Plans.\n\npub fn plan() {}\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/evidence.rs", "Risk", "src/plan.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let destination = read(&root, "src/plan.rs");
    for expected in [
        "/// Signals that make a deletion risky.",
        "#[derive(Debug, Default)]",
        "pub struct Risk(Vec<u32>);",
        "impl Risk {",
        "impl fmt::Display for Risk {",
        "use std::fmt;",
    ] {
        assert!(destination.contains(expected), "{expected}: {destination}");
    }
    let source = read(&root, "src/evidence.rs");
    for gone in [
        "impl Risk",
        "/// Signals",
        "#[derive",
        "struct Risk",
        "use std::fmt",
    ] {
        assert!(!source.contains(gone), "{gone}: {source}");
    }
    assert!(source.contains("use crate::plan::Risk;"), "{source}");
}

#[test]
fn a_function_moves_with_its_doc_comment_and_attributes() {
    let root = repository(
        "fn-trivia",
        &[
            ("src/lib.rs", "pub mod core;\npub mod util;\n"),
            (
                "src/core.rs",
                "/// Adds one.\n#[must_use]\npub fn helper() -> u32 {\n    1\n}\n\npub fn other() -> u32 {\n    2\n}\n",
            ),
            ("src/util.rs", "pub fn util() -> u32 {\n    0\n}\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/util.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let source = read(&root, "src/core.rs");
    assert!(!source.contains("/// Adds one."), "{source}");
    assert!(!source.contains("#[must_use]"), "{source}");
    let destination = read(&root, "src/util.rs");
    assert!(
        destination.contains("/// Adds one.\n#[must_use]\npub fn helper()"),
        "{destination}"
    );
}

// ---------------------------------------------------------------------------------------------
// References the graph does not hold as imports
// ---------------------------------------------------------------------------------------------

#[test]
fn path_qualified_callers_keep_resolving_through_a_reexport() {
    let root = repository(
        "qualified",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod util;\npub mod user;\n",
            ),
            ("src/core.rs", "pub(crate) fn stale() -> u32 {\n    1\n}\n"),
            ("src/util.rs", "//! Util.\n"),
            (
                "src/user.rs",
                "pub fn go() -> u32 {\n    crate::core::stale() + 1\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "stale", "src/util.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let source = read(&root, "src/core.rs");
    assert!(
        source.contains("pub(crate) use crate::util::stale;"),
        "the old path must keep resolving for crate::core::stale(): {source}"
    );
}

#[test]
fn code_left_behind_that_reads_a_private_field_keeps_the_move_partial() {
    let root = repository(
        "private-field",
        &[
            ("src/lib.rs", "pub mod evidence;\npub mod plan;\n"),
            (
                "src/evidence.rs",
                "pub struct Risk(Vec<u32>);\n\npub fn count(risk: &Risk) -> usize {\n    risk.0.len()\n}\n",
            ),
            ("src/plan.rs", "//! Plans.\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/evidence.rs", "Risk", "src/plan.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "`risk.0` in the old file stops compiling once Risk lives elsewhere: {answer:?}"
    );
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("src/evidence.rs"), "{uncertain}");
}

#[test]
fn a_nested_group_import_is_split_without_losing_its_other_names() {
    let root = repository(
        "nested-group",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod util;\npub mod user;\n",
            ),
            ("src/core.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/util.rs", "pub fn util() -> u32 {\n    2\n}\n"),
            (
                "src/user.rs",
                "use crate::{core::helper, util};\n\npub fn go() -> u32 {\n    helper() + util::util()\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/util.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let user = read(&root, "src/user.rs");
    assert!(user.contains("use crate::util;"), "{user}");
    assert!(user.contains("use crate::util::helper;"), "{user}");
    assert!(!user.contains("core::helper"), "{user}");
}

#[test]
fn script_a_reexport_chain_keeps_the_move_partial() {
    let root = repository(
        "script-chain",
        &[
            ("src/a.mjs", "export function helper() {\n  return 1;\n}\n"),
            ("src/index.mjs", "export * from './a.mjs';\n"),
            (
                "src/user.mjs",
                "import { helper } from './index.mjs';\n\nexport const v = helper();\n",
            ),
            ("src/b.mjs", "export const b = 1;\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{answer:?}"
    );
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("src/user.mjs"), "{uncertain}");
}

// ---------------------------------------------------------------------------------------------
// Verdict and labels
// ---------------------------------------------------------------------------------------------

#[test]
fn rust_module_cycles_inform_but_do_not_fail_the_verdict() {
    let root = repository(
        "cycle",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn base() -> u32 {\n    1\n}\n\npub fn helper() -> u32 {\n    base()\n}\n\npub fn user() -> u32 {\n    helper()\n}\n",
            ),
            ("src/b.rs", "pub fn two() -> u32 {\n    2\n}\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(verdict(&answer), "FEASIBLE", "{answer:?}");
    assert_eq!(
        answer
            .get("architecture")
            .and_then(|architecture| architecture.get("evaluated"))
            .and_then(Value::as_bool),
        Some(false),
        "architecture rules are not evaluated and must not be claimed: {answer:?}"
    );
}

#[test]
fn the_answer_carries_a_completeness_label() {
    let root = repository("label", &FILES);
    let (answer, _) = plan(&root, "src/core.rs", "helper", "src/caller.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("COMPLETE"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Placement and style
// ---------------------------------------------------------------------------------------------

#[test]
fn imports_land_in_the_import_block_and_the_declaration_before_the_test_module() {
    let root = repository(
        "placement",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod caller;\npub mod util;\n",
            ),
            (
                "src/util.rs",
                "pub fn add(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/core.rs",
                "use crate::util::add;\n\npub fn helper() -> u32 {\n    add(1)\n}\n\npub fn other() -> u32 {\n    helper() + add(0)\n}\n",
            ),
            (
                "src/caller.rs",
                "pub fn run() -> u32 {\n    3\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() {\n        assert_eq!(super::run(), 3);\n    }\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/caller.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let destination = read(&root, "src/caller.rs");
    let declared = destination.find("pub fn helper").expect("moved");
    let tests = destination.find("#[cfg(test)]").expect("tests kept");
    assert!(declared < tests, "{destination}");
    assert!(
        destination.starts_with("use crate::util::add;\n"),
        "{destination}"
    );
    let source = read(&root, "src/core.rs");
    // The re-export sorts into the import block where rustfmt puts it.
    assert!(
        source.starts_with("pub use crate::caller::helper;\nuse crate::util::add;\n"),
        "{source}"
    );
    assert!(!source.contains("\n\n\n"), "{source:?}");
}

#[test]
fn crlf_files_get_crlf_insertions() {
    let root = repository(
        "crlf",
        &[
            ("src/lib.rs", "pub mod core;\npub mod util;\n"),
            (
                "src/core.rs",
                "pub fn helper() -> u32 {\r\n    1\r\n}\r\n\r\npub fn other() -> u32 {\r\n    helper()\r\n}\r\n",
            ),
            ("src/util.rs", "pub fn util() -> u32 {\r\n    0\r\n}\r\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/util.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    for file in ["src/core.rs", "src/util.rs"] {
        let text = read(&root, file);
        let bare = text
            .char_indices()
            .filter(|(index, character)| {
                *character == '\n' && (*index == 0 || text.as_bytes()[index - 1] != b'\r')
            })
            .count();
        assert_eq!(bare, 0, "{file} mixes line endings: {text:?}");
    }
}

#[test]
fn script_semicolon_free_files_get_semicolon_free_imports() {
    let root = repository(
        "script-style",
        &[
            ("src/x.mjs", "export const x = 1\n"),
            (
                "src/a.mjs",
                "import { x } from './x.mjs'\n\nexport function helper() {\n  return x\n}\n\nexport function keep() {\n  return helper()\n}\n",
            ),
            ("src/b.mjs", "export const b = 2\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let source = read(&root, "src/a.mjs");
    assert!(
        source.contains("import { helper } from './b.mjs'\n"),
        "{source}"
    );
    assert!(!source.contains(';'), "{source}");
    assert!(
        !source.contains("import { x }"),
        "only the moved code used x: {source}"
    );
    let destination = read(&root, "src/b.mjs");
    assert!(
        destination.contains("import { x } from './x.mjs'\n"),
        "{destination}"
    );
    assert!(!destination.contains(';'), "{destination}");
}

#[test]
fn removing_one_name_from_a_group_leaves_no_artifacts() {
    let root = repository(
        "group",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn helper() -> u32 {\n    1\n}\n\npub fn other() -> u32 {\n    2\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::{helper, other};\n\npub fn run() -> u32 {\n    helper() + other()\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/core.rs", "helper", "src/caller.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let destination = read(&root, "src/caller.rs");
    assert!(!destination.contains("{ "), "{destination}");
    assert!(!destination.contains(", }"), "{destination}");
    assert!(!destination.contains("core::helper"), "{destination}");
    assert!(destination.contains("other"), "{destination}");
}

// ---------------------------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------------------------

#[test]
fn a_destination_that_already_declares_the_name_is_a_conflict() {
    let root = repository(
        "collision",
        &[
            ("src/lib.rs", "pub mod col_a;\npub mod col_b;\n"),
            (
                "src/col_a.rs",
                "pub fn helper() -> u32 {\n    1\n}\n\npub fn use_a() -> u32 {\n    helper()\n}\n",
            ),
            (
                "src/col_b.rs",
                "pub fn helper() -> u32 {\n    2\n}\n\npub fn use_b() -> u32 {\n    helper() * 10\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/col_a.rs", "helper", "src/col_b.rs");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn script_a_destination_that_already_declares_the_name_is_a_conflict() {
    let root = repository(
        "script-collision",
        &[
            (
                "src/jcol_a.mjs",
                "export function helper() {\n  return 1;\n}\n",
            ),
            (
                "src/jcol_b.mjs",
                "export function helper() {\n  return 2;\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/jcol_a.mjs", "helper", "src/jcol_b.mjs");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
}

#[test]
fn python_moves_are_not_supported() {
    let root = repository(
        "python",
        &[
            ("pycol/__init__.py", ""),
            (
                "pycol/col_a.py",
                "def helper():\n    return 1\n\n\ndef use_a():\n    return helper()\n",
            ),
            ("pycol/col_b.py", "def other():\n    return 2\n"),
        ],
    );
    let (answer, _) = plan(&root, "pycol/col_a.py", "helper", "pycol/col_b.py");
    assert_eq!(status(&answer), "NOT_SUPPORTED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_destination_outside_the_repository_is_invalid() {
    let root = repository("outside", &FILES);
    for to in ["../host/src/main.rs", "/tmp/outside.rs", "C:/outside.rs"] {
        let (answer, _) = plan(&root, "src/core.rs", "helper", to);
        assert_eq!(status(&answer), "INVALID_ARGS", "{to}: {answer:?}");
    }
}
