//! `move_symbol` and the ES-module import cycles a move creates, through the public entry point.
//!
//! The fixtures are the shapes that applied cleanly and then crashed at load with a TDZ
//! `ReferenceError`: the destination imports a binding of the old file back, and one module of
//! the new cycle reads a binding of another while it loads — a top-level call of the moved
//! function, a class's `extends`, a `const` read through a re-export barrel. Each is refused
//! before anything is written. A cycle no module reads at load time is planned, and the program
//! still runs after the apply.

use crate::operations::RefactorSession;
use crate::test_support::{fixture_repository, remove_fixture_path};
use blazingly_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"type\":\"module\"}\n",
);

/// A fixture repository, removed when the test ends.
struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        remove_fixture_path(&self.root);
    }
}

fn fixture(name: &str, files: &[(&str, &str)]) -> Fixture {
    let mut all = files.to_vec();
    all.push(PACKAGE);
    Fixture {
        root: fixture_repository(&format!("move-cycle-{name}"), &all),
    }
}

/// The same files with CRLF line endings.
fn crlf(files: &[(&'static str, &'static str)]) -> Vec<(&'static str, String)> {
    files
        .iter()
        .map(|(path, text)| (*path, text.replace('\n', "\r\n")))
        .collect()
}

fn text<'v>(value: &'v Value, key: &str) -> &'v str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Plans the move of `name` out of `file` and returns the answer and the state it ran on.
fn plan(root: &Path, file: &str, name: &str, to: &str) -> (Value, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind != weavatrix_rust::NodeKind::File
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
                && node.label.trim_end_matches("()") == name
        })
        .map(|node| node.id.as_str().to_owned())
        .unwrap_or_default();
    assert!(!id.is_empty(), "{name} is indexed in {file}");
    let answer = RefactorSession::read_only()
        .call(&state, "move_symbol", &json!({"symbol": id, "to_file": to}))
        .expect("declared tool");
    (answer, state)
}

/// Previews and applies a plan; the preview and apply answers.
fn apply(state: &RepositoryState, answer: &Value) -> (Value, Value) {
    let plan = answer.get("plan").cloned().expect("a plan");
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    let token = text(&preview, "confirmToken").to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
    (preview, applied)
}

/// `node <entry>` in the fixture: its output, or `None` when node is not installed.
fn node(root: &Path, entry: &str) -> Option<Result<String, String>> {
    let output = Command::new("node")
        .arg(entry)
        .current_dir(root)
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Some(if output.status.success() {
        Ok(stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    })
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap_or_default()
}

/// Asserts the move is refused for a load-time read across the cycle it creates, naming the
/// cycle and the binding, and that nothing was planned.
fn assert_blocked_for(answer: &Value, reads: &str, files: &[&str]) {
    assert_eq!(text(answer, "status"), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let reason = text(answer, "reason");
    assert!(
        reason.contains("import cycle") && reason.contains("TDZ"),
        "{reason}"
    );
    for file in files {
        assert!(reason.contains(file), "{file} is named: {reason}");
    }
    let details = answer
        .get("details")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        details.iter().any(|detail| text(detail, "reads") == reads
            && detail
                .get("cycle")
                .and_then(Value::as_array)
                .is_some_and(|cycle| cycle.len() >= 3)),
        "{reads} is named with its cycle: {details:?}"
    );
}

const VALUE_CYCLE: [(&str, &str); 3] = [
    (
        "src/a.mjs",
        "import { SCALE } from './b.mjs';\n\nexport const BASE = 1;\n\nexport function f() {\n  return BASE + SCALE;\n}\n\nexport const DERIVED = f() * 2;\n",
    ),
    (
        "src/b.mjs",
        "export const SCALE = 10;\n\nexport function other() {\n  return 0;\n}\n",
    ),
    (
        "src/main.mjs",
        "import { other } from './b.mjs';\nimport { DERIVED } from './a.mjs';\nconsole.log(other(), DERIVED);\n",
    ),
];

#[test]
fn a_cycle_whose_module_calls_the_moved_function_while_loading_is_blocked() {
    let repository = fixture("value", &VALUE_CYCLE);
    let root = &repository.root;
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("0 22".to_owned()));
    }
    let (answer, _) = plan(root, "src/a.mjs", "f", "src/b.mjs");
    assert_blocked_for(&answer, "f", &["src/a.mjs", "src/b.mjs"]);
    assert_eq!(
        read(root, "src/a.mjs"),
        VALUE_CYCLE[0].1,
        "nothing is written"
    );
}

