//! Every label the rewriting tools emit has to follow from evidence.
//!
//! `completeness` is `COMPLETE` only when every planned site is backed by a graph edge or a
//! parser *and* the repository-wide name net leaves no code occurrence unexplained and no file
//! unread; otherwise it is `PARTIAL`, and each open site is listed with its file, line, context
//! and reason. An edit's `provenance` names what placed it: `RESOLVED` for a graph edge that
//! resolved the reference, `EXTRACTED` for a parser, `LEXICAL_EXACT` for a text match. No
//! language server runs in this crate, so `EXACT_LSP` never appears, and a name-only graph match
//! is never `RESOLVED`.
//!
//! One genuinely complete plan, one that must stay partial, and one case per provenance kind,
//! for each of `rename_symbol`, `rename_related_symbols`, `change_signature`, `bulk_replace` and
//! `move_symbol`.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-honest-{}-{name}", std::process::id()));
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
        fs::write(
            root.join("package.json"),
            "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
        )
        .expect("package");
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

/// The id of the symbol named `name` declared in `file`.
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

/// One planned edit: path, 1-based line, provenance.
#[derive(Debug, Clone)]
struct Edit {
    path: String,
    line: u64,
    provenance: String,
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

/// No edit claims a language server, and every edit carries a contract provenance.
fn assert_honest_provenance(answer: &Value) {
    let all = edits(answer);
    assert!(!all.is_empty(), "the plan has edits: {answer:?}");
    for edit in &all {
        assert!(
            matches!(
                edit.provenance.as_str(),
                "RESOLVED" | "EXTRACTED" | "LEXICAL_EXACT"
            ),
            "no LSP runs here, and every edit names its evidence: {edit:?}"
        );
    }
}

/// A complete plan lists nothing open.
fn assert_complete(answer: &Value) {
    assert_eq!(text(answer, "completeness"), "COMPLETE", "{answer:?}");
    let open = uncertain(answer);
    assert!(
        open.is_empty(),
        "a COMPLETE plan has no open site: {open:?}"
    );
}

/// A partial plan names every open site: an occurrence by file, line, context and reason, a
/// whole file by file and reason. Returns the entries.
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

fn lists(open: &[Value], file: &str, line: u64) -> bool {
    open.iter().any(|entry| {
        text(entry, "file") == file && entry.get("line").and_then(Value::as_u64) == Some(line)
    })
}

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

/// A JavaScript function, one import of it and one call the graph resolves through that exact
/// imported-name binding.
const SCRIPT: [(&str, &str); 2] = [
    (
        "src/core.js",
        "export function compute(alpha, beta) {\n  return alpha * 2;\n}\n",
    ),
    (
        "src/caller.js",
        "import { compute } from './core.js';\n\nexport function run() {\n  return compute(1, 2);\n}\n",
    ),
];

/// `o.compute` names the word as a member: no proof says it is, or is not, the function.
const MEMBER_USE: (&str, &str) = (
    "src/other.js",
    "export function pick(o) {\n  return o.compute;\n}\n",
);

fn script_with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut files = SCRIPT.to_vec();
    files.extend_from_slice(extra);
    files
}

// ---------------------------------------------------------------------------------------------
// rename_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn rename_symbol_complete_plan_labels_each_site_by_what_proved_it() {
    let root = repository("rename-complete", &SCRIPT);
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_complete(&answer);
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/core.js", 1),
        ["EXTRACTED"],
        "the declaration is placed by the parser: {answer:?}"
    );
    assert_eq!(
        provenance_at(&answer, "src/caller.js", 1),
        ["EXTRACTED"],
        "the import specifier is placed by parsing the import statement: {answer:?}"
    );
    assert_eq!(
        provenance_at(&answer, "src/caller.js", 4),
        ["RESOLVED"],
        "the call is a graph edge resolved through the exact imported binding: {answer:?}"
    );
}

#[test]
fn rename_symbol_stays_partial_while_an_occurrence_is_unexplained() {
    let root = repository("rename-partial", &script_with(&[MEMBER_USE]));
    let id = id_in(&root, "src/core.js", "compute");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "calculate"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/other.js", 2), "{open:?}");
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.path != "src/other.js"),
        "an unproven occurrence is listed, never edited: {answer:?}"
    );
}

#[test]
fn rename_symbol_a_name_only_graph_edge_is_not_resolved() {
    // `alpha(1)` carries a Calls edge the graph matched only "through an import of the defining
    // module": a name match. The scope that binds `alpha` to the `use` proves it, so the site is
    // the parser's, never the graph resolver's.
    let root = repository(
        "rename-weak-edge",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn alpha(value: u32) -> u32 {\n    value\n}\n",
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
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_complete(&answer);
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/caller.rs", 4),
        ["EXTRACTED"],
        "{answer:?}"
    );
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.provenance != "RESOLVED"),
        "no edge here resolved a binding: {answer:?}"
    );
}

