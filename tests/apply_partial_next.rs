//! What a `PARTIAL` plan's preview and apply say is left open names only what the plan carries.
//!
//! A plan that is `PARTIAL` only for its lexical syntax gate has warnings and no uncertain
//! references, yet its preview said "applying it leaves its uncertainReferences and warnings open"
//! and its apply "the uncertainReferences it lists were not changed". The `next` of each now
//! names the notes the plan does carry.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-partial-next-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The planner's answer, the preview and the apply of one plan.
fn steps(root: &Path, tool: &str, arguments: &Value) -> [Value; 3] {
    let state = Weavatrix::open(root)
        .expect("repository opens")
        .state()
        .clone();
    let session = RefactorSession::new(true);
    let planned = session
        .call(&state, tool, arguments)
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
    [planned, preview, applied]
}

/// The preview and the apply are `PARTIAL` for their warnings alone and say only that.
fn partial_for_warnings_only(steps: &[Value; 3]) {
    let [planned, preview, applied] = steps;
    assert!(planned.get("uncertainReferences").is_none(), "{planned:?}");
    for answer in [preview, applied] {
        assert_eq!(text(answer, "completeness"), "PARTIAL", "{answer:?}");
        assert!(answer.get("uncertainReferences").is_none(), "{answer:?}");
        let next = text(answer, "next");
        assert!(next.contains("PARTIAL"), "{answer:?}");
        assert!(
            !next.contains("uncertainReferences"),
            "the plan lists no uncertain reference: {next}"
        );
        assert!(next.contains("warnings name"), "{next}");
    }
}

#[test]
fn a_python_insertion_partial_for_its_lexical_gate_cites_no_uncertain_reference() {
    let root = repository(
        "python",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/a.py",
                "def first():\r\n    return 1\r\n\r\n\r\ndef second():\r\n    return 2\r\n",
            ),
        ],
    );
    let steps = steps(
        &root,
        "edit_symbol",
        &json!({"symbol": "second", "operation": "insert_before_symbol",
                "content": "def between():\n    return 3\n\n\n"}),
    );
    let _ = fs::remove_dir_all(&root);
    partial_for_warnings_only(&steps);
}

#[test]
fn a_typescript_import_cleanup_partial_for_its_lexical_gate_cites_no_uncertain_reference() {
    let root = repository(
        "typescript",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/lib.ts",
                "export function one(): number {\n  return 1\n}\nexport function two(): number {\n  return 2\n}\n",
            ),
            (
                "src/a.ts",
                "import { one, two } from './lib'\n\nexport function run(): number {\n  return one()\n}\n",
            ),
        ],
    );
    let steps = steps(&root, "organize_imports", &json!({"file": "src/a.ts"}));
    let _ = fs::remove_dir_all(&root);
    partial_for_warnings_only(&steps);
}

#[test]
fn a_plan_with_uncertain_references_still_names_them() {
    let root = repository(
        "rust",
        &[
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n\nmacro_rules! twice {\n    ($e:expr) => {\n        $e + $e\n    };\n}\n\npub fn run() -> u32 {\n    twice!(add(1, 2))\n}\n",
            ),
        ],
    );
    let [planned, preview, applied] = steps(
        &root,
        "edit_symbol",
        &json!({"symbol": "add", "operation": "replace_symbol_body",
                "content": "pub fn add(a: u32) -> u32 {\n    a\n}"}),
    );
    let _ = fs::remove_dir_all(&root);
    assert!(planned.get("uncertainReferences").is_some(), "{planned:?}");
    assert!(
        text(&preview, "next").contains("its uncertainReferences and what its warnings name"),
        "{preview:?}"
    );
    assert!(
        text(&applied, "next").contains("the uncertainReferences it lists"),
        "{applied:?}"
    );
}
