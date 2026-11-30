//! Adversarial checks of the labels `rename_symbol`, `rename_related_symbols`,
//! `change_signature`, `bulk_replace` and `move_symbol` emit.
//!
//! Each case re-creates a reported gap or a near variant of one (other languages, CRLF, paths,
//! re-exports, interpolation, capped scans, unreadable files) and pins what the planner must
//! say: an edit's provenance names what placed it, `COMPLETE` only when nothing is left open,
//! and every open site is listed rather than silently dropped.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const PACKAGE: &str = "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n";

fn repository_bytes(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-honest-adv-{}-{name}", std::process::id()));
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

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let bytes = files
        .iter()
        .map(|(path, text)| (*path, text.as_bytes()))
        .collect::<Vec<_>>();
    repository_bytes(name, &bytes)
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

fn node_id(state: &RepositoryState, file: &str, name: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind != weavatrix_rust::NodeKind::File
                && node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .map_or_else(
            || panic!("{name} in {file} is not in the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

fn id_in(root: &Path, file: &str, name: &str) -> String {
    let engine = Weavatrix::open(root).expect("repository opens");
    node_id(engine.state(), file, name)
}

/// One planned edit: path, 1-based line, provenance, before, after.
#[derive(Debug, Clone)]
struct Edit {
    path: String,
    line: u64,
    provenance: String,
    before: String,
    after: String,
}

fn edits(answer: &Value) -> Vec<Edit> {
    let mut found = Vec::new();
    let files = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for file in files {
        let path = text(&file, "path").to_owned();
        for edit in file
            .get("edits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            found.push(Edit {
                path: path.clone(),
                line: edit
                    .get("startLine")
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
                provenance: text(&edit, "provenance").to_owned(),
                before: text(&edit, "before").to_owned(),
                after: text(&edit, "after").to_owned(),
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

fn uncertain(answer: &Value) -> Vec<Value> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn lists(open: &[Value], file: &str, line: u64) -> bool {
    open.iter().any(|entry| {
        text(entry, "file") == file && entry.get("line").and_then(Value::as_u64) == Some(line)
    })
}

/// Every edit names a contract provenance, and none claims a language server.
fn assert_honest_provenance(answer: &Value) {
    for edit in edits(answer) {
        assert!(
            matches!(
                edit.provenance.as_str(),
                "RESOLVED" | "EXTRACTED" | "LEXICAL_EXACT"
            ),
            "{edit:?}"
        );
    }
}

/// A partial plan names every open site; one with a line also names its context.
fn assert_partial(answer: &Value) -> Vec<Value> {
    assert_eq!(text(answer, "completeness"), "PARTIAL", "{answer:?}");
    let open = uncertain(answer);
    assert!(!open.is_empty(), "a PARTIAL plan says why: {answer:?}");
    for entry in &open {
        assert!(!text(entry, "file").is_empty(), "no file: {entry:?}");
        assert!(!text(entry, "reason").is_empty(), "no reason: {entry:?}");
        if entry.get("line").is_some() {
            assert!(!text(entry, "context").is_empty(), "no context: {entry:?}");
        }
    }
    open
}

fn ids(preview: &Value) -> Vec<Value> {
    preview
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|occurrence| occurrence.get("id").cloned())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// rename_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn rename_rust_paths_macros_values_and_aliased_reexports_are_parser_placed() {
    let root = repository(
        "rename-rust-paths",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod caller;\npub use crate::core::alpha as beta;\n",
            ),
            (
                "src/core.rs",
                "pub fn alpha(value: u32, legacy: u32) -> u32 {\n    let _ = legacy;\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "pub fn run() -> u32 {\n    crate::core::alpha(1, 2) + super::core::alpha(3, 4) + crate::beta(5, 6)\n}\n\npub fn twice() -> u32 {\n    assert_eq!(crate::core::alpha(1, 2), 1);\n    let f = crate::core::alpha;\n    f(1, 2)\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.rs", "alpha");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "first"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(uncertain(&answer).is_empty(), "{answer:?}");
    let all = edits(&answer);
    assert_eq!(all.len(), 6, "{all:?}");
    assert!(
        all.iter()
            .all(|edit| edit.provenance == "EXTRACTED" && edit.before == "alpha"),
        "paths, a macro argument, a value use and an aliased `pub use` are read from the syntax: \
         {all:?}"
    );
    assert_eq!(provenance_at(&answer, "src/caller.rs", 6), ["EXTRACTED"]);
    assert_eq!(provenance_at(&answer, "src/lib.rs", 3), ["EXTRACTED"]);
    assert!(
        all.iter().all(|edit| edit.before != "beta"),
        "the alias `beta` is another name and stays: {all:?}"
    );
}

#[test]
fn rename_through_reexport_statements_renames_both_forms_and_labels_them_parsed() {
    let root = repository(
        "rename-reexports",
        &[
            (
                "scripts/pack.mjs",
                "export function packRecords(items) {\n  return items.length;\n}\n",
            ),
            (
                "scripts/barrel.mjs",
                "export { packRecords } from './pack.mjs';\nexport { packRecords as packAll } from './pack.mjs';\n",
            ),
            (
                "scripts/use.mjs",
                "import { packRecords, packAll } from './barrel.mjs';\n\nexport const n = packRecords([1]) + packAll([2]);\n",
            ),
        ],
    );
    let id = id_in(&root, "scripts/pack.mjs", "packRecords");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "collectPackRecords"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "scripts/barrel.mjs", 1),
        ["EXTRACTED"]
    );
    assert_eq!(
        provenance_at(&answer, "scripts/barrel.mjs", 2),
        ["EXTRACTED"]
    );
    assert_eq!(provenance_at(&answer, "scripts/use.mjs", 1), ["EXTRACTED"]);
    assert!(
        edits(&answer).iter().all(|edit| edit.before != "packAll"),
        "{answer:?}"
    );
}

#[test]
fn rename_in_a_nested_python_root_reaches_the_cross_file_sites() {
    let root = repository(
        "rename-nested-python",
        &[
            ("package.json", PACKAGE),
            ("index.js", "export const x = 1;\n"),
            ("benchmarks/fixtures/python/src/__init__.py", ""),
            (
                "benchmarks/fixtures/python/src/core.py",
                "def resolve_target(selector):\n    return selector\n",
            ),
            ("benchmarks/fixtures/python/tests/__init__.py", ""),
            (
                "benchmarks/fixtures/python/tests/test_smoke.py",
                "import unittest\nfrom src.core import resolve_target\n\n\nclass Smoke(unittest.TestCase):\n    def test_it(self):\n        self.assertEqual(resolve_target(2), 2)\n",
            ),
        ],
    );
    let id = id_in(
        &root,
        "benchmarks/fixtures/python/src/core.py",
        "resolve_target",
    );
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "locate_target"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let test = "benchmarks/fixtures/python/tests/test_smoke.py";
    assert_eq!(provenance_at(&answer, test, 2), ["EXTRACTED"], "{answer:?}");
    assert_eq!(provenance_at(&answer, test, 7), ["EXTRACTED"], "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
}

#[test]
fn rename_in_crlf_files_keeps_the_same_labels() {
    let root = repository(
        "rename-crlf",
        &[
            (
                "src/core.js",
                "export function compute(alpha) {\r\n  return alpha * 2;\r\n}\r\n",
            ),
            (
                "src/caller.js",
                "import { compute } from './core.js';\r\n\r\nexport function run() {\r\n  return compute(1);\r\n}\r\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(provenance_at(&answer, "src/core.js", 1), ["EXTRACTED"]);
    assert_eq!(provenance_at(&answer, "src/caller.js", 1), ["EXTRACTED"]);
    assert_eq!(provenance_at(&answer, "src/caller.js", 4), ["RESOLVED"]);
}

#[test]
fn rename_reaches_calls_inside_template_literals_f_strings_and_format_captures() {
    let script = repository(
        "rename-template",
        &[
            (
                "src/core.js",
                "export function compute(alpha) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/use.js",
                "import { compute } from './core.js';\n\nexport const g = `${compute(1)}`;\n",
            ),
        ],
    );
    let id = id_in(&script, "src/core.js", "compute");
    let answer = call(
        &script,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(
        provenance_at(&answer, "src/use.js", 3).len(),
        1,
        "{answer:?}"
    );

    let python = repository(
        "rename-fstring",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", "def compute(alpha):\n    return alpha * 2\n"),
            (
                "pkg/use.py",
                "from pkg.core import compute\n\nprint(f\"{compute(1)}\")\n",
            ),
        ],
    );
    let id = id_in(&python, "pkg/core.py", "compute");
    let answer = call(
        &python,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(
        provenance_at(&answer, "pkg/use.py", 3).len(),
        1,
        "{answer:?}"
    );

    let rust = repository(
        "rename-capture",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            ("src/core.rs", "pub const LIMIT: u32 = 3;\n"),
            (
                "src/caller.rs",
                "use crate::core::LIMIT;\n\npub fn run() -> String {\n    format!(\"{LIMIT}\")\n}\n",
            ),
        ],
    );
    let id = id_in(&rust, "src/core.rs", "LIMIT");
    let answer = call(
        &rust,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "CEILING"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(
        provenance_at(&answer, "src/caller.rs", 4),
        ["EXTRACTED"],
        "the inline capture is a parsed use: {answer:?}"
    );
}

/// `risk.blocking()` has a receiver no resolver types. Since p0b/rename it is renamed with the
/// method, because nothing else in the repository, the standard library or a dependency carries
/// the name (renaming the declaration alone broke the build). Nothing but the name proves it, so
/// the edit is `LEXICAL_EXACT`, the call is listed, and the plan stays `PARTIAL`.
#[test]
fn rename_of_a_rust_method_lists_unproven_receiver_calls_and_labels_their_edits_lexical() {
    let root = repository(
        "rename-rust-method",
        &[
            ("src/lib.rs", "pub mod risk;\npub mod user;\n"),
            (
                "src/risk.rs",
                "pub struct Risk(pub Vec<u32>);\n\nimpl Risk {\n    pub fn blocking(&self) -> bool {\n        !self.0.is_empty()\n    }\n\n    pub fn both(&self) -> bool {\n        self.blocking()\n    }\n}\n",
            ),
            (
                "src/user.rs",
                "use crate::risk::Risk;\n\npub fn check(risk: &Risk) -> bool {\n    risk.blocking()\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/risk.rs", "blocking");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "blocking_signals"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(
        open.iter().any(|entry| text(entry, "file") == "src/user.rs"
            && entry.get("line").and_then(Value::as_u64) == Some(4)
            && text(entry, "kind") == "METHOD_CALL_MATCHED_BY_NAME"),
        "{open:?}"
    );
    assert_eq!(
        provenance_at(&answer, "src/user.rs", 4),
        ["LEXICAL_EXACT"],
        "an unproven receiver's call is never labelled resolved or extracted: {answer:?}"
    );
}

#[test]
fn rename_through_a_python_module_alias_is_a_name_match_and_keeps_the_plan_partial() {
    // `import pkg.core as c` binds the declaring module to `c`; while `c` is only ever read as
    // `c.x`, its `c.compute` is the symbol, read from the syntax. Passed as a value too, `c` may
    // be anything where the member is read, so the edge is a name match again.
    let proven = repository(
        "rename-module-alias-proven",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", "def compute(alpha):\n    return alpha * 2\n"),
            (
                "pkg/use.py",
                "import pkg.core as c\n\nprint(c.compute(1))\n",
            ),
        ],
    );
    let id = id_in(&proven, "pkg/core.py", "compute");
    let answer = call(
        &proven,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(
        provenance_at(&answer, "pkg/use.py", 3),
        ["EXTRACTED"],
        "{answer:?}"
    );
    let root = repository(
        "rename-module-alias",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", "def compute(alpha):\n    return alpha * 2\n"),
            (
                "pkg/use.py",
                "import pkg.core as c\n\nprint(c.compute(1))\nprint(c)\n",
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
    assert_eq!(
        provenance_at(&answer, "pkg/use.py", 3),
        ["LEXICAL_EXACT"],
        "{answer:?}"
    );
    let open = assert_partial(&answer);
    assert!(
        open.iter()
            .any(|entry| text(entry, "kind") == "NAME_MATCHED_SITE"
                && text(entry, "file") == "pkg/use.py"),
        "{open:?}"
    );
}

#[test]
fn rename_with_a_commonjs_consumer_lists_every_unproven_occurrence() {
    let root = repository(
        "rename-commonjs",
        &[
            (
                "package.json",
                "{\"name\":\"fixture\",\"version\":\"0.0.0\"}\n",
            ),
            (
                "src/core.js",
                "function compute(alpha) {\n  return alpha * 2;\n}\nmodule.exports = { compute };\n",
            ),
            (
                "src/caller.js",
                "const { compute } = require('./core');\n\nmodule.exports = () => compute(1);\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    // The shorthand `module.exports = { compute }` is the module's public shape: the plan keeps
    // its key and renames its value (`compute: calculate`), so the CommonJS consumer, which no
    // import statement proves, still reads the key it destructures. It is listed, never edited.
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/caller.js", 1), "{open:?}");
    assert!(lists(&open, "src/caller.js", 3), "{open:?}");
    assert!(!lists(&open, "src/core.js", 4), "{open:?}");
    let expanded = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|file| text(file, "path") == "src/core.js")
        .flat_map(|file| {
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .any(|edit| {
            edit.get("startLine").and_then(Value::as_u64) == Some(4)
                && text(&edit, "after") == "compute: calculate"
                && text(&edit, "provenance") == "EXTRACTED"
        });
    assert!(expanded, "{answer:?}");
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.path != "src/caller.js"),
        "{answer:?}"
    );
}

#[test]
fn rename_of_a_python_route_is_a_text_match_with_its_callers_open() {
    let root = repository(
        "rename-route-python",
        &[
            (
                "app.py",
                "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.get(\"/users\")\ndef users():\n    return []\n",
            ),
            ("client.py", "import requests\n\nrequests.get(\"/users\")\n"),
        ],
    );
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": "domain:endpoint:GET__users", "new_name": "/people"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(
        provenance_at(&answer, "app.py", 6),
        ["LEXICAL_EXACT"],
        "{answer:?}"
    );
    let open = assert_partial(&answer);
    assert!(lists(&open, "client.py", 3), "{open:?}");
    assert!(
        open.iter()
            .any(|entry| text(entry, "kind") == "ROUTE_CALLERS"),
        "{open:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// rename_related_symbols
// ---------------------------------------------------------------------------------------------

#[test]
fn rename_related_never_edits_another_modules_same_named_import() {
    let root = repository(
        "related-seed",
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
    let id = id_in(&root, "src/seed_a.rs", "helper");
    let answer = call(
        &root,
        "rename_related_symbols",
        &json!({"renames": [{"symbol": id, "new_name": "helper_a"}]}),
    );
    assert_eq!(text(&answer, "status"), "PREVIEW_OK", "{answer:?}");
    assert_honest_provenance(&answer);
    let all = edits(&answer);
    assert!(
        all.iter().all(|edit| edit.path == "src/seed_a.rs"),
        "seed_c imports seed_b's helper; nothing there is this symbol: {all:?}"
    );
    assert!(
        all.iter().all(|edit| edit.provenance != "RESOLVED"),
        "{all:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// change_signature
// ---------------------------------------------------------------------------------------------

#[test]
fn change_signature_never_edits_same_named_member_calls_it_cannot_prove() {
    let root = repository(
        "signature-join",
        &[(
            "scripts/format.mjs",
            "import path from 'node:path';\n\nexport class Helpers {\n  join(parts, legacy, glue) {\n    return parts.join(glue);\n  }\n}\n\nexport function build(helpers, parts) {\n  const where = path.join('a', 'b');\n  return helpers.join(parts, 1, '-') + where;\n}\n",
        )],
    );
    let id = id_in(&root, "scripts/format.mjs", "join");
    let answer = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let all = edits(&answer);
    assert_eq!(all.len(), 1, "only the declaration: {all:?}");
    assert_eq!(all[0].line, 4);
    assert_eq!(all[0].provenance, "EXTRACTED");
    let open = assert_partial(&answer);
    for line in [5, 10, 11] {
        assert!(lists(&open, "scripts/format.mjs", line), "{line}: {open:?}");
    }
}

#[test]
fn change_signature_lists_indirect_optional_and_value_uses_and_rewrites_nested_calls() {
    let root = repository(
        "signature-indirect",
        &[
            (
                "src/core.js",
                "export function compute(alpha, beta) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/use.js",
                "import { compute } from './core.js';\n\nexport const a = compute.call(null, 1, 2);\nexport const b = compute.apply(null, [1, 2]);\nexport const c = compute?.(1, 2);\nconst f = compute;\nexport const d = f(1, 2);\nexport const e = [1].map(compute);\nexport const g = `${compute(1, 2)}`;\nexport const h = compute(compute(1, 2), 3);\n",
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
    assert_honest_provenance(&answer);
    let open = assert_partial(&answer);
    for line in [3, 4, 5, 6, 8] {
        assert!(lists(&open, "src/use.js", line), "{line}: {open:?}");
    }
    let rewritten = edits(&answer)
        .into_iter()
        .filter(|edit| edit.path == "src/use.js")
        .collect::<Vec<_>>();
    assert_eq!(
        rewritten.len(),
        3,
        "the template call and both nested calls: {rewritten:?}"
    );
    assert!(
        rewritten
            .iter()
            .all(|edit| edit.provenance == "RESOLVED" && edit.after.is_empty()),
        "{rewritten:?}"
    );
}

#[test]
fn change_signature_removes_python_keyword_arguments_by_name() {
    let root = repository(
        "signature-keywords",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/core.py",
                "def compute(alpha, beta):\n    return alpha * 2\n",
            ),
            (
                "pkg/use.py",
                "from pkg.core import compute\n\nprint(compute(alpha=1, beta=2))\nprint(compute(beta=2, alpha=1))\nprint(f\"{compute(1, 2)}\")\n",
            ),
        ],
    );
    let id = id_in(&root, "pkg/core.py", "compute");
    let answer = call(
        &root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    let removed = edits(&answer)
        .into_iter()
        .filter(|edit| edit.path == "pkg/use.py")
        .map(|edit| (edit.line, edit.before, edit.provenance))
        .collect::<Vec<_>>();
    assert_eq!(
        removed,
        [
            (3, ", beta=2".to_owned(), "RESOLVED".to_owned()),
            (4, "beta=2, ".to_owned(), "RESOLVED".to_owned()),
            (5, ", 2".to_owned(), "RESOLVED".to_owned()),
        ]
    );
}

#[test]
fn change_signature_lists_calls_in_files_it_cannot_rewrite() {
    let root = repository(
        "signature-components",
        &[
            (
                "src/core.js",
                "export function compute(alpha, beta) {\n  return alpha * 2;\n}\n",
            ),
            (
                "src/caller.js",
                "import { compute } from './core.js';\n\nexport const v = compute(1, 2);\n",
            ),
            (
                "src/Widget.vue",
                "<template><div>{{ shown }}</div></template>\n<script setup>\nimport { compute } from './core.js';\nconst shown = compute(1, 2);\n</script>\n",
            ),
            (
                "src/Card.svelte",
                "<script>\n  import { compute } from './core.js';\n  let shown = compute(1, 2);\n</script>\n<p>{shown}</p>\n",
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
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/Widget.vue", 4), "{open:?}");
    assert!(lists(&open, "src/Card.svelte", 3), "{open:?}");
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.path == "src/core.js" || edit.path == "src/caller.js"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// bulk_replace
// ---------------------------------------------------------------------------------------------

fn many_files() -> Vec<(String, String)> {
    let mut files = (0..70)
        .map(|index| {
            (
                format!("src/f{index:02}.js"),
                format!("export const v{index} = probe({index});\n"),
            )
        })
        .collect::<Vec<_>>();
    files.push((
        "src/probe.js".to_owned(),
        "export function probe(n) {\n  return n;\n}\n".to_owned(),
    ));
    files
}

#[test]
fn bulk_replace_a_selection_from_a_capped_scan_is_partial_and_names_every_unlisted_file() {
    let files = many_files();
    let borrowed = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect::<Vec<_>>();
    let root = repository("bulk-capped-selection", &borrowed);
    let arguments = json!({"pattern": "probe(", "replacement": "sample("});
    let preview = call(&root, "bulk_replace", &arguments);
    assert_eq!(
        preview.get("capped").and_then(Value::as_bool),
        Some(true),
        "{preview:?}"
    );
    let listed = ids(&preview);
    let mut selecting = arguments.clone();
    selecting["occurrence_ids"] = Value::Array(listed[..1].to_vec());
    let answer = call(&root, "bulk_replace", &selecting);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert_eq!(open.len(), 7, "{open:?}");
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.provenance == "LEXICAL_EXACT"),
        "{answer:?}"
    );

    let mut planning = arguments.clone();
    planning["expected_count"] = preview.get("total").cloned().unwrap_or_default();
    let answer = call(&root, "bulk_replace", &planning);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(assert_partial(&answer).len(), 7, "{answer:?}");
}

#[test]
fn bulk_replace_beside_an_unreadable_file_is_partial_however_it_is_planned() {
    let root = repository_bytes(
        "bulk-latin1",
        &[
            (
                "scripts/fx_latin1.py",
                b"# -*- coding: latin-1 -*-\n# caf\xe9\n\n\ndef lat_probe():\n    return 1\n\n\nprint(lat_probe())\n",
            ),
            (
                "scripts/fx_lat_user.py",
                b"from fx_latin1 import lat_probe\n\nprint(lat_probe() + 1)\n",
            ),
        ],
    );
    let arguments = json!({
        "pattern": "\\blat_probe\\b",
        "literal": false,
        "replacement": "lat_renamed",
    });
    let preview = call(&root, "bulk_replace", &arguments);
    let mut selecting = arguments.clone();
    selecting["occurrence_ids"] = Value::Array(ids(&preview));
    let answer = call(&root, "bulk_replace", &selecting);
    let open = assert_partial(&answer);
    assert!(
        open.iter()
            .any(|entry| text(entry, "file") == "scripts/fx_latin1.py"),
        "{open:?}"
    );
    let mut planning = arguments.clone();
    planning["expected_count"] = preview.get("total").cloned().unwrap_or_default();
    let answer = call(&root, "bulk_replace", &planning);
    let open = assert_partial(&answer);
    assert!(
        open.iter()
            .any(|entry| text(entry, "file") == "scripts/fx_latin1.py"),
        "{open:?}"
    );
}

#[test]
fn bulk_replace_plans_interpolated_code_and_code_after_byte_strings() {
    let root = repository(
        "bulk-interpolation",
        &[
            ("src/lib.rs", "pub mod t;\npub mod b;\n"),
            (
                "src/t.rs",
                "pub fn widget(n: u32) -> u32 {\n    n\n}\n\npub fn show() -> String {\n    let widget_count = widget(1);\n    let w = widget(2);\n    format!(\"{widget_count} {w} {}\", widget(3))\n}\n\npub fn cap() -> String {\n    let widget = 4;\n    format!(\"{widget}\")\n}\n",
            ),
            (
                "scripts/t.mjs",
                "export function widget(n) {\n  return n;\n}\nexport const s = `${widget(2)}`;\n",
            ),
            (
                "scripts/t.py",
                "def widget(n):\n    return n\n\n\nprint(f\"{widget(2)}\")\n",
            ),
            (
                "src/b.rs",
                "pub fn a() -> u32 {\n    let _q = b\"\\\"\";\n    probe(1)\n}\npub fn b() -> u32 {\n    probe(2)\n}\nfn probe(n: u32) -> u32 { n }\n",
            ),
        ],
    );
    let arguments = json!({"pattern": "\\bwidget\\b", "literal": false, "replacement": "gadget"});
    let preview = call(&root, "bulk_replace", &arguments);
    assert_eq!(
        preview.get("total").and_then(Value::as_u64),
        Some(10),
        "{preview:?}"
    );
    let mut planning = arguments.clone();
    planning["expected_count"] = json!(10);
    let answer = call(&root, "bulk_replace", &planning);
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    for (path, line) in [
        ("src/t.rs", 13),
        ("src/t.rs", 8),
        ("scripts/t.mjs", 4),
        ("scripts/t.py", 5),
    ] {
        assert_eq!(
            provenance_at(&answer, path, line),
            ["LEXICAL_EXACT"],
            "{path}:{line}: {answer:?}"
        );
    }
    let probes = call(
        &root,
        "bulk_replace",
        &json!({"pattern": "probe(", "replacement": "probe2("}),
    );
    assert_eq!(
        probes.get("total").and_then(Value::as_u64),
        Some(3),
        "code after b\"\\\"\" is still code: {probes:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// move_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn move_symbol_refuses_what_it_cannot_prove_instead_of_labelling_it() {
    let collide = repository(
        "move-collide",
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
    let answer = call(
        &collide,
        "move_symbol",
        &json!({"symbol": "src/col_a.rs#helper", "to_file": "src/col_b.rs"}),
    );
    assert_eq!(text(&answer, "status"), "CONFLICT", "{answer:?}");

    let paths = repository(
        "move-self-path",
        &[
            ("src/lib.rs", "pub mod core;\npub mod util;\n"),
            (
                "src/core.rs",
                "pub fn other() -> u32 {\n    1\n}\n\npub fn helper() -> u32 {\n    self::other() + 1\n}\n",
            ),
            ("src/util.rs", "pub fn util() -> u32 {\n    3\n}\n"),
        ],
    );
    let id = id_in(&paths, "src/core.rs", "helper");
    let answer = call(
        &paths,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/util.rs"}),
    );
    assert_eq!(text(&answer, "status"), "BLOCKED", "{answer:?}");

    let private = repository(
        "move-js-private",
        &[
            (
                "src/a.mjs",
                "function secret() {\n  return 1;\n}\n\nexport function helper() {\n  return secret() + 1;\n}\n",
            ),
            ("src/b.mjs", "export const b = 1;\n"),
        ],
    );
    let id = id_in(&private, "src/a.mjs", "helper");
    let answer = call(
        &private,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/b.mjs"}),
    );
    assert_eq!(text(&answer, "status"), "BLOCKED", "{answer:?}");

    let default = repository(
        "move-default",
        &[
            (
                "src/a.mjs",
                "export default function helper() {\n  return 1;\n}\n",
            ),
            ("src/b.mjs", "export const b = 1;\n"),
            (
                "src/user.mjs",
                "import h from './a.mjs';\n\nexport const v = h();\n",
            ),
        ],
    );
    let id = id_in(&default, "src/a.mjs", "helper");
    let answer = call(
        &default,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/b.mjs"}),
    );
    assert_eq!(text(&answer, "status"), "NOT_SUPPORTED", "{answer:?}");

    let python = repository(
        "move-python",
        &[
            ("pycol/__init__.py", ""),
            (
                "pycol/col_a.py",
                "def helper():\n    return 1\n\n\ndef use_a():\n    return helper()\n",
            ),
            ("pycol/col_b.py", "def other():\n    return 2\n"),
        ],
    );
    let answer = call(
        &python,
        "move_symbol",
        &json!({"symbol": "pycol/col_a.py#helper", "to_file": "pycol/col_b.py"}),
    );
    assert_eq!(text(&answer, "status"), "NOT_SUPPORTED", "{answer:?}");
}

#[test]
fn move_symbol_rewrites_barrels_and_aliases_and_keeps_a_namespace_member_open() {
    let root = repository(
        "move-js-consumers",
        &[
            ("src/a.mjs", "export function helper() {\n  return 1;\n}\n"),
            ("src/b.mjs", "export const b = 1;\n"),
            (
                "src/user.mjs",
                "import * as a from './a.mjs';\n\nexport const v = a.helper();\n",
            ),
            ("src/barrel.mjs", "export { helper } from './a.mjs';\n"),
            (
                "src/alias.mjs",
                "import { helper as h } from './a.mjs';\n\nexport const w = h();\n",
            ),
        ],
    );
    let id = id_in(&root, "src/a.mjs", "helper");
    let answer = call(
        &root,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/b.mjs"}),
    );
    assert_eq!(text(&answer, "status"), "EVALUATED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/user.mjs", 3), "{open:?}");
    assert_eq!(
        answer
            .get("plan")
            .and_then(|plan| plan.get("completeness"))
            .and_then(Value::as_str),
        Some("PARTIAL"),
        "the plan carries the same label as the answer: {answer:?}"
    );
    let all = edits(&answer);
    for file in ["src/barrel.mjs", "src/alias.mjs"] {
        assert!(
            all.iter()
                .any(|edit| edit.path == file && edit.after.contains("./b.mjs")),
            "{file}: {all:?}"
        );
    }
    assert!(
        all.iter().all(|edit| edit.provenance == "EXTRACTED"),
        "{all:?}"
    );
}

#[test]
fn move_symbol_complete_rust_plans_keep_every_old_path_resolving() {
    let callers = repository(
        "move-path-callers",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod util;\npub mod user;\n",
            ),
            ("src/core.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/util.rs", "pub fn util() -> u32 {\n    3\n}\n"),
            (
                "src/user.rs",
                "pub fn go() -> u32 {\n    super::core::helper() + crate::core::helper()\n}\n",
            ),
        ],
    );
    let id = id_in(&callers, "src/core.rs", "helper");
    let answer = call(
        &callers,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/util.rs"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        edits(&answer).iter().any(|edit| edit.path == "src/core.rs"
            && edit.after.contains("pub use crate::util::helper;")),
        "path-qualified callers keep resolving through a re-export: {answer:?}"
    );

    let typed = repository(
        "move-struct-impl",
        &[
            ("src/lib.rs", "pub mod core;\npub mod util;\n"),
            (
                "src/core.rs",
                "/// A risk.\n#[derive(Debug)]\npub struct Risk(Vec<u32>);\n\nimpl Risk {\n    pub fn blocking(&self) -> bool {\n        !self.0.is_empty()\n    }\n}\n\npub fn keep() -> u32 {\n    2\n}\n",
            ),
            ("src/util.rs", "pub fn util() -> u32 {\n    3\n}\n"),
        ],
    );
    let id = id_in(&typed, "src/core.rs", "Risk");
    let answer = call(
        &typed,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/util.rs"}),
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    let inserted = edits(&answer)
        .into_iter()
        .find(|edit| edit.path == "src/util.rs")
        .map(|edit| edit.after)
        .unwrap_or_default();
    for part in ["/// A risk.", "#[derive(Debug)]", "impl Risk {"] {
        assert!(inserted.contains(part), "{part}: {inserted}");
    }
}