#[test]
fn rename_symbol_a_site_only_a_name_match_places_is_lexical_and_keeps_the_plan_partial() {
    // The call in main.py reaches the function as a member of a package that re-exports it:
    // the graph's edge only matched the name, and the package's name is also passed as a value,
    // so nothing proves `pkg` is still that package where the member is read. It is renamed,
    // labelled for what it is, and listed.
    let root = repository(
        "rename-name-match",
        &[
            ("pkg/__init__.py", "from .core import resolve_target\n"),
            (
                "pkg/core.py",
                "def resolve_target(selector):\n    return selector\n",
            ),
            (
                "main.py",
                "import pkg\n\nprint(pkg.resolve_target(2))\nprint(pkg)\n",
            ),
        ],
    );
    let id = id_in(&root, "pkg/core.py", "resolve_target");
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": id, "new_name": "locate"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "main.py", 3),
        ["LEXICAL_EXACT"],
        "a name match is never RESOLVED or EXTRACTED: {answer:?}"
    );
    assert_eq!(
        provenance_at(&answer, "pkg/__init__.py", 1),
        ["EXTRACTED"],
        "the re-export is parsed: {answer:?}"
    );
    let open = assert_partial(&answer);
    assert!(
        open.iter().any(|entry| text(entry, "file") == "main.py"
            && entry.get("line").and_then(Value::as_u64) == Some(3)
            && text(entry, "kind") == "NAME_MATCHED_SITE"),
        "a renamed site only its spelling places is listed: {open:?}"
    );
}

const ROUTE: [(&str, &str); 2] = [
    (
        "src/server.js",
        "import express from 'express';\nconst app = express();\napp.get('/users', (req, res) => res.send('ok'));\n",
    ),
    (
        "src/client.js",
        "export function load() {\n  return fetch('/users');\n}\n",
    ),
];

#[test]
fn rename_symbol_a_route_literal_is_a_text_match_and_its_callers_stay_open() {
    let root = repository("rename-route", &ROUTE);
    let answer = call(
        &root,
        "rename_symbol",
        &json!({"symbol": "domain:endpoint:GET__users", "new_name": "/people"}),
    );
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/server.js", 3),
        ["LEXICAL_EXACT"],
        "the literal is found by text on the endpoint's line: {answer:?}"
    );
    let open = assert_partial(&answer);
    assert!(
        lists(&open, "src/client.js", 2),
        "a client naming the old path is an open site: {open:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// rename_related_symbols
// ---------------------------------------------------------------------------------------------

#[test]
fn rename_related_complete_batch_carries_each_edits_own_provenance() {
    let root = repository("related-complete", &SCRIPT);
    let compute = id_in(&root, "src/core.js", "compute");
    let run = id_in(&root, "src/caller.js", "run");
    let answer = call(
        &root,
        "rename_related_symbols",
        &json!({"renames": [
            {"symbol": compute, "new_name": "calculate"},
            {"symbol": run, "new_name": "start"},
        ]}),
    );
    assert_eq!(text(&answer, "status"), "PREVIEW_OK", "{answer:?}");
    assert_complete(&answer);
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/caller.js", 4),
        ["RESOLVED"],
        "{answer:?}"
    );
    assert_eq!(
        provenance_at(&answer, "src/caller.js", 3),
        ["EXTRACTED"],
        "{answer:?}"
    );
}

#[test]
fn rename_related_a_route_in_the_batch_is_lexical_and_never_complete() {
    let root = repository("related-route", &ROUTE);
    let answer = call(
        &root,
        "rename_related_symbols",
        &json!({"renames": [{"symbol": "domain:endpoint:GET__users", "new_name": "/people"}]}),
    );
    assert_eq!(text(&answer, "status"), "PREVIEW_OK", "{answer:?}");
    assert_eq!(
        provenance_at(&answer, "src/server.js", 3),
        ["LEXICAL_EXACT"],
        "{answer:?}"
    );
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/client.js", 2), "{open:?}");
}

