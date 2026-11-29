//! `change_signature` on a real tree.
//!
//! Removing a parameter is the dangerous half: the declaration and every call have to change
//! together, and a call left holding an extra argument is a bug the compiler may not catch in
//! JavaScript. So the round trip here reads both files back, not just the declaration.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const FILES: [(&str, &str); 3] = [
    (
        "src/core.js",
        // `beta` is unused: removing a parameter the body reads is BLOCKED, not planned.
        "export function compute(alpha, beta) {\n  return alpha * 2;\n}\n",
    ),
    (
        "src/caller.js",
        "import { compute } from './core.js';\n\nexport function run() {\n  return compute(1, 2);\n}\n",
    ),
    (
        "src/spread.js",
        "import { compute } from './core.js';\n\nexport function relay(args) {\n  return compute(...args);\n}\n",
    ),
];

fn repository(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-signature-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in FILES {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(
        root.join("package.json"),
        "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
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

fn declared(state: &RepositoryState, name: &str) -> Option<String> {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.js")
        })
        .map(|node| node.id.as_str().to_owned())
}

fn call(root: &std::path::Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "change_signature", arguments)
        .expect("declared tool")
}

/// The fixture's declaration has to be in the graph, or every test below skips silently.
#[test]
fn the_fixture_symbol_is_actually_in_the_graph() {
    let root = repository("fixture");
    let engine = Weavatrix::open(&root).expect("opens");
    assert!(
        declared(engine.state(), "compute").is_some(),
        "compute is missing from the graph, so the tests here would pass without exercising it"
    );
}

#[test]
fn a_missing_operation_is_invalid_args() {
    let root = repository("args");
    assert_eq!(
        status(&call(&root, &json!({"symbol": "compute"}))),
        "INVALID_ARGS"
    );
}

#[test]
fn an_unknown_operation_kind_is_invalid_args() {
    let root = repository("kind");
    let answer = call(
        &root,
        &json!({"symbol": "compute", "operation": {"kind": "reorder"}}),
    );
    assert_eq!(status(&answer), "INVALID_ARGS");
}

#[test]
fn an_index_past_the_last_parameter_is_no_change() {
    let root = repository("range");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = declared(engine.state(), "compute") else {
        return;
    };
    let answer = call(
        &root,
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 7}}),
    );
    assert_eq!(status(&answer), "NO_CHANGE", "{answer:?}");
}

