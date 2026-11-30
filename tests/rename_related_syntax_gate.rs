//! `rename_related_symbols` writes through the same writer as `rename_symbol` and
//! `apply_edit_plan`: its apply answer says which syntax check judged each file it wrote
//! (`syntaxGate`), warns when only the lexical check ran, and repeats what the previewed batch
//! left open — exactly as `rename_symbol` does for the same files.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-related-gate-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn id_in(root: &Path, file: &str, name: &str) -> String {
    let engine = Weavatrix::open(root).expect("opens");
    engine
        .state()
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
            || panic!("{name} in {file} is missing"),
            |node| node.id.as_str().to_owned(),
        )
}

/// Previews then applies `arguments` through `tool`; the apply answer.
fn preview_and_apply(root: &Path, tool: &str, mut arguments: Value) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let preview = session.call(&state, tool, &arguments).expect("tool");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no token: {preview:?}"))
        .to_owned();
    if let Some(object) = arguments.as_object_mut() {
        object.insert("mode".to_owned(), json!("apply"));
        object.insert("confirm_token".to_owned(), json!(token));
    }
    let applied = session.call(&state, tool, &arguments).expect("tool");
    assert_eq!(
        applied.get("status").and_then(Value::as_str),
        Some("APPLIED"),
        "{applied:?}"
    );
    applied
}

/// The gate each written file was judged by, sorted.
fn gates(answer: &Value) -> Vec<(String, String)> {
    let mut found = answer
        .get("syntaxGate")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("no syntaxGate: {answer:?}"))
        .iter()
        .map(|gate| {
            (
                gate.get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                gate.get("gate")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect::<Vec<_>>();
    found.sort();
    found
}

fn warns_lexical(answer: &Value) -> bool {
    answer
        .get("warnings")
        .and_then(Value::as_array)
        .is_some_and(|warnings| {
            warnings.iter().any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|text| text.contains("only the lexical syntax check ran"))
            })
        })
}

const SCRIPTS: [(&str, &str); 5] = [
    ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
    (
        "core.mjs",
        "export function dbl(v) {\n    return v * 2\n}\n",
    ),
    (
        "use.mjs",
        "import { dbl } from './core.mjs'\nconsole.log(dbl(1))\n",
    ),
    ("pkg/core.py", "def dbl(v):\n    return v * 2\n"),
    ("pkg/use.py", "from pkg.core import dbl\n\nprint(dbl(1))\n"),
];

#[test]
fn a_batch_apply_reports_the_syntax_gate_rename_symbol_reports() {
    let mut files = SCRIPTS.to_vec();
    files.push(("pkg/__init__.py", ""));
    let single = fixture("single", &files);
    let mut single_gates = Vec::new();
    for file in ["core.mjs", "pkg/core.py"] {
        let id = id_in(&single, file, "dbl");
        let applied = preview_and_apply(
            &single,
            "rename_symbol",
            json!({"symbol": id, "new_name": "twice"}),
        );
        assert!(warns_lexical(&applied), "{applied:?}");
        single_gates.extend(gates(&applied));
    }
    single_gates.sort();
    let batch = fixture("batch", &files);
    let renames = ["core.mjs", "pkg/core.py"]
        .iter()
        .map(|file| json!({"symbol": id_in(&batch, file, "dbl"), "new_name": "twice"}))
        .collect::<Vec<_>>();
    let applied = preview_and_apply(
        &batch,
        "rename_related_symbols",
        json!({"renames": renames}),
    );
    assert_eq!(gates(&applied), single_gates, "{applied:?}");
    assert!(
        gates(&applied).iter().all(|(_, gate)| gate == "LEXICAL"),
        "{applied:?}"
    );
    assert!(warns_lexical(&applied), "{applied:?}");
    assert!(
        applied.get("undoId").and_then(Value::as_str).is_some(),
        "{applied:?}"
    );
    assert_eq!(
        applied.get("renamedEdits").and_then(Value::as_u64),
        Some(6),
        "{applied:?}"
    );
    assert_eq!(
        applied
            .get("renames")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2),
        "{applied:?}"
    );
    assert_eq!(
        fs::read_to_string(batch.join("use.mjs")).expect("written"),
        "import { twice } from './core.mjs'\nconsole.log(twice(1))\n"
    );
}

#[test]
fn a_rust_batch_apply_is_parsed_and_a_partial_batch_says_so_once() {
    let root = fixture(
        "rust-partial",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
            ),
            (
                "src/lib.rs",
                "pub mod core;\n\n/// ```\n/// fixture::core::alpha(1);\n/// ```\npub fn run() -> u32 {\n    core::alpha(1)\n}\n",
            ),
            (
                "src/core.rs",
                "pub fn alpha(value: u32) -> u32 {\n    value + 1\n}\n",
            ),
        ],
    );
    let id = id_in(&root, "src/core.rs", "alpha");
    let applied = preview_and_apply(
        &root,
        "rename_related_symbols",
        json!({"renames": [{"symbol": id, "new_name": "first"}]}),
    );
    assert!(
        gates(&applied).iter().all(|(_, gate)| gate == "PARSED"),
        "{applied:?}"
    );
    assert!(!warns_lexical(&applied), "{applied:?}");
    assert_eq!(
        applied.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "the doc test stays open: {applied:?}"
    );
    let warnings = applied
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let open = warnings
        .iter()
        .filter(|warning| warning.as_str() == Some("GRAPH_PROVEN_SITES_ONLY"))
        .count();
    assert_eq!(open, 1, "the notes are repeated once: {applied:?}");
}