#[test]
fn the_crlf_variant_is_blocked_the_same() {
    let files = crlf(&VALUE_CYCLE);
    let borrowed = files
        .iter()
        .map(|(path, text)| (*path, text.as_str()))
        .collect::<Vec<_>>();
    let repository = fixture("value-crlf", &borrowed);
    let (answer, _) = plan(&repository.root, "src/a.mjs", "f", "src/b.mjs");
    assert_blocked_for(&answer, "f", &["src/a.mjs", "src/b.mjs"]);
}

#[test]
fn a_function_back_edge_does_not_make_a_load_time_call_safe() {
    let repository = fixture(
        "function-edge",
        &[
            (
                "src/a.mjs",
                "import { SCALE } from './b.mjs';\n\nexport function base() {\n  return 1;\n}\n\nexport function f() {\n  return base() + SCALE;\n}\n\nexport const DERIVED = f() * 2;\n",
            ),
            VALUE_CYCLE[1],
            VALUE_CYCLE[2],
        ],
    );
    let (answer, _) = plan(&repository.root, "src/a.mjs", "f", "src/b.mjs");
    assert_blocked_for(&answer, "f", &["src/a.mjs", "src/b.mjs"]);
}

#[test]
fn a_class_back_edge_read_at_load_time_is_blocked() {
    let repository = fixture(
        "class-edge",
        &[
            (
                "src/a.mjs",
                "import { SCALE } from './b.mjs';\n\nexport class Base {\n  get v() { return 1; }\n}\n\nexport function f() {\n  return new Base().v + SCALE;\n}\n\nexport const DERIVED = f() * 2;\n",
            ),
            VALUE_CYCLE[1],
            VALUE_CYCLE[2],
        ],
    );
    let (answer, _) = plan(&repository.root, "src/a.mjs", "f", "src/b.mjs");
    assert_blocked_for(&answer, "f", &["src/a.mjs", "src/b.mjs"]);
}

#[test]
fn a_moved_class_that_extends_a_binding_of_its_old_file_is_blocked() {
    // b.ts would read `Base` from a.ts in its `extends` clause, and a.ts constructs the moved
    // class at load time: either module loading first breaks.
    let a = "import { helper } from './b.ts';\n\nexport class Base {\n  get v(): number {\n    return 1;\n  }\n}\n\nexport class Derived extends Base {\n  get w(): number {\n    return this.v + helper();\n  }\n}\n\nexport const d = new Derived();\n";
    let repository = fixture(
        "ts-extends",
        &[
            ("src/a.ts", a),
            (
                "src/b.ts",
                "export function helper(): number {\n  return 2;\n}\n",
            ),
            (
                "src/main.ts",
                "import { helper } from './b.ts';\nimport { d } from './a.ts';\nconsole.log(helper(), d.w);\n",
            ),
        ],
    );
    let (answer, _) = plan(&repository.root, "src/a.ts", "Derived", "src/b.ts");
    assert_blocked_for(&answer, "Base", &["src/a.ts", "src/b.ts"]);
}

#[test]
fn a_cycle_lengthened_through_a_reexport_barrel_is_blocked() {
    // a.mjs reads SCALE through the barrel at load time; moving `g` makes b.mjs import a.mjs, so
    // a -> index -> b -> a, and with b loaded first a reads SCALE before b initialized it.
    let repository = fixture(
        "barrel",
        &[
            (
                "src/a.mjs",
                "import { SCALE } from './index.mjs';\n\nexport const BASE = 1;\n\nexport function g() {\n  return BASE + 1;\n}\n\nexport const X = SCALE * 2;\n",
            ),
            ("src/index.mjs", "export { SCALE } from './b.mjs';\n"),
            ("src/b.mjs", "export const SCALE = 10;\n"),
            (
                "src/main.mjs",
                "import { SCALE } from './b.mjs';\nimport { X, g } from './a.mjs';\nconsole.log(SCALE, X, g());\n",
            ),
        ],
    );
    let root = &repository.root;
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("10 20 2".to_owned()));
    }
    let (answer, _) = plan(root, "src/a.mjs", "g", "src/b.mjs");
    assert_blocked_for(
        &answer,
        "SCALE",
        &["src/a.mjs", "src/index.mjs", "src/b.mjs"],
    );
}