#[test]
fn rename_related_batch_is_partial_when_one_rename_leaves_an_occurrence_open() {
    let root = repository("related-partial", &script_with(&[MEMBER_USE]));
    let compute = id_in(&root, "src/core.js", "compute");
    let run = id_in(&root, "src/caller.js", "run");
    let answer = call(
        &root,
        "rename_related_symbols",
        &json!({"renames": [
            {"symbol": compute, "new_name": "calculate"},
            {"symbol": run, "new_name": "start"},
        ]}),
    );
    assert_eq!(text(&answer, "status"), "PREVIEW_OK", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/other.js", 2), "{open:?}");
}

// ---------------------------------------------------------------------------------------------
// change_signature
// ---------------------------------------------------------------------------------------------

fn remove_second(root: &Path, file: &str, name: &str) -> Value {
    let id = id_in(root, file, name);
    call(
        root,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    )
}

#[test]
fn change_signature_is_complete_when_every_occurrence_is_a_proven_call() {
    let root = repository("signature-complete", &SCRIPT);
    let answer = remove_second(&root, "src/core.js", "compute");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_complete(&answer);
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/core.js", 1),
        ["EXTRACTED"],
        "{answer:?}"
    );
    assert_eq!(
        provenance_at(&answer, "src/caller.js", 4),
        ["RESOLVED"],
        "{answer:?}"
    );
    let warnings = format!("{:?}", answer.get("warnings"));
    assert!(
        !warnings.contains("GRAPH_PROVEN_CALL_SITES_ONLY"),
        "a complete plan does not warn that it is not: {warnings}"
    );
}

#[test]
fn change_signature_a_namespace_call_is_extracted_not_resolved() {
    let root = repository(
        "signature-namespace",
        &[
            SCRIPT[0],
            (
                "src/caller.js",
                "import * as core from './core.js';\n\nexport function run() {\n  return core.compute(1, 2);\n}\n",
            ),
        ],
    );
    let answer = remove_second(&root, "src/core.js", "compute");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/caller.js", 4),
        ["EXTRACTED"],
        "the namespace import is parsed; no graph edge resolved the call: {answer:?}"
    );
    assert_complete(&answer);
}

#[test]
fn change_signature_a_method_call_proven_by_its_receiver_is_extracted() {
    let root = repository(
        "signature-method",
        &[(
            "src/box.js",
            "export class Box {\n  grow(alpha, beta) {\n    return alpha;\n  }\n\n  twice() {\n    return this.grow(1, 2);\n  }\n}\n",
        )],
    );
    let answer = remove_second(&root, "src/box.js", "grow");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/box.js", 7),
        ["EXTRACTED"],
        "`this` inside the owning class is read from the syntax; a method edge is a name \
         match: {answer:?}"
    );
    assert_complete(&answer);
}

#[test]
fn change_signature_a_name_only_graph_edge_is_not_resolved() {
    let root = repository(
        "signature-weak-edge",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn alpha(value: u32, legacy: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::alpha;\n\npub fn run() -> u32 {\n    alpha(1, 2)\n}\n",
            ),
        ],
    );
    let answer = remove_second(&root, "src/core.rs", "alpha");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_honest_provenance(&answer);
    assert_eq!(
        provenance_at(&answer, "src/caller.rs", 4),
        ["EXTRACTED"],
        "the edge only matched the name through the module import; the exact `use` is what \
         proves the call: {answer:?}"
    );
    assert_complete(&answer);
}

#[test]
fn change_signature_is_partial_while_the_function_is_used_as_a_value() {
    let root = repository(
        "signature-partial",
        &script_with(&[(
            "src/value.js",
            "import { compute } from './core.js';\n\nexport const handlers = [compute];\n",
        )]),
    );
    let answer = remove_second(&root, "src/core.js", "compute");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/value.js", 3), "{open:?}");
    let warnings = format!("{:?}", answer.get("warnings"));
    assert!(
        warnings.contains("GRAPH_PROVEN_CALL_SITES_ONLY"),
        "{warnings}"
    );
}

// ---------------------------------------------------------------------------------------------
// bulk_replace
// ---------------------------------------------------------------------------------------------

const BULK: [(&str, &str); 3] = [
    ("src/lib.rs", "pub mod a;\npub mod b;\n"),
    (
        "src/a.rs",
        "pub fn probe(n: u32) -> u32 {\n    n\n}\n\npub fn one() -> u32 {\n    probe(1)\n}\n",
    ),
    (
        "src/b.rs",
        "use crate::a::probe;\n\npub fn two() -> u32 {\n    let s = \"x\"; // probe here\n    probe(s.len() as u32)\n}\n",
    ),
];

fn bulk(root: &Path, arguments: &Value) -> Value {
    call(root, "bulk_replace", arguments)
}

#[test]
fn bulk_replace_plan_of_every_match_is_complete_and_lexical() {
    let root = repository("bulk-complete", &BULK);
    let arguments = json!({"pattern": "\\bprobe\\b", "literal": false, "replacement": "sample"});
    let preview = bulk(&root, &arguments);
    let total = preview.get("total").and_then(Value::as_u64).unwrap_or(0);
    assert_eq!(total, 4, "{preview:?}");
    let mut planning = arguments.clone();
    planning["expected_count"] = json!(total);
    let answer = bulk(&root, &planning);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_complete(&answer);
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.provenance == "LEXICAL_EXACT"),
        "a pattern match is a text match: {answer:?}"
    );
}

