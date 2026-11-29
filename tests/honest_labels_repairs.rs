//! Labels that once claimed more than their evidence, re-created and pinned.
//!
//! Each case is a plan that used to come back `COMPLETE`, or an edit that used to come back
//! `RESOLVED`, while the result failed to compile, failed its doc tests or broke at run time:
//! a default export imported under another name, `self.method()` inside another type's `impl`,
//! a Python member call on an unrelated receiver, a component call renamed without its import, a
//! module's `.pyi` stub, a Rust doc test. Beside them, the labels that must stay strong: a
//! `COMPLETE` plan lists nothing as uncertain (text mentions are reported apart), an exact `use`
//! of another module's same-named item does not hold a rename back, and a capped bulk listing
//! says how much it left out.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const PACKAGE: &str = "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-repairs-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    let rust = files.iter().any(|(path, _)| {
        Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
    });
    if rust && !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
    }
    if !rust && !files.iter().any(|(path, _)| *path == "package.json") {
        fs::write(root.join("package.json"), PACKAGE).expect("package");
    }
    root
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), tool, arguments)
        .expect("declared tool")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The id of the symbol `name` declared in `file`, the first one in source order when the file
/// declares several.
fn id_in(root: &Path, file: &str, name: &str) -> String {
    let engine = Weavatrix::open(root).expect("repository opens");
    engine
        .state()
        .graph()
        .nodes()
        .iter()
        .filter(|node| {
            node.kind != weavatrix_rust::NodeKind::File
                && node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .min_by_key(|node| node.span.as_ref().map(|span| span.start.line))
        .map_or_else(
            || panic!("{name} in {file} is not in the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

/// One planned edit.
#[derive(Debug)]
struct Edit {
    path: String,
    line: u64,
    provenance: String,
}

fn edits(answer: &Value) -> Vec<Edit> {
    let mut found = Vec::new();
    for file in answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for edit in file
            .get("edits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            found.push(Edit {
                path: text(file, "path").to_owned(),
                line: edit.get("startLine").and_then(Value::as_u64).unwrap_or(0),
                provenance: text(edit, "provenance").to_owned(),
            });
        }
    }
    found
}

fn provenance_at(answer: &Value, path: &str, line: u64) -> Vec<String> {
    edits(answer)
        .into_iter()
        .filter(|edit| edit.path == path && edit.line == line)
        .map(|edit| edit.provenance)
        .collect()
}

fn list<'a>(answer: &'a Value, key: &str) -> &'a [Value] {
    answer
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn uncertain(answer: &Value) -> &[Value] {
    list(answer, "uncertainReferences")
}

/// The kinds of the uncertain entries on `file`:`line`.
fn kinds_at(answer: &Value, file: &str, line: u64) -> Vec<String> {
    uncertain(answer)
        .iter()
        .filter(|entry| {
            text(entry, "file") == file && entry.get("line").and_then(Value::as_u64) == Some(line)
        })
        .map(|entry| text(entry, "kind").to_owned())
        .collect()
}

/// A complete plan: `COMPLETE`, and nothing listed as uncertain.
fn assert_complete(answer: &Value) {
    assert_eq!(text(answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        uncertain(answer).is_empty(),
        "a COMPLETE plan has no open site: {answer:?}"
    );
}

/// A partial plan: `PARTIAL`, and every listed site says where and why.
fn assert_partial(answer: &Value) {
    assert_eq!(text(answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(!uncertain(answer).is_empty(), "{answer:?}");
    for entry in uncertain(answer) {
        assert!(!text(entry, "file").is_empty(), "no file: {entry:?}");
        assert!(!text(entry, "reason").is_empty(), "no reason: {entry:?}");
        if entry.get("line").is_some() {
            assert!(!text(entry, "context").is_empty(), "no context: {entry:?}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// change_signature: a default export
// ---------------------------------------------------------------------------------------------

/// A default export is called under whatever name its importer picks. A search for the
/// declaration's own name finds no call, and the graph links none, so the plan once said
/// `COMPLETE` with no call site, and `calc(1, 2)` silently kept a removed argument.
#[test]
fn change_signature_of_a_default_export_lists_the_calls_under_the_importers_name() {
    let root = repository(
        "signature-default",
        &[
            (
                "src/core.js",
                "export default function compute(_alpha, beta) {\n  return beta * 10;\n}\n",
            ),
            (
                "src/caller.js",
                "import calc from './core.js';\n\nconsole.log(calc(1, 2));\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 0}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_partial(&answer);
    assert!(
        kinds_at(&answer, "src/core.js", 1).contains(&"DEFAULT_EXPORT".to_owned()),
        "{answer:?}"
    );
    assert!(
        kinds_at(&answer, "src/caller.js", 3).contains(&"ALIAS_REFERENCE".to_owned()),
        "the call under the importer's name is listed: {answer:?}"
    );
    assert!(
        edits(&answer).iter().all(|edit| edit.path == "src/core.js"),
        "nothing proves `calc(1, 2)` is this declaration's call, so it is not rewritten: \
         {answer:?}"
    );
    assert_eq!(provenance_at(&answer, "src/core.js", 1), ["EXTRACTED"]);
}

#[test]
fn change_signature_of_a_typescript_or_commonjs_default_export_is_never_complete() {
    let typed = repository(
        "signature-default-ts",
        &[
            (
                "src/core.ts",
                "export default function compute(alpha: number, beta: number): number {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/caller.ts",
                "import calc from './core';\n\nexport function run(): number {\n  return calc(1, 2);\n}\n",
            ),
        ],
    );
    let id = id_in(&typed, "src/core.ts", "compute");
    let answer = call(
        &typed,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "add_parameter", "name": "gamma", "type": "number"}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_partial(&answer);
    assert!(
        kinds_at(&answer, "src/core.ts", 1).contains(&"DEFAULT_EXPORT".to_owned()),
        "{answer:?}"
    );

    let common = repository(
        "signature-default-cjs",
        &[
            (
                "package.json",
                "{\"name\":\"fixture\",\"version\":\"0.0.0\"}\n",
            ),
            (
                "src/core.js",
                "function compute(alpha, beta) {\n  return alpha * 2;\n}\n\nmodule.exports = compute;\n",
            ),
            (
                "src/caller.js",
                "const calc = require('./core');\n\nconsole.log(calc(1, 2));\n",
            ),
        ],
    );
    let id = id_in(&common, "src/core.js", "compute");
    let answer = call(
        &common,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_partial(&answer);
    assert!(
        kinds_at(&answer, "src/core.js", 1).contains(&"DEFAULT_EXPORT".to_owned()),
        "{answer:?}"
    );
}

/// A default import under the declaration's own name is examined like every other occurrence of
/// the name: its call is rewritten or listed, never both.
#[test]
fn a_default_import_under_the_declarations_own_name_is_examined_once() {
    let root = repository(
        "signature-default-same",
        &[
            (
                "src/core.js",
                "export default function compute(alpha, beta) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/caller.js",
                "import compute from './core.js';\n\nconsole.log(compute(1, 2));\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_partial(&answer);
    let edited = !provenance_at(&answer, "src/caller.js", 3).is_empty();
    let listed = !kinds_at(&answer, "src/caller.js", 3).is_empty();
    assert!(
        edited != listed,
        "edited {edited}, listed {listed}: {answer:?}"
    );
}

/// A named export is still judged by its occurrences: the default-export rule adds no doubt
/// where there is none.
#[test]
fn change_signature_of_a_named_export_with_proven_calls_stays_complete() {
    let root = repository(
        "signature-named",
        &[
            (
                "src/core.js",
                "export function compute(alpha, beta) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/caller.js",
                "import { compute } from './core.js';\n\nexport function run() {\n  return compute(1, 2);\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    assert_complete(&answer);
}

// ---------------------------------------------------------------------------------------------
// rename_symbol: member calls
// ---------------------------------------------------------------------------------------------

const SHAPES: &str = "pub struct A;\n\nimpl A {\n    pub fn clone(&self) -> A {\n        A\n    }\n\n    pub fn twice(&self) -> A {\n        self.clone()\n    }\n}\n\n#[derive(Clone)]\npub struct B;\n\nimpl B {\n    pub fn dup(&self) -> B {\n        self.clone()\n    }\n}\n";

/// weavatrix-rust binds `self.clone()` to the one `clone` method the file declares, whatever
/// `impl` the call sits in. Inside `impl B` that is B's derived `Clone`; renaming it to `copy_a`
/// fails with E0599. Inside `impl A` it is the renamed method.
///
/// Since p0b/rename a method whose call sites stay unproven is refused rather than planned
/// (`clone` is a standard name, so no call is attributed by the name). The refusal still shows
/// which edge was trusted: the call in `impl A` is one of the two proven edits, and the call in
/// `impl B` is the one call site left unproven and listed.
#[test]
fn rename_symbol_trusts_a_self_method_edge_only_inside_the_owning_impl() {
    let root = repository(
        "rename-self-method",
        &[
            ("src/lib.rs", "pub mod shapes;\n"),
            ("src/shapes.rs", SHAPES),
        ],
    );
    let id = id_in(&root, "src/shapes.rs", "clone");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "copy_a"}),
    );
    assert_eq!(text(&answer, "status"), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert_eq!(
        answer.get("provenEdits").and_then(Value::as_u64),
        Some(2),
        "the declaration and the call in `impl A`, proven by its receiver: {answer:?}"
    );
    assert_eq!(
        answer.get("callSites").and_then(Value::as_u64),
        Some(1),
        "`self` in `impl B` is a B; only that call is unproven: {answer:?}"
    );
    assert!(
        kinds_at(&answer, "src/shapes.rs", 18).contains(&"UNPROVEN_OCCURRENCE".to_owned()),
        "{answer:?}"
    );
}

/// `change_signature` already refused the call in `impl B`; it also called the edge an aliased
/// reference, because the edge's span starts at `self`.
#[test]
fn change_signature_lists_a_self_call_in_another_impl_once_and_for_its_receiver() {
    let root = repository(
        "signature-self-method",
        &[
            ("src/lib.rs", "pub mod shapes;\n"),
            ("src/shapes.rs", SHAPES),
        ],
    );
    let id = id_in(&root, "src/shapes.rs", "clone");
    let answer = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "add_parameter", "name": "deep", "type": "bool", "value": "false"}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let kinds = kinds_at(&answer, "src/shapes.rs", 18);
    assert_eq!(kinds, ["RECEIVER_UNPROVEN"], "{answer:?}");
    assert!(
        uncertain(&answer)
            .iter()
            .all(|entry| text(entry, "kind") != "ALIASED_REFERENCE"),
        "{answer:?}"
    );
    assert_eq!(
        provenance_at(&answer, "src/shapes.rs", 9),
        ["EXTRACTED"],
        "the call in `impl A` is proven by its receiver: {answer:?}"
    );
}

/// The Python resolver binds `self.handle.close()` to the file's only `close` by name. Renaming
/// it raised `AttributeError: '_io.TextIOWrapper' object has no attribute 'shutdown'`. A call on
/// `self` inside the owning class is still proven by its receiver.
///
/// Since p0b/rename the unrelated call, a call site no proof attributes (`close` is a standard
/// name), refuses the rename instead of leaving a `PARTIAL` plan: nothing is renamed, the call
/// on `self` inside `Box` counts among the proven edits, and the unrelated one is listed.
#[test]
fn rename_symbol_never_renames_a_python_member_call_on_an_unrelated_receiver() {
    let root = repository(
        "rename-py-member",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/store.py",
                "class Box:\n    def close(self):\n        return None\n\n    def done(self):\n        return self.close()\n\n\nclass Reader:\n    def __init__(self, path):\n        self.handle = open(path)\n\n    def done(self):\n        self.handle.close()\n",
            ),
        ],
    );
    let id = id_in(&root, "pkg/store.py", "close");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "shutdown"}),
    );
    assert_eq!(text(&answer, "status"), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert_eq!(
        answer.get("provenEdits").and_then(Value::as_u64),
        Some(2),
        "the `def` and `self.close()` inside Box, a Box: {answer:?}"
    );
    assert_eq!(
        answer.get("callSites").and_then(Value::as_u64),
        Some(1),
        "`self.handle` is a file object, not a Box: {answer:?}"
    );
    assert!(
        !kinds_at(&answer, "pkg/store.py", 14).is_empty(),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// rename_symbol: bindings, stubs and doc tests
// ---------------------------------------------------------------------------------------------

/// A component's script block binds by `import`, which this crate does not parse there, so a
/// renamed call would name nothing (`ReferenceError`). The call and its import stay together:
/// neither is edited, both are listed.
#[test]
fn rename_symbol_never_renames_a_component_call_without_its_import() {
    let root = repository(
        "rename-components",
        &[
            (
                "src/core.js",
                "export function compute(alpha) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/Widget.vue",
                "<template><div>{{ shown }}</div></template>\n<script setup>\nimport { compute } from './core.js';\nconst shown = compute(1);\n</script>\n",
            ),
            (
                "src/Card.svelte",
                "<script>\n  import { compute } from './core.js';\n  let shown = compute(1);\n</script>\n<p>{shown}</p>\n",
            ),
            (
                "src/index.html",
                "<script type=\"module\">\nimport { compute } from './core.js';\ndocument.title = String(compute(1));\n</script>\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    for (file, import, use_line) in [
        ("src/Widget.vue", 3, 4),
        ("src/Card.svelte", 2, 3),
        ("src/index.html", 2, 3),
    ] {
        assert!(
            provenance_at(&answer, file, import).is_empty()
                && provenance_at(&answer, file, use_line).is_empty(),
            "{file}: {answer:?}"
        );
        assert!(
            !kinds_at(&answer, file, import).is_empty()
                && !kinds_at(&answer, file, use_line).is_empty(),
            "{file}: both are listed: {answer:?}"
        );
    }
    assert_partial(&answer);
}

/// A type checker reads `pkg/core.pyi` instead of `pkg/core.py`. Its `def compute` is the
/// renamed function's own interface, not another symbol's declaration.
#[test]
fn rename_symbol_is_not_complete_while_the_modules_stub_keeps_the_old_name() {
    let root = repository(
        "rename-stub",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", "def compute(alpha):\n    return alpha * 2\n"),
            ("pkg/core.pyi", "def compute(alpha: int) -> int: ...\n"),
            (
                "pkg/use.py",
                "from pkg.core import compute\n\nprint(compute(1))\n",
            ),
        ],
    );
    let id = id_in(&root, "pkg/core.py", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_partial(&answer);
    assert_eq!(
        kinds_at(&answer, "pkg/core.pyi", 1),
        ["STUB_OCCURRENCE"],
        "{answer:?}"
    );
}

const DOC_TESTED: [(&str, &str); 3] = [
    ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
    (
        "src/core.rs",
        "/// Keeps `alpha` simple.\n///\n/// ```\n/// assert_eq!(fixture::core::alpha(1, 2), 1);\n/// ```\npub fn alpha(value: u32, _legacy: u32) -> u32 {\n    value\n}\n",
    ),
    (
        "src/caller.rs",
        "use crate::core::alpha;\n\npub fn run() -> u32 {\n    alpha(1, 2)\n}\n",
    ),
];

/// `cargo test --doc` compiles the fenced block: after the rename (or the removed parameter) it
/// fails with E0425 (or E0061), though `cargo check` passes. The block is open code, listed as
/// a `DOC_TEST`, in `rename_symbol`, `change_signature` and `move_symbol` alike.
#[test]
fn a_rust_doc_test_that_calls_the_symbol_keeps_rename_signature_and_move_partial() {
    let root = repository("doctest", &DOC_TESTED);
    let id = id_in(&root, "src/core.rs", "alpha");
    let rename = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "first"}),
    );
    assert_eq!(text(&rename, "status"), "PLANNED", "{rename:?}");
    assert_partial(&rename);
    assert_eq!(
        kinds_at(&rename, "src/core.rs", 4),
        ["DOC_TEST"],
        "{rename:?}"
    );
    assert!(
        list(&rename, "textOccurrences")
            .iter()
            .any(|entry| entry.get("line").and_then(Value::as_u64) == Some(1)),
        "the prose mention is text, reported apart: {rename:?}"
    );

    let signature = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    assert_eq!(text(&signature, "status"), "PLANNED", "{signature:?}");
    assert_partial(&signature);
    assert_eq!(
        kinds_at(&signature, "src/core.rs", 4),
        ["DOC_TEST"],
        "{signature:?}"
    );

    // The doc test names the item by its old path; whether that path still resolves after the
    // move is not something the plan proves about doc-test code, so it stays open.
    let moved = call(
        &root,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/caller.rs"}),
    );
    assert_eq!(text(&moved, "status"), "EVALUATED", "{moved:?}");
    assert_partial(&moved);
    assert_eq!(
        kinds_at(&moved, "src/core.rs", 4),
        ["DOC_TEST"],
        "{moved:?}"
    );
}

/// A block rustdoc does not compile is prose: it neither blocks completeness nor is listed as
/// uncertain.
#[test]
fn a_text_block_in_a_doc_comment_does_not_hold_a_rename_back() {
    let root = repository(
        "doctext",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "/// ```text\n/// alpha(1, 2)\n/// ```\npub fn alpha(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::alpha;\n\npub fn run() -> u32 {\n    alpha(1)\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.rs", "alpha");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "first"}),
    );
    assert_complete(&answer);
    assert_eq!(
        answer.get("textOccurrenceCount").and_then(Value::as_u64),
        Some(1),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// COMPLETE means nothing open
// ---------------------------------------------------------------------------------------------

/// A comment that spells the old name is no use of it: the plan is `COMPLETE`, lists nothing as
/// uncertain, and reports the comment in `textOccurrences`.
#[test]
fn a_complete_rename_lists_nothing_as_uncertain_and_reports_text_apart() {
    let root = repository(
        "complete-with-text",
        &[
            (
                "src/core.js",
                "// compute doubles its input\nexport function compute(alpha) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/caller.js",
                "import { compute } from './core.js';\n\nexport function run() {\n  return compute(1);\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_complete(&answer);
    let reported = list(&answer, "textOccurrences");
    assert!(
        reported
            .iter()
            .any(|entry| text(entry, "file") == "src/core.js"
                && entry.get("line").and_then(Value::as_u64) == Some(1)
                && text(entry, "kind") == "TEXT_OCCURRENCE"),
        "{answer:?}"
    );
    assert!(provenance_at(&answer, "src/core.js", 1).is_empty());

    let batch = call(
        &root,
        "rename_related_symbols",
        &json!({"renames": [{"symbol": id, "new_name": "calculate"}]}),
    );
    assert_eq!(text(&batch, "completeness"), "COMPLETE", "{batch:?}");
    assert!(uncertain(&batch).is_empty(), "{batch:?}");
    assert!(!list(&batch, "textOccurrences").is_empty(), "{batch:?}");
}

const SEEDS: [(&str, &str); 4] = [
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
];

/// `use crate::seed_b::helper;` imports `seed_b`'s own item, and the call it binds is `seed_b`'s:
/// scope proves both name something else, so they no longer hold a rename of `seed_a`'s helper
/// back.
#[test]
fn renaming_one_helper_is_complete_beside_an_exact_import_of_anothers() {
    let root = repository("seed-complete", &SEEDS);
    let id = id_in(&root, "src/seed_a.rs", "helper");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "helper_a"}),
    );
    assert_complete(&answer);
    assert_eq!(provenance_at(&answer, "src/seed_a.rs", 1), ["EXTRACTED"]);
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.path == "src/seed_a.rs"),
        "{answer:?}"
    );

    let batch = call(
        &root,
        "rename_related_symbols",
        &json!({"renames": [{"symbol": id, "new_name": "helper_a"}]}),
    );
    assert_eq!(text(&batch, "completeness"), "COMPLETE", "{batch:?}");
    assert!(uncertain(&batch).is_empty(), "{batch:?}");
}

/// The same import is open again once nothing proves which module it names.
#[test]
fn an_import_of_the_same_name_from_an_unresolved_module_stays_open() {
    let root = repository(
        "seed-unresolved",
        &[
            ("src/lib.rs", "pub mod seed_a;\npub mod seed_c;\n"),
            ("src/seed_a.rs", "pub fn helper() -> u8 {\n    1\n}\n"),
            (
                "src/seed_c.rs",
                "use crate::missing::helper;\n\npub fn combined() -> u8 {\n    helper()\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/seed_a.rs", "helper");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "helper_a"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_partial(&answer);
    assert!(
        !kinds_at(&answer, "src/seed_c.rs", 1).is_empty(),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// bulk_replace: a capped listing says how much it left out
// ---------------------------------------------------------------------------------------------

#[test]
fn a_partial_bulk_plan_says_how_many_open_sites_it_did_not_list() {
    let lines = (0..50)
        .map(|index| format!("    t += probe({index}); // probe here"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let source = format!(
        "pub fn probe(n: u32) -> u32 {{\n    n\n}}\n\npub fn many() -> u32 {{\n    let mut t = 0;\n{lines}    t\n}}\n"
    );
    let root = repository(
        "bulk-many-open",
        &[
            ("src/lib.rs", source.as_str()),
            (
                "src/other.rs",
                "pub fn q() -> u32 {\n    crate::probe(1)\n}\n",
            ),
        ],
    );
    let arguments = json!({
        "pattern": "probe\\(\\d+\\);.*|crate::probe",
        "literal": false,
        "replacement": "X",
        "expected_count": 1,
    });
    let answer = call(&root, "bulk_replace", &arguments);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let listed = uncertain(&answer).len();
    assert_eq!(
        answer.get("uncertainCount").and_then(Value::as_u64),
        Some(50),
        "listed {listed}: {answer:?}"
    );
    assert_eq!(
        answer.get("truncated").and_then(Value::as_bool),
        Some(listed < 50),
        "{answer:?}"
    );
}
