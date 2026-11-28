//! `change_signature` proves a call through the binding the call actually sees.
//!
//! These are the defects an adversarial review found after call sites stopped being matched by
//! name: a weak graph edge accepted for a Python built-in, receiver types read off bindings that
//! were not the ones in effect (an arrow or closure parameter, a destructuring, a reassignment, a
//! tuple target, an `if let`), a constructor call that was not the whole initializer, an owner's
//! name spelled by a parameter, a parameter or closure shadowing the function, defaults and
//! `arguments` that read removed parameters, calls hidden on import lines or behind `as`, a Rust
//! deref read as a spread, module objects never proven, and a typed const left inconsistent.
//! Each test is a fixture repository, a plan, and the line that must (or must not) change.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);
const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-sigscope-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn id_in(state: &RepositoryState, label: &str, file: &str, line: Option<u32>) -> String {
    let found = state.graph().nodes().iter().find(|node| {
        node.label.trim_end_matches("()") == label
            && node.span.as_ref().is_some_and(|span| {
                span.file.replace('\\', "/") == file
                    && line.is_none_or(|line| span.start.line == line)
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

fn plan(root: &Path, label: &str, file: &str, line: Option<u32>, operation: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = id_in(&state, label, file, line);
    RefactorSession::new(true)
        .call(
            &state,
            "change_signature",
            &json!({"symbol": id, "operation": operation}),
        )
        .expect("declared tool")
}

fn remove(root: &Path, label: &str, file: &str, line: Option<u32>, index: u64) -> Value {
    plan(
        root,
        label,
        file,
        line,
        &json!({"kind": "remove_parameter", "index": index}),
    )
}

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

/// The line is a call of something else (or of an unproven receiver): it must be listed in
/// `uncertainReferences` and must not be edited.
fn assert_listed_not_edited(answer: &Value, file: &str, line: u64, what: &str) {
    let edited = edited_lines(answer, file);
    let uncertain = uncertain_lines(answer, file);
    assert!(
        !edited.contains(&line) && uncertain.contains(&line),
        "{what}: {file}:{line} must be listed and left alone; edited={edited:?} \
         uncertain={uncertain:?} answer={answer:?}"
    );
}

/// The line calls the declaration: it must be edited or listed, never silently skipped.
fn assert_covered(answer: &Value, file: &str, line: u64, what: &str) {
    let edited = edited_lines(answer, file);
    let uncertain = uncertain_lines(answer, file);
    assert!(
        edited.contains(&line) || uncertain.contains(&line),
        "{what}: {file}:{line} is neither edited nor listed; edited={edited:?} \
         uncertain={uncertain:?} answer={answer:?}"
    );
}

fn assert_edited(answer: &Value, file: &str, line: u64, what: &str) {
    assert!(
        edited_lines(answer, file).contains(&line),
        "{what}: {file}:{line} must be edited: {answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// A bare call is proven by a strong edge or an exact import, never by "an import of the
// defining module", which is how a Python built-in was rewritten as a project function.
// ---------------------------------------------------------------------------------------------

const FMT_PY: &str = "def format(value, legacy, spec):\n    return str(value)\n";

#[test]
fn a_python_builtin_named_like_a_project_function_keeps_its_arguments() {
    let root = fixture(
        "py-builtin",
        &[
            ("fmt.py", FMT_PY),
            (
                "report.py",
                "import fmt\n\na = fmt.format(1, 0, \"x\")\nb = format(3.14159, \".2f\")\n",
            ),
        ],
    );
    let planned = remove(&root, "format", "fmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "report.py", 3, "fmt.format through the module");
    assert_listed_not_edited(&planned, "report.py", 4, "builtin format()");
}

#[test]
fn a_python_glob_import_proves_a_call_only_for_a_name_it_exports() {
    let root = fixture(
        "py-glob",
        &[
            ("fmt.py", FMT_PY),
            ("star.py", "from fmt import *\n\nb = format(1, 0, \"x\")\n"),
            (
                "hidden.py",
                "def pad(text, legacy, width):\n    return text\n\n__all__ = [\"other\"]\n\n\ndef other():\n    return 0\n",
            ),
            (
                "star_hidden.py",
                "from hidden import *\n\nc = pad(\"a\", 0, 4)\n",
            ),
        ],
    );
    let planned = remove(&root, "format", "fmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(&planned, "star.py", 3, "a glob import of the module");
    let hidden = remove(&root, "pad", "hidden.py", None, 1);
    assert_eq!(status(&hidden), "PLANNED", "{hidden:?}");
    assert_listed_not_edited(&hidden, "star_hidden.py", 3, "`__all__` leaves pad out");
}

// ---------------------------------------------------------------------------------------------
// A receiver variable is typed only by the binding in effect at the call.
// ---------------------------------------------------------------------------------------------

const SHAPES_MJS: &str = "export class Table {
  render(sep, legacy, indent) {
    return indent + ['a', 'b'].join(sep)
  }

  pen() {
    return makePen()
  }
}

function makePen() {
  return { render: (a, b, c) => a + b + c }
}
";

fn shapes(name: &str, use_file: &str) -> PathBuf {
    fixture(
        name,
        &[
            PACKAGE,
            ("scripts/shapes.mjs", SHAPES_MJS),
            ("scripts/use.mjs", use_file),
        ],
    )
}

fn remove_render(root: &Path) -> Value {
    let planned = remove(root, "render", "scripts/shapes.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    planned
}

#[test]
fn a_js_arrow_parameter_shadowing_a_bound_variable_is_not_proven() {
    let root = shapes(
        "arrow-shadow",
        "import { Table } from './shapes.mjs'
import { makeChart } from 'chart-lib'

const view = new Table()
export const t = view.render(',', 0, '')
export const all = [makeChart()].map(view => view.render(';', 0, '>'))
",
    );
    let planned = remove_render(&root);
    assert_edited(&planned, "scripts/use.mjs", 5, "the module binding");
    assert_listed_not_edited(&planned, "scripts/use.mjs", 6, "arrow parameter `view`");
}

#[test]
fn a_js_module_variable_reassigned_in_a_function_is_not_proven() {
    let root = shapes(
        "reassigned",
        "import { Table } from './shapes.mjs'
import { makeChart } from 'chart-lib'

let view = new Table()
export function swap() {
  view = makeChart()
}
export function draw() {
  return view.render(';', 0, '>')
}
",
    );
    let planned = remove_render(&root);
    assert_listed_not_edited(
        &planned,
        "scripts/use.mjs",
        9,
        "`view` reassigned in swap()",
    );
}

#[test]
fn a_js_variable_reassigned_in_a_switch_case_is_not_proven() {
    let root = shapes(
        "case-reassigned",
        "import { Table } from './shapes.mjs'
import { makeChart } from 'chart-lib'

let view = new Table()
export function pick(kind) {
  switch (kind) {
    case 1: view = makeChart(); break
  }
}
export const t = view.render(';', 0, '>')
",
    );
    let planned = remove_render(&root);
    assert_listed_not_edited(
        &planned,
        "scripts/use.mjs",
        10,
        "`view` reassigned in a case",
    );
}

#[test]
fn a_js_destructured_binding_is_not_proven() {
    let root = shapes(
        "destructured",
        "import { Table } from './shapes.mjs'

const view = new Table()
export function draw(other) {
  const { view } = other
  return view.render(';', 0, '>')
}
export function paint({ view }) {
  return view.render('|', 0, '')
}
",
    );
    let planned = remove_render(&root);
    assert_listed_not_edited(&planned, "scripts/use.mjs", 6, "destructured local `view`");
    assert_listed_not_edited(
        &planned,
        "scripts/use.mjs",
        9,
        "destructured parameter `view`",
    );
}

const BOX_PY: &str = "class Box:
    def paint(self, legacy, width):
        return \"#\" * width

    def pen(self):
        return make_pen()


def make_pen():
    return None
";

#[test]
fn a_python_tuple_unpacking_is_not_proven() {
    let root = fixture(
        "py-unpack",
        &[
            ("shapes.py", BOX_PY),
            (
                "use_shapes.py",
                "from shapes import Box\n\nbox = Box()\n\n\ndef draw(pair):\n    box, other = pair\n    return box.paint(0, 3)\n",
            ),
        ],
    );
    let planned = remove(&root, "paint", "shapes.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_listed_not_edited(&planned, "use_shapes.py", 8, "tuple-unpacked `box`");
}

#[test]
fn a_python_global_reassignment_and_a_with_target_are_not_proven() {
    let root = fixture(
        "py-global",
        &[
            ("shapes.py", BOX_PY),
            (
                "use_shapes.py",
                "from shapes import Box\n\nbox = Box()\n\n\ndef swap(other):\n    global box\n    box = other\n\n\nfirst = box.paint(0, 3)\n\n\ndef scoped(ctx):\n    item = Box()\n    with ctx as item:\n        return item.paint(0, 3)\n",
            ),
        ],
    );
    let planned = remove(&root, "paint", "shapes.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_listed_not_edited(&planned, "use_shapes.py", 11, "`global box` rebinds it");
    assert_listed_not_edited(
        &planned,
        "use_shapes.py",
        17,
        "`with .. as item` rebinds it",
    );
}

const ACC_RS: &str = "pub struct AccFx {\n    pub n: u32,\n}\n\npub struct Other {\n    pub n: u32,\n}\n\nimpl AccFx {\n    pub fn bump_fx(&mut self, legacy: u32, step: u32) -> u32 {\n        self.n += step;\n        self.n\n    }\n}\n\nimpl Other {\n    pub fn bump_fx(&mut self, a: u32, b: u32) -> u32 {\n        self.n + a + b\n    }\n}\n\n";

fn accumulators(name: &str, body: &str) -> PathBuf {
    fixture(
        name,
        &[
            CARGO,
            ("src/lib.rs", "pub mod acc;\n"),
            ("src/acc.rs", &format!("{ACC_RS}{body}")),
        ],
    )
}

#[test]
fn a_rust_if_let_binding_is_not_proven() {
    let root = accumulators(
        "rs-if-let",
        "pub fn run(maybe: &mut Option<Other>) -> u32 {\n    let mut acc = AccFx { n: 0 };\n    let x = acc.bump_fx(0, 1);\n    if let Some(acc) = maybe.as_mut() {\n        return acc.bump_fx(0, 2);\n    }\n    x\n}\n",
    );
    let planned = remove(&root, "bump_fx", "src/acc.rs", Some(10), 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "src/acc.rs", 24, "the let binding");
    assert_listed_not_edited(&planned, "src/acc.rs", 26, "the if-let `acc` is an Other");
}

#[test]
fn a_rust_closure_parameter_and_a_shadowing_let_are_not_proven() {
    let root = accumulators(
        "rs-closure",
        "pub fn run(items: &mut [Other]) -> u32 {\n    let mut acc = AccFx { n: 0 };\n    let a = acc.bump_fx(0, 1);\n    let b: u32 = items.iter_mut().map(|acc| acc.bump_fx(0, 2)).sum();\n    let mut acc = Other { n: 0 };\n    a + b + acc.bump_fx(0, 3)\n}\n",
    );
    let planned = remove(&root, "bump_fx", "src/acc.rs", Some(10), 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "src/acc.rs", 24, "the first let");
    assert_listed_not_edited(&planned, "src/acc.rs", 25, "the closure's `acc`");
    assert_listed_not_edited(
        &planned,
        "src/acc.rs",
        27,
        "the shadowing `let acc = Other`",
    );
}

// ---------------------------------------------------------------------------------------------
// A constructor types the variable only when it is the whole initializer.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_js_receiver_bound_to_a_call_on_a_new_instance_is_not_proven() {
    let root = shapes(
        "chain",
        "import { Table } from './shapes.mjs'

const table = new Table()
export const t = table.render(',', 0, '')
const pen = new Table().pen()
export const p = pen.render(1, 2, 3)
",
    );
    let planned = remove_render(&root);
    assert_edited(&planned, "scripts/use.mjs", 4, "a whole `new Table()`");
    assert_listed_not_edited(
        &planned,
        "scripts/use.mjs",
        6,
        "`pen` is what pen() returns",
    );
}

#[test]
fn a_python_receiver_bound_to_a_call_chain_is_not_proven() {
    let root = fixture(
        "py-chain",
        &[
            ("shapes.py", BOX_PY),
            (
                "use_shapes.py",
                "from shapes import Box\n\nbox = Box()\nfirst = box.paint(0, 3)\npen = Box().pen()\nsecond = pen.paint(0, 3)\n",
            ),
        ],
    );
    let planned = remove(&root, "paint", "shapes.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "use_shapes.py", 4, "a whole `Box()`");
    assert_listed_not_edited(&planned, "use_shapes.py", 6, "`pen` is what pen() returns");
}

// ---------------------------------------------------------------------------------------------
// `Owner.m(...)` is proven only where `Owner` resolves to the owner's import or declaration.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_parameter_named_like_the_owning_object_is_not_proven() {
    let root = fixture(
        "injected",
        &[
            PACKAGE,
            (
                "scripts/format.mjs",
                "export const helpers = {\n  join(parts, legacy, glue) {\n    return parts.join(glue)\n  },\n}\n",
            ),
            (
                "scripts/wrap.mjs",
                "import { helpers } from './format.mjs'\n\nexport const a = helpers.join(['x'], 0, '+')\nexport function wrap(helpers) {\n  return helpers.join(['y'], 0, '-')\n}\n",
            ),
        ],
    );
    let planned = remove(&root, "join", "scripts/format.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "scripts/wrap.mjs", 3, "the imported `helpers`");
    assert_listed_not_edited(
        &planned,
        "scripts/wrap.mjs",
        5,
        "the injected `helpers` parameter",
    );
}

#[test]
fn a_namespace_shadowed_by_a_parameter_is_not_proven() {
    let root = fixture(
        "namespace-shadow",
        &[
            PACKAGE,
            ("scripts/format.mjs", FORMAT_MJS),
            (
                "scripts/use.mjs",
                "import * as fmt from './format.mjs'\nexport const a = fmt.formatRow('a', 0, 4)\nexport function wrap(fmt) {\n  return fmt.formatRow('b', 0, 4)\n}\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "scripts/use.mjs", 2, "the namespace import");
    assert_listed_not_edited(&planned, "scripts/use.mjs", 4, "the `fmt` parameter");
}

// ---------------------------------------------------------------------------------------------
// A strong edge does not prove a call that a local binding of the same name may intercept.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_js_parameter_shadowing_the_function_is_not_rewritten() {
    let root = fixture(
        "shadow-js",
        &[
            PACKAGE,
            (
                "scripts/format.mjs",
                "export function formatRow(name, legacy, width) {\n  return String(name).padEnd(width, '.')\n}\nexport function custom(formatRow) {\n  return formatRow('a', 0, 4)\n}\nexport const d = formatRow('b', 0, 4)\nexport function guard(run) {\n  try { return run() } catch (formatRow) { return formatRow('c', 0, 4) }\n}\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "scripts/format.mjs", 7, "the module-level call");
    assert_listed_not_edited(&planned, "scripts/format.mjs", 5, "parameter `formatRow`");
    assert_listed_not_edited(
        &planned,
        "scripts/format.mjs",
        9,
        "catch parameter `formatRow`",
    );
}

#[test]
fn a_python_parameter_shadowing_the_function_is_not_rewritten() {
    let root = fixture(
        "shadow-py",
        &[(
            "pyfmt.py",
            "def pad(text, legacy, width):\n    return str(text).ljust(width)\n\n\ndef custom(pad):\n    return pad(\"a\", 0, 4)\n\n\nd = pad(\"b\", 0, 4)\n",
        )],
    );
    let planned = remove(&root, "pad", "pyfmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "pyfmt.py", 9, "the module-level call");
    assert_listed_not_edited(&planned, "pyfmt.py", 6, "parameter `pad`");
}

#[test]
fn a_rust_closure_shadowing_the_function_is_not_rewritten() {
    let root = fixture(
        "shadow-rs",
        &[
            CARGO,
            ("src/lib.rs", "pub mod scale;\n"),
            (
                "src/scale.rs",
                "pub fn scaled(value: u32, legacy: u32, factor: u32) -> u32 {\n    value * factor\n}\n\npub fn local() -> u32 {\n    let scaled = |a: u32, b: u32, c: u32| a + b + c;\n    scaled(1, 0, 2)\n}\n\npub fn direct() -> u32 {\n    scaled(1, 0, 2)\n}\n",
            ),
        ],
    );
    let planned = remove(&root, "scaled", "src/scale.rs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "src/scale.rs", 11, "the direct call");
    assert_listed_not_edited(&planned, "src/scale.rs", 7, "the closure `scaled`");
}

// ---------------------------------------------------------------------------------------------
// A removed parameter may still be read outside the body.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_default_that_reads_the_removed_parameter_is_blocked() {
    let root = fixture(
        "default-reads",
        &[
            PACKAGE,
            (
                "scripts/scale.mjs",
                "export function scale(value, legacy, factor = legacy) {\n  return value * factor\n}\n",
            ),
            (
                "scripts/use.mjs",
                "import { scale } from './scale.mjs'\nexport const r = scale(2, 3)\n",
            ),
        ],
    );
    let planned = remove(&root, "scale", "scripts/scale.mjs", None, 1);
    assert_eq!(
        status(&planned),
        "BLOCKED",
        "`factor = legacy` would read an undefined name: {planned:?}"
    );
    assert!(
        format!("{planned:?}").contains("PARAMETER_STILL_USED"),
        "{planned:?}"
    );
}

#[test]
fn a_body_reading_arguments_by_position_is_not_planned_silently() {
    let root = fixture(
        "arguments",
        &[
            PACKAGE,
            (
                "scripts/sum.mjs",
                "export function sum(a, legacy, b) {\n  return a + arguments[2]\n}\n",
            ),
            (
                "scripts/use.mjs",
                "import { sum } from './sum.mjs'\nexport const r = sum(1, 0, 2)\n",
            ),
        ],
    );
    let planned = remove(&root, "sum", "scripts/sum.mjs", None, 1);
    assert_eq!(status(&planned), "BLOCKED", "{planned:?}");
    assert!(
        format!("{planned:?}").contains("ARGUMENTS_OBJECT"),
        "{planned:?}"
    );
    assert!(planned.get("plan").is_none(), "{planned:?}");
}

// ---------------------------------------------------------------------------------------------
// Only import specifiers are imports: a call on an import line is examined, and a renamed
// specifier's spelling is followed.
// ---------------------------------------------------------------------------------------------

const FORMAT_MJS: &str = "export function formatRow(name, legacy, width) {
  return String(name).padEnd(width, '.')
}
";

#[test]
fn a_call_through_a_js_re_export_alias_is_edited_or_listed() {
    let root = fixture(
        "re-export",
        &[
            PACKAGE,
            ("scripts/format.mjs", FORMAT_MJS),
            (
                "scripts/index.mjs",
                "export { formatRow as row } from './format.mjs'\n",
            ),
            (
                "scripts/use.mjs",
                "import { row } from './index.mjs'\n\nexport const r = row('a', 0, 4)\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(&planned, "scripts/use.mjs", 3, "re-exported alias `row`");
    assert_covered(&planned, "scripts/index.mjs", 1, "the re-export itself");
}

#[test]
fn a_call_through_a_python_re_export_alias_is_edited_or_listed() {
    let root = fixture(
        "py-re-export",
        &[
            (
                "pkg/pyfmt.py",
                "def pad(text, legacy, width):\n    return str(text).ljust(width)\n",
            ),
            ("pkg/__init__.py", "from .pyfmt import pad as padded\n"),
            (
                "use_pkg.py",
                "from pkg import padded\n\nresult = padded(\"a\", 0, 4)\n",
            ),
        ],
    );
    let planned = remove(&root, "pad", "pkg/pyfmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(&planned, "use_pkg.py", 3, "re-exported alias `padded`");
}

#[test]
fn a_call_through_a_rust_use_alias_is_edited_or_listed() {
    let root = fixture(
        "rs-alias",
        &[
            CARGO,
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn used(value: u32, legacy: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::used as u;\n\npub fn run() -> u32 {\n    u(1, 0)\n}\n",
            ),
        ],
    );
    let planned = remove(&root, "used", "src/core.rs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(&planned, "src/caller.rs", 4, "`u` aliases `used`");
}

#[test]
fn a_require_chain_call_is_edited_or_listed() {
    let root = fixture(
        "require",
        &[
            PACKAGE,
            (
                "scripts/format.cjs",
                "function formatRow(name, legacy, width) {\n  return String(name).padEnd(width, '.')\n}\nmodule.exports = { formatRow }\n",
            ),
            (
                "scripts/use.cjs",
                "const row = require('./format.cjs').formatRow('a', 0, 4)\nmodule.exports = { row }\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.cjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(
        &planned,
        "scripts/use.cjs",
        1,
        "require('./format.cjs').formatRow(...)",
    );
}

#[test]
fn a_call_on_an_import_line_is_edited_or_listed() {
    let root = fixture(
        "import-line",
        &[
            PACKAGE,
            ("scripts/format.mjs", FORMAT_MJS),
            (
                "scripts/use.mjs",
                "import { formatRow } from './format.mjs'; export const r = formatRow('a', 0, 4)\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(
        &planned,
        "scripts/use.mjs",
        1,
        "a call after `;` on the import line",
    );
}

// ---------------------------------------------------------------------------------------------
// Smaller precision gaps.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_rust_dereferenced_argument_is_not_a_spread() {
    let root = fixture(
        "rs-deref",
        &[
            CARGO,
            ("src/lib.rs", "pub mod scale;\n"),
            (
                "src/scale.rs",
                "pub fn scaled(value: u32, legacy: u32, factor: u32) -> u32 {\n    value * factor\n}\n\npub fn run(values: &[u32]) -> u32 {\n    let first = &values[0];\n    scaled(*first, 0, 2)\n}\n",
            ),
        ],
    );
    let planned = remove(&root, "scaled", "src/scale.rs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let kinds = format!("{:?}", planned.get("uncertainReferences"));
    assert!(!kinds.contains("SPREAD_ARGUMENT"), "{planned:?}");
    assert_edited(&planned, "src/scale.rs", 7, "`*first` is one argument");
}

#[test]
fn a_python_module_imported_from_its_package_is_a_namespace() {
    let root = fixture(
        "py-from-module",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/pyfmt.py",
                "def pad(text, legacy, width):\n    return str(text).ljust(width)\n",
            ),
            (
                "use_pkg.py",
                "from pkg import pyfmt\n\nresult = pyfmt.pad(\"a\", 0, 4)\n",
            ),
        ],
    );
    let planned = remove(&root, "pad", "pkg/pyfmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "use_pkg.py", 3, "pyfmt is the module object");
}

#[test]
fn a_commonjs_module_object_is_a_namespace() {
    let root = fixture(
        "cjs-module",
        &[
            PACKAGE,
            (
                "scripts/format.cjs",
                "function formatRow(name, legacy, width) {\n  return String(name).padEnd(width, '.')\n}\nmodule.exports = { formatRow }\n",
            ),
            (
                "scripts/use.cjs",
                "const fmt = require('./format.cjs')\n\nconst row = fmt.formatRow('a', 0, 4)\nmodule.exports = { row }\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.cjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_edited(&planned, "scripts/use.cjs", 3, "fmt is the module object");
}

#[test]
fn a_commonjs_export_bound_to_something_else_is_not_a_namespace_call() {
    let root = fixture(
        "cjs-other",
        &[
            PACKAGE,
            (
                "scripts/format.cjs",
                "function formatRow(name, legacy, width) {\n  return String(name).padEnd(width, '.')\n}\nmodule.exports = { formatRow: (a) => a }\n",
            ),
            (
                "scripts/use.cjs",
                "const fmt = require('./format.cjs')\n\nconst row = fmt.formatRow('a', 0, 4)\nmodule.exports = { row }\n",
            ),
        ],
    );
    let planned = remove(&root, "formatRow", "scripts/format.cjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_listed_not_edited(
        &planned,
        "scripts/use.cjs",
        3,
        "the export is another function",
    );
}

#[test]
fn a_const_typed_by_a_function_type_is_not_supported() {
    let root = fixture(
        "typed-const",
        &[
            PACKAGE,
            (
                "scripts/sig.ts",
                "export const typed: (a: number, b: number, c: number) => number = (a, legacy, c) => a + c\n",
            ),
            (
                "scripts/use.ts",
                "import { typed } from './sig.ts'\n\nexport const r = typed(1, 0, 2)\n",
            ),
        ],
    );
    let planned = remove(&root, "typed", "scripts/sig.ts", None, 1);
    assert_eq!(status(&planned), "NOT_SUPPORTED", "{planned:?}");
    assert!(planned.get("plan").is_none(), "{planned:?}");
}