#[test]
fn bulk_replace_is_partial_while_a_match_is_seen_and_not_planned() {
    let root = repository("bulk-partial", &BULK);
    // `let s = .*` starts in code and runs into a string and a comment: listed, not planned.
    let arguments = json!({"pattern": "let s = .*", "literal": false, "replacement": "let s = 1;"});
    let preview = bulk(&root, &arguments);
    assert_eq!(text(&preview, "status"), "UNPROVEN", "{preview:?}");
    // With a plannable match beside it, the plan is partial and names the open one.
    let arguments = json!({
        "pattern": "(probe\\(1\\)|let s = .*)",
        "literal": false,
        "replacement": "probe(9)",
        "expected_count": 1,
    });
    let answer = bulk(&root, &arguments);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/b.rs", 4), "{open:?}");
}

#[test]
fn bulk_replace_a_selection_is_complete_only_when_nothing_seen_is_left_unplanned() {
    let root = repository("bulk-select", &BULK);
    let arguments = json!({"pattern": "\\bprobe\\(", "literal": false, "replacement": "sample("});
    let preview = bulk(&root, &arguments);
    let ids = preview
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|occurrence| occurrence.get("id").cloned())
        .collect::<Vec<_>>();
    assert!(!ids.is_empty(), "{preview:?}");
    let mut selecting = arguments.clone();
    selecting["occurrence_ids"] = Value::Array(ids[..1].to_vec());
    let answer = bulk(&root, &selecting);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_complete(&answer);

    // The same selection, when the scan also saw a match it could not plan, is partial.
    let doubtful = json!({
        "pattern": "(probe\\(1\\)|let s = .*)",
        "literal": false,
        "replacement": "probe(9)",
    });
    let preview = bulk(&root, &doubtful);
    let ids = preview
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|occurrence| occurrence.get("id").cloned())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 1, "{preview:?}");
    let mut selecting = doubtful.clone();
    selecting["occurrence_ids"] = Value::Array(ids);
    let answer = bulk(&root, &selecting);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(lists(&open, "src/b.rs", 4), "{open:?}");
}

#[test]
fn bulk_replace_a_selection_beside_a_match_outside_the_index_is_partial() {
    let root = repository(
        "bulk-select-outside",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"1.0.16\"\nedition = \"2024\"\n",
            ),
            ("src/lib.rs", "pub const VERSION: &str = \"1.0.16\";\n"),
        ],
    );
    let arguments = json!({"pattern": "1.0.16", "replacement": "1.0.17", "include_trivia": true});
    let preview = bulk(&root, &arguments);
    let ids = preview
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|occurrence| occurrence.get("id").cloned())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 1, "{preview:?}");
    let mut selecting = arguments.clone();
    selecting["occurrence_ids"] = Value::Array(ids);
    let answer = bulk(&root, &selecting);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    let open = assert_partial(&answer);
    assert!(
        open.iter().any(|entry| text(entry, "file") == "Cargo.toml"),
        "the manifest matches and is never edited, which the caller could not choose: {open:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// move_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn move_symbol_complete_plan_is_parser_placed() {
    let root = repository(
        "move-complete",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod util;\npub mod user;\n",
            ),
            (
                "src/core.rs",
                "pub fn helper() -> u32 {\n    1\n}\n\npub fn keep() -> u32 {\n    2\n}\n",
            ),
            ("src/util.rs", "pub fn util() -> u32 {\n    3\n}\n"),
            (
                "src/user.rs",
                "use crate::core::helper;\n\npub fn go() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.rs", "helper");
    let answer = call(
        &root,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/util.rs"}),
    );
    assert_eq!(text(&answer, "status"), "EVALUATED", "{answer:?}");
    assert_complete(&answer);
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.provenance == "EXTRACTED"),
        "every cut, insertion and retargeted import is placed by a parser: {answer:?}"
    );
    assert_eq!(
        answer
            .get("plan")
            .and_then(|plan| plan.get("completeness"))
            .and_then(Value::as_str),
        Some("COMPLETE"),
        "{answer:?}"
    );
}

#[test]
fn move_symbol_is_partial_while_an_occurrence_is_unexplained() {
    let root = repository(
        "move-partial",
        &[
            ("src/a.mjs", "export function helper() {\n  return 1;\n}\n"),
            ("src/b.mjs", "export const b = 1;\n"),
            (
                "src/user.mjs",
                "export async function load() {\n  const m = await import('./a.mjs');\n  return m.helper();\n}\n",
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
    assert!(
        lists(&open, "src/user.mjs", 3),
        "the dynamic import's member call is an open site, by line: {open:?}"
    );
    assert!(
        edits(&answer)
            .iter()
            .all(|edit| edit.provenance == "EXTRACTED"),
        "{answer:?}"
    );
}