/// Asserts that the verdict, the completeness label and `next` say the same thing: a cycle the
/// verdict names is `PARTIAL`, listed, warned about and named by `next`; without one, the label
/// follows the uncertain references alone.
fn assert_agrees(answer: &Value) {
    let verdict = text(answer, "verdict");
    let completeness = text(answer, "completeness");
    let next = text(answer, "next");
    let uncertain = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let warnings = format!("{:?}", answer.get("warnings"));
    assert!(
        matches!(verdict, "WOULD_VIOLATE" | "FEASIBLE"),
        "{answer:?}"
    );
    assert_eq!(
        answer
            .get("plan")
            .and_then(|plan| plan.get("completeness"))
            .and_then(Value::as_str),
        Some(completeness),
        "the plan carries the answer's label"
    );
    if verdict == "WOULD_VIOLATE" {
        assert_eq!(completeness, "PARTIAL", "{answer:?}");
        assert!(
            next.starts_with("the plan is PARTIAL") && next.contains("import cycle"),
            "{next}"
        );
        assert!(
            uncertain
                .iter()
                .any(|entry| text(entry, "kind") == "IMPORT_CYCLE"),
            "{uncertain:?}"
        );
        assert!(warnings.contains("IMPORT_CYCLE: "), "{warnings}");
    } else {
        assert_eq!(
            completeness == "COMPLETE",
            uncertain.is_empty(),
            "{answer:?}"
        );
        assert!(!next.contains("import cycle"), "{next}");
        assert_eq!(
            next.contains("accounted for"),
            completeness == "COMPLETE",
            "{next}"
        );
        assert!(!warnings.contains("IMPORT_CYCLE"), "{warnings}");
    }
}

const LAZY_CYCLE: [(&str, &str); 3] = [
    (
        "src/a.mjs",
        "import { SCALE } from './b.mjs';\n\nexport const BASE = 1;\n\nexport function f() {\n  return BASE + SCALE;\n}\n\nexport function g() {\n  return f() * 2;\n}\n",
    ),
    VALUE_CYCLE[1],
    (
        "src/main.mjs",
        "import { other } from './b.mjs';\nimport { g } from './a.mjs';\nconsole.log(other(), g());\n",
    ),
];

#[test]
fn a_cycle_no_module_reads_at_load_time_is_partial_names_the_cycle_and_still_runs() {
    let repository = fixture("lazy", &LAZY_CYCLE);
    let root = &repository.root;
    let (answer, state) = plan(root, "src/a.mjs", "f", "src/b.mjs");
    assert_eq!(text(&answer, "status"), "EVALUATED", "{answer:?}");
    assert_eq!(text(&answer, "verdict"), "WOULD_VIOLATE", "{answer:?}");
    assert_agrees(&answer);
    assert!(
        text(&answer, "next").contains("src/a.mjs -> src/b.mjs -> src/a.mjs"),
        "{answer:?}"
    );
    let cycles = answer.get("cycles").cloned().unwrap_or_default();
    assert_eq!(
        cycles.get("paths"),
        Some(&json!([["src/a.mjs", "src/b.mjs", "src/a.mjs"]])),
        "{cycles:?}"
    );
    let dependencies = answer
        .get("blastRadius")
        .and_then(|radius| radius.get("newDependencies"))
        .cloned()
        .unwrap_or_default();
    assert!(
        format!("{dependencies:?}").contains("src/b.mjs")
            && format!("{dependencies:?}").contains("src/a.mjs"),
        "the new back edge is a new dependency: {dependencies:?}"
    );
    // The plan carries the label and the warning to the applier, which repeats them.
    let (preview, applied) = apply(&state, &answer);
    for step in [&preview, &applied] {
        assert_eq!(text(step, "completeness"), "PARTIAL", "{step:?}");
        assert!(
            format!("{:?}", step.get("warnings")).contains("IMPORT_CYCLE: src/a.mjs"),
            "{step:?}"
        );
    }
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("0 22".to_owned()));
    }
}

#[test]
fn the_crlf_variant_of_a_lazy_cycle_is_partial_too() {
    let files = crlf(&LAZY_CYCLE);
    let borrowed = files
        .iter()
        .map(|(path, text)| (*path, text.as_str()))
        .collect::<Vec<_>>();
    let repository = fixture("lazy-crlf", &borrowed);
    let root = &repository.root;
    let (answer, state) = plan(root, "src/a.mjs", "f", "src/b.mjs");
    assert_eq!(text(&answer, "verdict"), "WOULD_VIOLATE", "{answer:?}");
    assert_agrees(&answer);
    apply(&state, &answer);
    assert!(!read(root, "src/b.mjs").replace("\r\n", "").contains('\n'));
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("0 22".to_owned()));
    }
}