#[test]
fn adding_a_parameter_with_a_default_touches_only_the_declaration() {
    let root = repository("add-default");
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let Some(id) = declared(&state, "compute") else {
        return;
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "change_signature",
            &json!({
                "symbol": id,
                "operation": {"kind": "add_parameter", "name": "gamma", "default": "0"},
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    // A defaulted parameter leaves every existing call correct, except one that spreads an
    // array: an element past the old parameter count would now bind to the new one.
    let kinds = planned
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertainReferences")
        .iter()
        .filter_map(|entry| entry.get("kind").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert_eq!(kinds, ["SPREAD_ARGUMENT"], "{planned:?}");
    let after = apply(&session, &state, &root, &planned, "src/core.js");
    assert!(
        after.starts_with("export function compute(alpha, beta, gamma = 0) {"),
        "got {after:?}"
    );
}

#[test]
fn adding_a_parameter_without_a_default_reports_every_call_site() {
    let root = repository("add-bare");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = declared(engine.state(), "compute") else {
        return;
    };
    let answer = call(
        &root,
        &json!({"symbol": id, "operation": {"kind": "add_parameter", "name": "gamma"}}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let kinds = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertainReferences")
        .iter()
        .filter_map(|entry| entry.get("kind").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(
        kinds.contains(&"VALUE_REQUIRED"),
        "the value to pass is a decision, and has to be handed back: {kinds:?}"
    );
}

#[test]
fn removing_a_parameter_edits_the_declaration_and_the_call() {
    let root = repository("remove");
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let Some(id) = declared(&state, "compute") else {
        return;
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "change_signature",
            &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(
        planned.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "the spreading call in src/spread.js cannot be rewritten by position, so it stays open \
         and the plan is PARTIAL: {planned:?}"
    );

    let core = apply(&session, &state, &root, &planned, "src/core.js");
    assert!(
        core.starts_with("export function compute(alpha) {"),
        "got {core:?}"
    );
    let caller = fs::read_to_string(root.join("src/caller.js")).expect("caller");
    assert!(
        caller.contains("compute(1)"),
        "the call has to lose its argument with the parameter, got {caller:?}"
    );
}

#[test]
fn a_call_that_spreads_is_reported_rather_than_edited() {
    let root = repository("spread");
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = declared(engine.state(), "compute") else {
        return;
    };
    let answer = call(
        &root,
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 1}}),
    );
    if status(&answer) != "PLANNED" {
        return;
    }
    let spread = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertainReferences")
        .iter()
        .any(|entry| entry.get("kind").and_then(Value::as_str) == Some("SPREAD_ARGUMENT"));
    let edited_spread = answer
        .get("callSites")
        .and_then(Value::as_array)
        .is_some_and(|sites| {
            sites
                .iter()
                .any(|site| site.get("file").and_then(Value::as_str) == Some("src/spread.js"))
        });
    assert!(
        spread && !edited_spread,
        "which argument sits at an index is unknowable behind a spread: {answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Regression fixtures for the P0 evaluation gaps. Each one names the gap it reproduces.
// ---------------------------------------------------------------------------------------------

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);
const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-sig-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

/// The id of the declaration named `label` in `file` (on `line` when given). A missing node fails
/// the test: a skip would hide the gap it exists to reproduce.
fn id_in(state: &RepositoryState, label: &str, file: &str, line: Option<u32>) -> String {
    let found = state.graph().nodes().iter().find(|node| {
        node.label.trim_end_matches("()") == label
            && node.span.as_ref().is_some_and(|span| {
                span.file == file && line.is_none_or(|line| span.start.line == line)
            })
    });
    let Some(node) = found else {
        let seen = state
            .graph()
            .nodes()
            .iter()
            .map(|node| format!("{:?} {} {:?}", node.kind, node.label, node.span))
            .collect::<Vec<_>>();
        panic!("{label} in {file} is missing from the graph: {seen:?}");
    };
    node.id.as_str().to_owned()
}

/// Plans `operation` on the symbol and returns the session, state and answer.
fn plan(
    root: &std::path::Path,
    label: &str,
    file: &str,
    line: Option<u32>,
    operation: &Value,
) -> (RefactorSession, RepositoryState, Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = id_in(&state, label, file, line);
    let session = RefactorSession::new(true);
    let answer = session
        .call(
            &state,
            "change_signature",
            &json!({"symbol": id, "operation": operation}),
        )
        .expect("declared tool");
    (session, state, answer)
}

/// The 1-based lines of `file` listed as uncertain.
fn uncertain_lines(answer: &Value, file: &str) -> Vec<u64> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| entry.get("file").and_then(Value::as_str) == Some(file))
                .filter_map(|entry| entry.get("line").and_then(Value::as_u64))
                .collect()
        })
        .unwrap_or_default()
}

/// The lines of `file` (1-based) the plan edits.
fn edited_lines(answer: &Value, file: &str) -> Vec<u64> {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("path").and_then(Value::as_str) == Some(file))
        .filter_map(|entry| entry.get("edits").and_then(Value::as_array))
        .flatten()
        .filter_map(|edit| edit.get("startLine").and_then(Value::as_u64))
        .collect()
}

/// Applies the planned edits and returns each named file as it ends up on disk.
fn apply_all(
    session: &RefactorSession,
    state: &RepositoryState,
    root: &std::path::Path,
    planned: &Value,
    files: &[&str],
) -> Vec<String> {
    let first = files.first().copied().unwrap_or_default();
    let _ = apply(session, state, root, planned, first);
    files
        .iter()
        .map(|file| fs::read_to_string(root.join(file)).expect("file"))
        .collect()
}

const FORMAT_MJS: &str =
    "// change_signature fixture: formatRow(name, legacy, width); legacy is unused.
export function formatRow(name, legacy, width) {
  return String(name).padEnd(width, '.')
}

export const helpers = {
  join(parts, legacy, glue) {
    return parts.join(glue)
  },
}
";

const USE_FORMAT_MJS: &str = "import { formatRow, helpers } from './format.mjs'
import * as fmt from './format.mjs'
import { formatRow as fr } from './format.mjs'

const spreadArgs = ['s', 0, 4]
export const direct = formatRow('a', 0, 4)
export const spread = formatRow(...spreadArgs)
export const viaNamespace = fmt.formatRow('b', 0, 4)
export const viaAlias = fr('c', 0, 4)
export const asValue = ['d', 'e'].map(formatRow)
export const viaCall = formatRow.call(null, 'f', 0, 4)
export const viaApply = formatRow.apply(null, spreadArgs)
export const optional = formatRow?.('g', 0, 4)
export const nested = formatRow(formatRow('h', 0, 2), 0, 4)
export const multiLine = formatRow(
  'i, j', // a comment, with a comma
  0,
  4,
)
export const inTemplate = `[${formatRow('k', 0, 4)}]`
const local = formatRow
export const viaLocal = local('l', 0, 4)
export const joined = helpers.join(['m', 'n'], 0, '+')
";

const PATHS_MJS: &str = "import { join } from 'node:path'
import { helpers } from './format.mjs'

export const joined = helpers.join(['m', 'n'], 0, '+')
export const p = join('a', 'b', 'c')
export function wrap(dir) {
  return join(dir, 'x', 'y') + helpers.join([], 0, '')
}
";

/// Gap: call sites matched by name only. A `join` imported from `node:path` is not the
/// `helpers.join` method, and the graph's "import of the defining module" edge that says so is
/// a name match, not proof.
#[test]
fn a_same_named_call_on_another_module_is_never_rewritten() {
    let root = fixture(
        "join",
        &[
            PACKAGE,
            ("scripts/cs/format.mjs", FORMAT_MJS),
            ("scripts/cs/paths.mjs", PATHS_MJS),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "join",
        "scripts/cs/format.mjs",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let uncertain = uncertain_lines(&planned, "scripts/cs/paths.mjs");
    assert!(
        uncertain.contains(&5) && uncertain.contains(&7),
        "the node:path calls are name matches and must be listed: {planned:?}"
    );
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/cs/format.mjs", "scripts/cs/paths.mjs"],
    );
    assert!(after[0].contains("  join(parts, glue) {"), "{}", after[0]);
    assert!(
        after[0].contains("return parts.join(glue)"),
        "Array.prototype.join is not the method: {}",
        after[0]
    );
    assert!(
        after[1].contains("export const p = join('a', 'b', 'c')"),
        "node:path join must keep its arguments: {}",
        after[1]
    );
    assert!(
        after[1].contains("return join(dir, 'x', 'y') + helpers.join([], '')"),
        "{}",
        after[1]
    );
    assert!(
        after[1].contains("helpers.join(['m', 'n'], '+')"),
        "the receiver names the owning object, so this call is proven: {}",
        after[1]
    );
}

const GRID_TS: &str =
    "// change_signature fixture: Grid.fill(value, legacy, count); legacy is unused.
// Its name collides with the built-in Array.prototype.fill(value, start, end).
export class Grid {
  fill(value: number, legacy: number, count: number): number[] {
    return new Array(count).fill(value)
  }
  reset(size: number): number[] {
    return this.fill(0, 0, size)
  }
}
";

const USE_GRID_TS: &str = "import { Grid } from './grid.ts'

const grid = new Grid()
export const g1 = grid.fill(7, 0, 3).join(',')
export const g2 = new Grid().reset(2).join(',')
// Built-in Array.prototype.fill(value, start, end): must NOT change.
export const arr = new Array(5).fill(1, 0, 2).join('')
export const buf = Array.from({ length: 4 }, () => 0).fill(9, 1, 3).join('')
";

/// Gap: `new Array(5).fill(1, 0, 2)` was rewritten as a call of `Grid.fill`.
#[test]
fn a_builtin_method_of_the_same_name_keeps_its_arguments() {
    let root = fixture(
        "grid",
        &[
            PACKAGE,
            ("scripts/cs/grid.ts", GRID_TS),
            ("scripts/cs/use-grid.ts", USE_GRID_TS),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "fill",
        "scripts/cs/grid.ts",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let uncertain = uncertain_lines(&planned, "scripts/cs/use-grid.ts");
    assert!(
        uncertain.contains(&7) && uncertain.contains(&8),
        "{planned:?}"
    );
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/cs/grid.ts", "scripts/cs/use-grid.ts"],
    );
    assert!(
        after[0].contains("fill(value: number, count: number): number[] {"),
        "{}",
        after[0]
    );
    assert!(
        after[0].contains("return new Array(count).fill(value)"),
        "{}",
        after[0]
    );
    assert!(
        after[0].contains("return this.fill(0, size)"),
        "{}",
        after[0]
    );
    assert!(after[1].contains("grid.fill(7, 3)"), "{}", after[1]);
    assert!(
        after[1].contains("new Array(5).fill(1, 0, 2)"),
        "the built-in fill must keep its arguments: {}",
        after[1]
    );
    assert!(after[1].contains(".fill(9, 1, 3)"), "{}", after[1]);
}

const SIGFX_RS: &str = "use std::collections::HashMap;

pub struct AccFx {
    pub n: u32,
}

impl AccFx {
    pub fn bump_fx(&mut self, legacy: u32, step: u32) -> u32 {
        self.n += step;
        self.n
    }

    pub fn insert(&mut self, key: u32, legacy: u32) {
        self.n = key;
    }
}

pub fn use_fx() -> u32 {
    let mut acc = AccFx { n: 0 };
    let mut map: HashMap<u32, u32> = HashMap::new();
    map.insert(1, 2);
    acc.insert(5, 6);
    let x = acc.bump_fx(0, 2);
    let y = AccFx::bump_fx(&mut acc, 0, 3);
    x + y
}
";

fn rust_methods(name: &str) -> PathBuf {
    fixture(
        name,
        &[
            CARGO,
            ("src/lib.rs", "pub mod sigfx;\n"),
            ("src/sigfx.rs", SIGFX_RS),
        ],
    )
}

/// Missed gap: method-call syntax passes `self` as the receiver, UFCS passes it as the first
/// argument. Index 1 is `legacy` in both, and only `legacy` may go.
#[test]
fn a_rust_method_call_accounts_for_self() {
    let root = rust_methods("rust-self");
    let (session, state, planned) = plan(
        &root,
        "bump_fx",
        "src/sigfx.rs",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(&session, &state, &root, &planned, &["src/sigfx.rs"]);
    assert!(
        after[0].contains("pub fn bump_fx(&mut self, step: u32) -> u32 {"),
        "{}",
        after[0]
    );
    assert!(
        after[0].contains("let x = acc.bump_fx(2);"),
        "method syntax: self is the receiver, so `0` (legacy) goes: {}",
        after[0]
    );
    assert!(
        after[0].contains("let y = AccFx::bump_fx(&mut acc, 3);"),
        "UFCS: self is the first argument: {}",
        after[0]
    );
}

/// Gap: `HashMap::insert` calls were rewritten as calls of a project method named `insert`.
#[test]
fn a_rust_method_is_rewritten_only_where_the_receiver_is_proven() {
    let root = rust_methods("rust-receiver");
    let (session, state, planned) = plan(
        &root,
        "insert",
        "src/sigfx.rs",
        None,
        &json!({"kind": "remove_parameter", "index": 2}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert!(
        uncertain_lines(&planned, "src/sigfx.rs").contains(&21),
        "map.insert has an unproven receiver: {planned:?}"
    );
    let after = apply_all(&session, &state, &root, &planned, &["src/sigfx.rs"]);
    assert!(
        after[0].contains("pub fn insert(&mut self, key: u32) {"),
        "{}",
        after[0]
    );
    assert!(after[0].contains("map.insert(1, 2);"), "{}", after[0]);
    assert!(after[0].contains("acc.insert(5);"), "{}", after[0]);
}

const PYFMT_PY: &str = "# change_signature fixture: pad(text, legacy, width); legacy is unused.
def pad(text, legacy, width):
    return str(text).ljust(width, \".\")


class Box:
    def paint(self, legacy, width):
        return \"#\" * width

    def twice(self, width):
        return self.paint(0, width) + self.paint(1, width)
";

const USE_PYFMT_PY: &str = "from pyfmt import pad, Box
from pyfmt import pad as p

ARGS = (\"s\", 0, 4)
direct = pad(\"a\", 0, 4)
keyword = pad(\"b\", legacy=0, width=4)
reordered = pad(text=\"c\", width=4, legacy=0)
spread = pad(*ARGS)
aliased = p(\"d\", 0, 4)
painted = Box().paint(0, 3)
dynamic = getattr(__import__(\"pyfmt\"), \"pad\")(\"e\", 0, 4)
";

fn python_fixture(name: &str) -> PathBuf {
    fixture(
        name,
        &[("pyfmt.py", PYFMT_PY), ("use_pyfmt.py", USE_PYFMT_PY)],
    )
}

/// Gap: keyword arguments were removed by position, so `width=4` went instead of `legacy=0`.
#[test]
fn python_keyword_arguments_are_removed_by_name() {
    let root = python_fixture("pad");
    let (session, state, planned) = plan(
        &root,
        "pad",
        "pyfmt.py",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert!(
        uncertain_lines(&planned, "use_pyfmt.py").contains(&8),
        "a starred call hides which argument is legacy: {planned:?}"
    );
    assert!(
        uncertain_lines(&planned, "use_pyfmt.py").contains(&11),
        "a getattr lookup calls pad without spelling a call: {planned:?}"
    );
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pyfmt.py", "use_pyfmt.py"],
    );
    assert!(after[0].contains("def pad(text, width):"), "{}", after[0]);
    let calls = &after[1];
    assert!(calls.contains("direct = pad(\"a\", 4)"), "{calls}");
    assert!(calls.contains("keyword = pad(\"b\", width=4)"), "{calls}");
    assert!(
        calls.contains("reordered = pad(text=\"c\", width=4)"),
        "{calls}"
    );
    assert!(calls.contains("spread = pad(*ARGS)"), "{calls}");
    assert!(calls.contains("aliased = p(\"d\", 4)"), "{calls}");
    assert!(calls.contains("\"pad\")(\"e\", 0, 4)"), "{calls}");
}

/// A trait method's signature is fixed by the trait: changing one implementation alone breaks
/// the build, so it is refused rather than planned.
#[test]
fn a_rust_trait_method_is_not_supported() {
    let root = fixture(
        "rust-trait",
        &[
            CARGO,
            ("src/lib.rs", "pub mod unit;\n"),
            (
                "src/unit.rs",
                "pub trait Scale {\n    fn scale(&self, legacy: u32, by: u32) -> u32;\n}\n\npub struct Unit;\n\nimpl Scale for Unit {\n    fn scale(&self, legacy: u32, by: u32) -> u32 {\n        by\n    }\n}\n\npub fn run() -> u32 {\n    Unit.scale(0, 2)\n}\n",
            ),
        ],
    );
    let (_, _, answer) = plan(
        &root,
        "scale",
        "src/unit.rs",
        Some(8),
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&answer), "NOT_SUPPORTED", "{answer:?}");
    assert!(
        answer
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| reason.contains("trait implementation")),
        "{answer:?}"
    );
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

/// Gap: `Box().paint(0, 3)` dropped `3`, because the declaration counted `self` and the call
/// did not.
#[test]
fn a_python_method_call_drops_the_argument_after_self() {
    let root = python_fixture("paint");
    let (session, state, planned) = plan(
        &root,
        "paint",
        "pyfmt.py",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pyfmt.py", "use_pyfmt.py"],
    );
    assert!(after[0].contains("def paint(self, width):"), "{}", after[0]);
    assert!(
        after[0].contains("return self.paint(width) + self.paint(width)"),
        "{}",
        after[0]
    );
    assert!(
        after[1].contains("painted = Box().paint(3)"),
        "{}",
        after[1]
    );
}

/// Gap: `.call`, `.apply`, `?.()`, a nested inner call, a local alias and a function passed as a
/// value were neither edited nor listed.
#[test]
fn every_call_form_is_either_rewritten_or_listed() {
    let root = fixture(
        "forms",
        &[
            PACKAGE,
            ("scripts/cs/format.mjs", FORMAT_MJS),
            ("scripts/cs/use-format.mjs", USE_FORMAT_MJS),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "formatRow",
        "scripts/cs/format.mjs",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let uncertain = uncertain_lines(&planned, "scripts/cs/use-format.mjs");
    let edited = edited_lines(&planned, "scripts/cs/use-format.mjs");
    for line in [7, 10, 11, 12, 21] {
        assert!(
            uncertain.contains(&line),
            "line {line} must be listed: {planned:?}"
        );
    }
    assert!(
        uncertain.contains(&13) || edited.contains(&13),
        "the optional call must be edited or listed: {planned:?}"
    );
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/cs/use-format.mjs"],
    );
    let calls = &after[0];
    assert!(calls.contains("direct = formatRow('a', 4)"), "{calls}");
    assert!(
        calls.contains("spread = formatRow(...spreadArgs)"),
        "{calls}"
    );
    assert!(calls.contains("fmt.formatRow('b', 4)"), "{calls}");
    assert!(calls.contains("viaAlias = fr('c', 4)"), "{calls}");
    assert!(
        calls.contains("nested = formatRow(formatRow('h', 2), 4)"),
        "both the outer and the inner call lose legacy: {calls}"
    );
    assert!(
        calls.contains("'i, j', // a comment, with a comma\n  4,\n)"),
        "{calls}"
    );
    assert!(calls.contains("`[${formatRow('k', 4)}]`"), "{calls}");
    assert!(
        calls.contains("viaCall = formatRow.call(null, 'f', 0, 4)"),
        "an indirect call is listed, never guessed at: {calls}"
    );
}

/// Gap: without a default, the `VALUE_REQUIRED` list skipped the same silent forms.
#[test]
fn adding_without_a_default_hands_back_every_call_form() {
    let root = fixture(
        "forms-add",
        &[
            PACKAGE,
            ("scripts/cs/format.mjs", FORMAT_MJS),
            ("scripts/cs/use-format.mjs", USE_FORMAT_MJS),
        ],
    );
    let (_, _, planned) = plan(
        &root,
        "formatRow",
        "scripts/cs/format.mjs",
        None,
        &json!({"kind": "add_parameter", "name": "fill"}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let uncertain = uncertain_lines(&planned, "scripts/cs/use-format.mjs");
    for line in [6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 20, 21] {
        assert!(
            uncertain.contains(&line),
            "line {line} must be handed back: {planned:?}"
        );
    }
}

/// Gap: removing a parameter the body still reads planned a `ReferenceError` (JS) and E0425
/// (Rust) without a word.
#[test]
fn removing_a_parameter_the_body_still_reads_is_blocked() {
    let root = fixture(
        "still-used",
        &[
            PACKAGE,
            CARGO,
            (
                "scripts/audit.mjs",
                "export function audit(lines, arm) {\n  if (!arm) return lines\n  return lines.length\n}\n",
            ),
            (
                "scripts/run.mjs",
                "import { audit } from './audit.mjs'\nexport const r = audit([], 'x')\n",
            ),
            ("src/lib.rs", "pub mod resolve;\n"),
            (
                "src/resolve.rs",
                "pub fn candidate_count(graph: &str, query: &str) -> usize {\n    graph.len() + query.len()\n}\n\npub fn run() -> usize {\n    candidate_count(\"a\", \"b\")\n}\n",
            ),
        ],
    );
    for (label, file, line) in [
        ("audit", "scripts/audit.mjs", 2_u64),
        ("candidate_count", "src/resolve.rs", 2_u64),
    ] {
        let (_, _, answer) = plan(
            &root,
            label,
            file,
            None,
            &json!({"kind": "remove_parameter", "index": 1}),
        );
        assert_eq!(status(&answer), "BLOCKED", "{label}: {answer:?}");
        let text = format!("{answer:?}");
        assert!(
            text.contains("PARAMETER_STILL_USED") && text.contains(&format!("{line}")),
            "{label}: the refusal names the body line that reads it: {answer:?}"
        );
    }
}

/// Gap: languages this engine cannot rewrite safely were planned anyway.
#[test]
fn a_language_without_safe_call_surgery_is_not_supported() {
    let root = fixture(
        "go",
        &[
            ("go.mod", "module fixture\n\ngo 1.22\n"),
            (
                "main.go",
                "package main\n\nfunc add(a int, b int) int {\n\treturn a + b\n}\n\nfunc main() {\n\t_ = add(1, 2)\n}\n",
            ),
        ],
    );
    let (_, _, answer) = plan(
        &root,
        "add",
        "main.go",
        None,
        &json!({"kind": "add_parameter", "name": "c", "default": "0"}),
    );
    assert_eq!(status(&answer), "NOT_SUPPORTED", "{answer:?}");
}

/// Gap: Rust ignored `default` and invented the type of the new parameter.
#[test]
fn a_rust_parameter_needs_its_type_and_passes_the_default_at_each_call() {
    let root = fixture(
        "rust-add",
        &[
            CARGO,
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn used(value: u32) -> u32 {\n    value + 1\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::used;\n\npub fn run() -> u32 {\n    used(1)\n}\n",
            ),
        ],
    );
    let (_, _, untyped) = plan(
        &root,
        "used",
        "src/core.rs",
        None,
        &json!({"kind": "add_parameter", "name": "extra", "default": "0"}),
    );
    assert_eq!(status(&untyped), "INVALID_ARGS", "{untyped:?}");
    assert!(
        format!("{untyped:?}").contains("operation.type"),
        "{untyped:?}"
    );

    let (session, state, planned) = plan(
        &root,
        "used",
        "src/core.rs",
        None,
        &json!({"kind": "add_parameter", "name": "extra", "type": "u32", "default": "0"}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["src/core.rs", "src/caller.rs"],
    );
    assert!(
        after[0].contains("pub fn used(value: u32, extra: u32) -> u32 {"),
        "{}",
        after[0]
    );
    assert!(
        after[1].contains("used(1, 0)"),
        "Rust has no default parameters, so the default is what each call passes: {}",
        after[1]
    );
}

const TABLE_TS: &str = "export class Table {
  render(sep: string, legacy: number, indent: string): string {
    return indent + ['a', 'b'].join(sep)
  }
}

export class Chart {
  render(sep: string, legacy: number, indent: string): string {
    return indent + ['x', 'y'].join(sep)
  }
}
";

const USE_TABLE_TS: &str = "import { Table, Chart } from './table.ts'

const table = new Table()
const chart = new Chart()
export const t1 = table.render(',', 0, '  ')
export const c1 = chart.render(';', 0, '\\t')
export function draw(t: Table): string {
  return t.render('|', 0, '')
}
export const t2 = draw(table)
";

/// Gap: two methods named `render` gave a declaration-only plan that broke the callers.
#[test]
fn same_named_methods_are_told_apart_by_the_receiver_type() {
    let root = fixture(
        "table",
        &[
            PACKAGE,
            ("scripts/cs/table.ts", TABLE_TS),
            ("scripts/cs/use-table.ts", USE_TABLE_TS),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "render",
        "scripts/cs/table.ts",
        Some(2),
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/cs/table.ts", "scripts/cs/use-table.ts"],
    );
    assert!(
        after[0].contains("export class Table {\n  render(sep: string, indent: string): string {"),
        "{}",
        after[0]
    );
    assert!(
        after[0].contains(
            "export class Chart {\n  render(sep: string, legacy: number, indent: string)"
        ),
        "{}",
        after[0]
    );
    assert!(after[1].contains("table.render(',', '  ')"), "{}", after[1]);
    assert!(
        after[1].contains("chart.render(';', 0, '\\t')"),
        "{}",
        after[1]
    );
    assert!(after[1].contains("t.render('|', '')"), "{}", after[1]);
}

/// Missed gap: a function declared as a `const` arrow function was refused.
#[test]
fn a_const_arrow_function_signature_is_changed() {
    let root = fixture(
        "arrow",
        &[
            PACKAGE,
            (
                "scripts/cs/sig.ts",
                "export const arrow = (a: number, legacy: number, c: number): number => a + c\n",
            ),
            (
                "scripts/cs/use-sig.ts",
                "import { arrow } from './sig.ts'\n\nexport const r = arrow(1, 0, 2)\n",
            ),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "arrow",
        "scripts/cs/sig.ts",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/cs/sig.ts", "scripts/cs/use-sig.ts"],
    );
    assert!(
        after[0].contains("export const arrow = (a: number, c: number): number => a + c"),
        "{}",
        after[0]
    );
    assert!(after[1].contains("arrow(1, 2)"), "{}", after[1]);
}

/// A new parameter that shares a name the body already reads would capture it.
#[test]
fn adding_a_parameter_that_would_capture_a_name_is_a_conflict() {
    let root = fixture(
        "capture",
        &[
            PACKAGE,
            ("scripts/cs/format.mjs", FORMAT_MJS),
            ("scripts/cs/use-format.mjs", USE_FORMAT_MJS),
        ],
    );
    for added in ["width", "String"] {
        let (_, _, answer) = plan(
            &root,
            "formatRow",
            "scripts/cs/format.mjs",
            None,
            &json!({"kind": "add_parameter", "name": added, "default": "0"}),
        );
        assert_eq!(status(&answer), "CONFLICT", "{added}: {answer:?}");
    }
}

const MACRO_RS: &str = "pub fn scaled(value: u32, legacy: u32, factor: u32) -> u32 {
    value * factor
}

pub fn direct() -> u32 {
    scaled(1, 0, 2)
}

pub fn in_macro() -> String {
    format!(\"{}\", scaled(2, 0, 3))
}

pub fn as_value(values: &[u32]) -> Vec<u32> {
    values.iter().map(|value| apply_fn(scaled, *value)).collect()
}

fn apply_fn(callback: fn(u32, u32, u32) -> u32, value: u32) -> u32 {
    callback(value, 0, 1)
}

#[cfg(test)]
mod tests {
    #[test]
    fn checked() {
        assert_eq!(super::scaled(1, 0, 2), 2);
    }
}
";

/// Gap: calls the graph does not record (inside a macro's arguments, a function passed as a
/// value) were silent. They are listed, never edited, and the plan stays PARTIAL.
#[test]
fn rust_calls_the_graph_missed_are_listed_not_edited() {
    let root = fixture(
        "rust-macro",
        &[
            CARGO,
            ("src/lib.rs", "pub mod scale;\n"),
            ("src/scale.rs", MACRO_RS),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "scaled",
        "src/scale.rs",
        None,
        &json!({"kind": "remove_parameter", "index": 1}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(
        planned.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{planned:?}"
    );
    let uncertain = uncertain_lines(&planned, "src/scale.rs");
    let edited = edited_lines(&planned, "src/scale.rs");
    for line in [10_u64, 14, 25] {
        assert!(
            uncertain.contains(&line) || edited.contains(&line),
            "line {line} is a use of scaled and must be edited or listed: {planned:?}"
        );
    }
    assert!(
        uncertain.contains(&14),
        "a function passed as a value cannot be rewritten: {planned:?}"
    );
    let after = apply_all(&session, &state, &root, &planned, &["src/scale.rs"]);
    assert!(
        after[0].contains("pub fn scaled(value: u32, factor: u32) -> u32 {"),
        "{}",
        after[0]
    );
    assert!(after[0].contains("    scaled(1, 2)\n"), "{}", after[0]);
    assert!(
        after[0].contains("callback(value, 0, 1)"),
        "a call through a fn pointer parameter is another symbol: {}",
        after[0]
    );
}

/// Gap: a TypeScript class method declared after a class field was missing from the graph.
/// Whether or not the graph has it, the answer must never be a wrong plan: either the method
/// resolves and its call is rewritten, or the symbol is refused.
#[test]
fn a_method_declared_after_a_class_field_is_planned_or_refused() {
    let root = fixture(
        "class-field",
        &[
            PACKAGE,
            (
                "scripts/cs/gridB.ts",
                "export class GridB {\n  cells: number[] = []\n  fillB(value: number, legacy: number, count: number): number {\n    return value * count\n  }\n}\n",
            ),
            (
                "scripts/cs/use-gridB.ts",
                "import { GridB } from './gridB.ts'\n\nconst grid = new GridB()\nexport const g = grid.fillB(2, 0, 3)\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let answer = session
        .call(
            &state,
            "change_signature",
            &json!({"symbol": "fillB", "operation": {"kind": "remove_parameter", "index": 1}}),
        )
        .expect("declared tool");
    if status(&answer) != "PLANNED" {
        assert!(
            answer.get("plan").is_none(),
            "a refusal carries no plan: {answer:?}"
        );
        return;
    }
    let after = apply_all(
        &session,
        &state,
        &root,
        &answer,
        &["scripts/cs/gridB.ts", "scripts/cs/use-gridB.ts"],
    );
    assert!(
        after[0].contains("fillB(value: number, count: number): number {"),
        "{}",
        after[0]
    );
    assert!(after[1].contains("grid.fillB(2, 3)"), "{}", after[1]);
}

/// Gap: the 33rd retained apply in one repository failed after `PREVIEW_OK` with `INVALID_PLAN`
/// (`UNDO_STORE_FULL`). The oldest retained undo is evicted instead, and rollback still restores
/// the newest apply.
#[test]
fn the_undo_store_evicts_the_oldest_apply_instead_of_failing() {
    let root = repository("undo-store");
    for round in 0..34 {
        let engine = Weavatrix::open(&root).expect("opens");
        let state = engine.state().clone();
        let id = declared(&state, "compute").expect("compute is in the graph");
        let session = RefactorSession::new(true);
        let planned = session
            .call(
                &state,
                "change_signature",
                &json!({
                    "symbol": id,
                    "operation": {"kind": "add_parameter", "name": format!("p{round}"), "default": "0"},
                }),
            )
            .expect("declared tool");
        assert_eq!(status(&planned), "PLANNED", "round {round}: {planned:?}");
        let after = apply(&session, &state, &root, &planned, "src/core.js");
        assert!(
            after.contains(&format!("p{round} = 0) {{")),
            "round {round}: {after}"
        );
    }
    let engine = Weavatrix::open(&root).expect("opens");
    let rolled = RefactorSession::new(true)
        .call(engine.state(), "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    let core = fs::read_to_string(root.join("src/core.js")).expect("core");
    assert!(
        !core.contains("p33") && core.contains("p32 = 0) {"),
        "rollback restores the newest apply: {core}"
    );
}

/// Previews and applies a plan, returning the named file as it ends up on disk.
fn apply(
    session: &RefactorSession,
    state: &RepositoryState,
    root: &std::path::Path,
    planned: &Value,
    file: &str,
) -> String {
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(
        status(&preview),
        "PREVIEW_OK",
        "the edited bytes did not match the files: {preview:?}"
    );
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
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    fs::read_to_string(root.join(file)).expect("file")
}
