//! `TRAIT_IMPORTS_MATCHED_BY_NAME` names what to check, not just a code.
//!
//! `share_method_body`, `extract_duplicate` and `extract_window` move code that calls a method
//! into another module. The call resolves through the traits that module imports, which the plan
//! matched with the original's by name, so the plan is `PARTIAL` — and said so with a bare
//! warning code. Each place whose call now runs elsewhere is listed under `uncertainReferences`
//! with the helper it runs in and what to confirm, and the preview and apply repeat them.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";
const KIND: &str = "TRAIT_IMPORTS_MATCHED_BY_NAME";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-trait-match-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The `TRAIT_IMPORTS_MATCHED_BY_NAME` entries of an answer, as (file, reason).
fn matched(answer: &Value) -> Vec<(String, String)> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| text(entry, "kind") == KIND)
        .map(|entry| {
            (
                text(entry, "file").to_owned(),
                text(entry, "reason").to_owned(),
            )
        })
        .collect()
}

/// Plans with `tool`, previews and applies; the three answers.
fn steps(root: &Path, tool: &str) -> [Value; 3] {
    let state = Weavatrix::open(root)
        .expect("repository opens")
        .state()
        .clone();
    let session = RefactorSession::new(true);
    let planned = session
        .call(&state, tool, &json!({}))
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

fn cargo_check(root: &Path) -> (bool, String) {
    let output = std::process::Command::new("cargo")
        .args(["check", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// The planner is `PARTIAL` for the trait match and lists `file` for it; the preview and the
/// apply carry the entry and say what is left open.
fn explained(steps: &[Value; 3], file: &str) {
    let [planned, preview, applied] = steps;
    let warnings = format!("{:?}", planned.get("warnings"));
    assert!(warnings.contains(KIND), "{planned:?}");
    for answer in steps {
        assert_eq!(text(answer, "completeness"), "PARTIAL", "{answer:?}");
        let entries = matched(answer);
        assert!(
            entries.iter().any(|(listed, reason)| listed == file
                && reason.contains("traits")
                && reason.contains("build")),
            "{file} is not explained: {answer:?}"
        );
    }
    assert!(
        text(preview, "next").contains("uncertainReferences"),
        "{preview:?}"
    );
    assert!(
        text(applied, "next").contains("uncertainReferences"),
        "{applied:?}"
    );
}

fn shape(name: &str, body: &str) -> String {
    format!(
        "pub struct {name} {{\n    pub w: u32,\n    pub h: u32,\n    pub label: String,\n}}\n\nimpl {name} {{\n    pub fn measure(&self) -> usize {{\n        {body}\n    }}\n}}\n"
    )
}

#[test]
fn share_method_body_lists_the_wrapper_in_another_file() {
    for (label, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let root = repository(
            &format!("share-{label}"),
            &[
                (
                    "src/lib.rs",
                    &"pub mod a;\npub mod b;\n".replace('\n', newline),
                ),
                (
                    "src/a.rs",
                    &shape("A", "self.label.len()").replace('\n', newline),
                ),
                (
                    "src/b.rs",
                    &shape("B", "self.label.len()").replace('\n', newline),
                ),
            ],
        );
        let steps = steps(&root, "share_method_body");
        let (built, said) = cargo_check(&root);
        let _ = fs::remove_dir_all(&root);
        let helper_file = text(&steps[0]["helpers"][0], "file").to_owned();
        let wrapper = if helper_file == "src/a.rs" {
            "src/b.rs"
        } else {
            "src/a.rs"
        };
        explained(&steps, wrapper);
        assert_eq!(matched(&steps[0]).len(), 1, "{label}: {:?}", steps[0]);
        assert!(built, "{label}: {said}");
    }
}

#[test]
fn share_method_body_in_one_file_has_nothing_to_list() {
    let source = format!(
        "{}\n{}",
        shape("A", "self.label.len()"),
        shape("B", "self.label.len()")
    );
    let root = repository(
        "share-one-file",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
    );
    let answer = RefactorSession::read_only()
        .call(
            Weavatrix::open(&root).expect("opens").state(),
            "share_method_body",
            &json!({}),
        )
        .expect("declared tool");
    let _ = fs::remove_dir_all(&root);
    assert!(matched(&answer).is_empty(), "{answer:?}");
    assert!(
        !format!("{:?}", answer.get("warnings")).contains(KIND),
        "{answer:?}"
    );
}

#[test]
fn extract_duplicate_lists_the_replaced_copy() {
    // Each module imports a `lower_case` name from outside the standard library, which is taken
    // for no trait by its case alone: only then are the traits matched by name (a module with no
    // such import is compared exactly and the plan is COMPLETE; see tests/completeness_audit.rs).
    let copy = |run: &str, value: u32| {
        format!(
            "#[allow(unused_imports)]\nuse crate::util::tag;\n\nfn cap(x: u32) -> u32 {{\n    x.min(10)\n}}\n\npub fn {run}() -> u32 {{\n    cap({value})\n}}\n"
        )
    };
    let root = repository(
        "duplicate",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\npub mod util;\n",
            ),
            ("src/util.rs", "pub fn tag() -> u32 {\n    0\n}\n"),
            ("src/alpha.rs", &copy("alpha_run", 1)),
            ("src/beta.rs", &copy("beta_run", 2)),
        ],
    );
    let steps = steps(&root, "extract_duplicate");
    let (built, said) = cargo_check(&root);
    let _ = fs::remove_dir_all(&root);
    let replaced = text(&steps[0]["deleted"][0], "file").to_owned();
    explained(&steps, &replaced);
    assert!(built, "{said}");
}

#[test]
fn extract_window_lists_the_file_whose_window_calls_the_helper() {
    // As for `extract_duplicate`: the traits are matched by name only where a module imports a
    // `lower_case` name from outside the standard library.
    let function = |name: &str, tail: &str| {
        format!(
            "#[allow(unused_imports)]\nuse crate::util::tag;\n\npub fn {name}(a: u32, b: u32) -> u32 {{\n    let x: u32 = a + b;\n    let y: u32 = x.pow(2);\n    let z: u32 = y + 3;\n    let w: u32 = z * 4;\n    w + {tail}\n}}\n"
        )
    };
    let root = repository(
        "window",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod util;\n"),
            ("src/util.rs", "pub fn tag() -> u32 {\n    0\n}\n"),
            ("src/a.rs", &function("first", "1")),
            ("src/b.rs", &function("second", "2")),
        ],
    );
    let steps = steps(&root, "extract_window");
    let (built, said) = cargo_check(&root);
    let _ = fs::remove_dir_all(&root);
    let helper_file = text(&steps[0]["extracted"][0], "file").to_owned();
    let caller = if helper_file == "src/a.rs" {
        "src/b.rs"
    } else {
        "src/a.rs"
    };
    explained(&steps, caller);
    assert!(built, "{said}");
}