#[test]
fn a_typescript_nodenext_cycle_of_functions_is_partial() {
    let repository = fixture(
        "ts-nodenext",
        &[
            (
                "src/a.ts",
                "import { other } from './b.js';\n\nexport function g(): number {\n  return 1;\n}\n\nexport function f(): number {\n  return g() + other();\n}\n\nexport function h(): number {\n  return f();\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
            (
                "src/main.ts",
                "import { h } from './a.js';\nconsole.log(h());\n",
            ),
        ],
    );
    let (answer, _) = plan(&repository.root, "src/a.ts", "f", "src/b.ts");
    assert_eq!(text(&answer, "verdict"), "WOULD_VIOLATE", "{answer:?}");
    assert_agrees(&answer);
    assert!(
        text(&answer, "next").contains("src/a.ts -> src/b.ts -> src/a.ts"),
        "{answer:?}"
    );
}

#[test]
fn a_lazy_cycle_through_an_aliased_reexport_is_partial_and_runs() {
    // a.mjs reads the barrel's alias only in an arrow nested in a function body: deferred, so
    // the cycle a -> index -> b -> a the move creates is planned, named, and runs.
    let repository = fixture(
        "barrel-lazy",
        &[
            (
                "src/a.mjs",
                "import { S } from './index.mjs';\n\nexport const BASE = 1;\n\nexport function g() {\n  return BASE + 1;\n}\n\nexport function scaled() {\n  const twice = () => S * 2;\n  return twice();\n}\n",
            ),
            ("src/index.mjs", "export { SCALE as S } from './b.mjs';\n"),
            ("src/b.mjs", "export const SCALE = 10;\n"),
            (
                "src/main.mjs",
                "import { SCALE } from './b.mjs';\nimport { g, scaled } from './a.mjs';\nconsole.log(SCALE, g(), scaled());\n",
            ),
        ],
    );
    let root = &repository.root;
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("10 2 20".to_owned()));
    }
    let (answer, state) = plan(root, "src/a.mjs", "g", "src/b.mjs");
    assert_eq!(text(&answer, "verdict"), "WOULD_VIOLATE", "{answer:?}");
    assert_agrees(&answer);
    let paths = format!("{:?}", answer.get("cycles").and_then(|c| c.get("paths")));
    assert!(paths.contains("src/index.mjs"), "{paths}");
    apply(&state, &answer);
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("10 2 20".to_owned()));
    }
}

#[test]
fn a_dynamic_import_back_edge_is_no_cycle() {
    let repository = fixture(
        "dynamic",
        &[
            (
                "src/a.mjs",
                "export const BASE = 1;\n\nexport function f() {\n  return BASE + 1;\n}\n\nexport async function later() {\n  const b = await import('./b.mjs');\n  return b.other();\n}\n",
            ),
            VALUE_CYCLE[1],
            (
                "src/main.mjs",
                "import { f, later } from './a.mjs';\nconsole.log(f(), await later());\n",
            ),
        ],
    );
    let root = &repository.root;
    let (answer, state) = plan(root, "src/a.mjs", "f", "src/b.mjs");
    assert_eq!(text(&answer, "status"), "EVALUATED", "{answer:?}");
    assert_eq!(text(&answer, "verdict"), "FEASIBLE", "{answer:?}");
    assert_eq!(
        answer
            .get("cycles")
            .and_then(|cycles| cycles.get("introduced"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert_agrees(&answer);
    apply(&state, &answer);
    if let Some(run) = node(root, "src/main.mjs") {
        assert_eq!(run, Ok("2 0".to_owned()));
    }
}

#[test]
fn a_type_only_back_edge_is_no_cycle() {
    let repository = fixture(
        "type-edge",
        &[
            (
                "src/a.ts",
                "import { SCALE } from './b.ts';\n\nexport interface Opts {\n  n: number;\n}\n\nexport function f(opts: Opts): number {\n  return opts.n + SCALE;\n}\n\nexport const DERIVED: number = SCALE * 2;\n",
            ),
            (
                "src/b.ts",
                "import type { Opts } from './a.ts';\n\nexport const SCALE = 10;\n\nexport function other(opts: Opts): number {\n  return opts.n;\n}\n",
            ),
            (
                "src/main.ts",
                "import { other } from './b.ts';\nimport { DERIVED } from './a.ts';\nconsole.log(other({ n: 0 }), DERIVED);\n",
            ),
        ],
    );
    let (answer, _) = plan(&repository.root, "src/a.ts", "DERIVED", "src/b.ts");
    // b.ts takes only a type from a.ts, which no compiler keeps: moving the constant that reads
    // SCALE into b.ts creates no runtime cycle.
    assert_eq!(text(&answer, "status"), "EVALUATED", "{answer:?}");
    assert_eq!(text(&answer, "verdict"), "FEASIBLE", "{answer:?}");
    assert_agrees(&answer);
}
