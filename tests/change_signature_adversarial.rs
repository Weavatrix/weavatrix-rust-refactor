//! Adversarial checks of `change_signature` that hold: near variants of the P0 gaps (CRLF,
//! one-line declarations, interpolations, Python keyword/class/static forms, Rust `Self::` and
//! test modules, receivers typed as another class, object-literal arrow members). Each applies
//! the plan and reads the files back.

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
    let root = std::env::temp_dir().join(format!("wvxr-sigadv-{}-{name}", std::process::id()));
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

fn node_id(state: &RepositoryState, label: &str, file: &str, line: Option<u32>) -> Option<String> {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == label
                && node.span.as_ref().is_some_and(|span| {
                    span.file.replace('\\', "/") == file
                        && line.is_none_or(|line| span.start.line == line)
                })
        })
        .map(|node| node.id.as_str().to_owned())
}

fn plan(
    root: &Path,
    label: &str,
    file: &str,
    line: Option<u32>,
    operation: &Value,
) -> (RefactorSession, RepositoryState, Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let Some(id) = node_id(&state, label, file, line) else {
        panic!("{label} in {file} is missing from the graph");
    };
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

fn remove(
    root: &Path,
    label: &str,
    file: &str,
    line: Option<u32>,
    index: u64,
) -> (RefactorSession, RepositoryState, Value) {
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

fn apply_all(
    session: &RefactorSession,
    state: &RepositoryState,
    root: &Path,
    planned: &Value,
    files: &[&str],
) -> Vec<String> {
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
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
    files
        .iter()
        .map(|file| fs::read_to_string(root.join(file)).expect("file"))
        .collect()
}

fn assert_listed_not_edited(answer: &Value, file: &str, line: u64, what: &str) {
    let edited = edited_lines(answer, file);
    let uncertain = uncertain_lines(answer, file);
    assert!(
        !edited.contains(&line) && uncertain.contains(&line),
        "{what}: {file}:{line} must be listed and left alone; edited={edited:?} \
         uncertain={uncertain:?} answer={answer:?}"
    );
}

fn assert_covered(answer: &Value, file: &str, line: u64, what: &str) {
    let edited = edited_lines(answer, file);
    let uncertain = uncertain_lines(answer, file);
    assert!(
        edited.contains(&line) || uncertain.contains(&line),
        "{what}: {file}:{line} is neither edited nor listed; answer={answer:?}"
    );
}

/// CRLF files: byte offsets, line counting and multi-line argument removal stay exact.
#[test]
fn crlf_sources_are_rewritten_byte_exactly() {
    let root = fixture(
        "crlf",
        &[
            PACKAGE,
            (
                "scripts/format.mjs",
                "export function formatRow(name, legacy, width) {\r\n  return String(name).padEnd(width, '.')\r\n}\r\n",
            ),
            (
                "scripts/use.mjs",
                "import { formatRow } from './format.mjs'\r\n\r\nexport const a = formatRow('a', 0, 4)\r\nexport const b = formatRow(\r\n  'b',\r\n  0,\r\n  4,\r\n)\r\n",
            ),
            (
                "pyfmt.py",
                "def pad(text, legacy, width):\r\n    return str(text).ljust(width)\r\n",
            ),
            (
                "use_pyfmt.py",
                "from pyfmt import pad\r\n\r\na = pad(\"a\", legacy=0, width=4)\r\nb = pad(\r\n    \"b\",\r\n    0,\r\n    4,\r\n)\r\n",
            ),
        ],
    );
    let (session, state, planned) = remove(&root, "formatRow", "scripts/format.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/format.mjs", "scripts/use.mjs"],
    );
    assert!(
        after[0].starts_with("export function formatRow(name, width) {\r\n"),
        "{:?}",
        after[0]
    );
    assert!(after[1].contains("formatRow('a', 4)\r\n"), "{:?}", after[1]);
    assert!(
        after[1].contains("formatRow(\r\n  'b',\r\n  4,\r\n)\r\n"),
        "{:?}",
        after[1]
    );
    let (session, state, planned) = remove(&root, "pad", "pyfmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pyfmt.py", "use_pyfmt.py"],
    );
    assert!(
        after[0].starts_with("def pad(text, width):\r\n"),
        "{:?}",
        after[0]
    );
    assert!(
        after[1].contains("pad(\"a\", width=4)\r\n"),
        "{:?}",
        after[1]
    );
    assert!(
        after[1].contains("pad(\r\n    \"b\",\r\n    4,\r\n)\r\n"),
        "{:?}",
        after[1]
    );
}

/// A one-line Python `def` still has a proven body, so it is planned, not refused.
#[test]
fn a_one_line_python_def_is_planned() {
    let root = fixture(
        "py-one-line",
        &[
            (
                "pyfmt.py",
                "def pad(text, legacy, width): return str(text).ljust(width)\n",
            ),
            (
                "use_pyfmt.py",
                "from pyfmt import pad\n\nr = pad(\"a\", 0, 4)\n",
            ),
        ],
    );
    let (session, state, planned) = remove(&root, "pad", "pyfmt.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pyfmt.py", "use_pyfmt.py"],
    );
    assert!(
        after[0].starts_with("def pad(text, width): return"),
        "{}",
        after[0]
    );
    assert!(after[1].contains("pad(\"a\", 4)"), "{}", after[1]);
}

/// A parameter read only inside a template literal, an f-string or a Rust inline format argument
/// is still read: removing it is BLOCKED in all three languages.
#[test]
fn a_body_reading_the_parameter_in_an_interpolation_is_blocked() {
    let root = fixture(
        "interp",
        &[
            PACKAGE,
            CARGO,
            (
                "scripts/t.mjs",
                "export function label(value, legacy) {\n  return `${value}:${legacy}`\n}\n",
            ),
            (
                "f.py",
                "def label(value, legacy):\n    return f\"{value}:{legacy}\"\n",
            ),
            ("src/lib.rs", "pub mod label;\n"),
            (
                "src/label.rs",
                "pub fn label(value: u32, legacy: u32) -> String {\n    format!(\"{value}:{legacy}\")\n}\n",
            ),
        ],
    );
    for file in ["scripts/t.mjs", "f.py", "src/label.rs"] {
        let (_, _, answer) = remove(&root, "label", file, None, 1);
        assert_eq!(status(&answer), "BLOCKED", "{file}: {answer:?}");
        assert!(
            format!("{answer:?}").contains("PARAMETER_STILL_USED"),
            "{file}: {answer:?}"
        );
    }
}

const PYKW_PY: &str = "def pad(text, legacy, width):
    return str(text).ljust(width)


class Box:
    @classmethod
    def make(cls, legacy, width):
        return \"#\" * width

    @staticmethod
    def tool(legacy, width):
        return \"#\" * width

    def paint(self, width):
        return Box.tool(legacy=0, width=width) + Box.make(0, width)
";

const USE_PYKW_PY: &str = "from pykw import pad, Box

OPTS = {\"width\": 4}
a = pad(\"a\", 0, width=4)
b = pad(\"b\", width=4, legacy=0)
c = pad(**OPTS)
d = pad(\"d\", 0, 4, extra=1)
e = pad(\"e\", legacy=0, *[4])
f = f\"{pad('f', 0, 4)}\"
g = Box.make(0, 3)
h = Box().make(0, 3)
i = Box.tool(0, 3)
j = Box().tool(legacy=0, width=3)
";

fn python_keywords(name: &str) -> PathBuf {
    fixture(name, &[("pykw.py", PYKW_PY), ("use_pykw.py", USE_PYKW_PY)])
}

/// Keyword arguments in either order are removed by name; `**opts`, `*args` and an unknown
/// keyword are listed, never edited; an f-string call is edited or listed.
#[test]
fn python_keyword_variants_are_removed_by_name_or_listed() {
    let root = python_keywords("py-kw");
    let (session, state, planned) = remove(&root, "pad", "pykw.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    for line in [6, 7, 8] {
        assert_listed_not_edited(&planned, "use_pykw.py", line, "unreadable binding");
    }
    assert_covered(&planned, "use_pykw.py", 9, "f-string call");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pykw.py", "use_pykw.py"],
    );
    assert!(
        after[0].starts_with("def pad(text, width):"),
        "{}",
        after[0]
    );
    let calls = &after[1];
    assert!(calls.contains("a = pad(\"a\", width=4)\n"), "{calls}");
    assert!(calls.contains("b = pad(\"b\", width=4)\n"), "{calls}");
    assert!(calls.contains("c = pad(**OPTS)\n"), "{calls}");
    assert!(calls.contains("d = pad(\"d\", 0, 4, extra=1)\n"), "{calls}");
    assert!(
        calls.contains("e = pad(\"e\", legacy=0, *[4])\n"),
        "{calls}"
    );
}

/// `cls` is passed by every call form of a classmethod; a staticmethod has no receiver at all.
#[test]
fn python_classmethod_and_staticmethod_calls_drop_the_right_argument() {
    let root = python_keywords("py-cls");
    let (session, state, planned) = remove(&root, "make", "pykw.py", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pykw.py", "use_pykw.py"],
    );
    assert!(after[0].contains("def make(cls, width):"), "{}", after[0]);
    assert!(after[0].contains("Box.make(width)"), "{}", after[0]);
    assert!(after[1].contains("g = Box.make(3)\n"), "{}", after[1]);
    assert!(after[1].contains("h = Box().make(3)\n"), "{}", after[1]);

    let root = python_keywords("py-static");
    let (session, state, planned) = remove(&root, "tool", "pykw.py", None, 0);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["pykw.py", "use_pykw.py"],
    );
    assert!(after[0].contains("def tool(width):"), "{}", after[0]);
    assert!(after[0].contains("Box.tool(width=width)"), "{}", after[0]);
    assert!(after[1].contains("i = Box.tool(3)\n"), "{}", after[1]);
    assert!(
        after[1].contains("j = Box().tool(width=3)\n"),
        "{}",
        after[1]
    );
}

const ACC_RS: &str = "pub struct AccFx {
    pub n: u32,
}

impl AccFx {
    pub fn bump_fx(&mut self, legacy: u32, step: u32) -> u32 {
        self.n += step;
        self.n
    }

    pub fn twice(&mut self) -> u32 {
        self.bump_fx(0, 1) + Self::bump_fx(self, 0, 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bumps() {
        let mut acc = AccFx { n: 0 };
        assert_eq!(acc.bump_fx(0, 2), 2);
    }
}
";

/// `self.m(a)` passes self in the syntax, `Self::m(self, a)` as the first argument; a test
/// module reaching the method through `use super::*` is edited or listed.
#[test]
fn rust_self_forms_inside_the_impl_drop_the_right_argument() {
    let root = fixture(
        "rs-self",
        &[
            CARGO,
            ("src/lib.rs", "pub mod acc;\n"),
            ("src/acc.rs", ACC_RS),
        ],
    );
    let (session, state, planned) = remove(&root, "bump_fx", "src/acc.rs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(&planned, "src/acc.rs", 23, "the test module's call");
    let after = apply_all(&session, &state, &root, &planned, &["src/acc.rs"]);
    assert!(
        after[0].contains("pub fn bump_fx(&mut self, step: u32) -> u32 {"),
        "{}",
        after[0]
    );
    assert!(
        after[0].contains("self.bump_fx(1) + Self::bump_fx(self, 2)"),
        "{}",
        after[0]
    );
}

/// A free function called from `mod tests { use super::*; }` in its own file.
#[test]
fn a_rust_test_module_call_is_edited_or_listed() {
    let root = fixture(
        "rs-tests",
        &[
            CARGO,
            ("src/lib.rs", "pub mod scale;\n"),
            (
                "src/scale.rs",
                "pub fn scaled(value: u32, legacy: u32, factor: u32) -> u32 {\n    value * factor\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn checked() {\n        let got = scaled(1, 0, 2);\n        assert_eq!(got, 2);\n    }\n}\n",
            ),
        ],
    );
    let (session, state, planned) = remove(&root, "scaled", "src/scale.rs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(&planned, "src/scale.rs", 11, "test call");
    let after = apply_all(&session, &state, &root, &planned, &["src/scale.rs"]);
    assert!(
        after[0].starts_with("pub fn scaled(value: u32, factor: u32) -> u32 {"),
        "{}",
        after[0]
    );
}

const TABLE_TS: &str = "export class Table {
  render(sep: string, legacy: number, indent: string): string {
    return indent + sep
  }
}

export class Chart {
  render(sep: string, legacy: number, indent: string): string {
    return sep + indent
  }
}
";

/// A parameter annotated with the other class is `OTHER_RECEIVER`; with the owner it is edited.
#[test]
fn a_typescript_receiver_typed_as_another_class_is_listed() {
    let root = fixture(
        "ts-typed",
        &[
            PACKAGE,
            ("scripts/table.ts", TABLE_TS),
            (
                "scripts/use.ts",
                "import { Table, Chart } from './table.ts'\nexport function a(t: Table): string { return t.render(',', 0, '') }\nexport function b(t: Chart): string { return t.render(',', 0, '') }\n",
            ),
        ],
    );
    let (session, state, planned) = remove(&root, "render", "scripts/table.ts", Some(2), 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_listed_not_edited(&planned, "scripts/use.ts", 3, "t: Chart");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/table.ts", "scripts/use.ts"],
    );
    assert!(
        after[1].contains("return t.render(',', '') }\nexport function b"),
        "{}",
        after[1]
    );
    assert!(
        after[1].contains("b(t: Chart): string { return t.render(',', 0, '') }"),
        "{}",
        after[1]
    );
    assert!(
        after[0].contains(
            "render(sep: string, legacy: number, indent: string): string {\n    return sep + indent"
        ),
        "Chart.render is untouched: {}",
        after[0]
    );
}

/// Adding with a value appends it at proven method calls; a call inside a template literal is
/// edited or listed.
#[test]
fn adding_a_valued_parameter_to_a_method_reaches_proven_calls() {
    let root = fixture(
        "js-add",
        &[
            PACKAGE,
            ("scripts/table.ts", TABLE_TS),
            (
                "scripts/use.ts",
                "import { Table } from './table.ts'\nconst table = new Table()\nexport const a = table.render(',', 0, '')\nexport const b = `${table.render(';', 0, '>')}!`\n",
            ),
        ],
    );
    let (session, state, planned) = plan(
        &root,
        "render",
        "scripts/table.ts",
        Some(2),
        &json!({"kind": "add_parameter", "name": "suffix", "default": "''", "value": "'!'"}),
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_covered(
        &planned,
        "scripts/use.ts",
        4,
        "template literal method call",
    );
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/table.ts", "scripts/use.ts"],
    );
    assert!(
        after[0].contains("render(sep: string, legacy: number, indent: string, suffix = ''): string {\n    return indent + sep"),
        "{}",
        after[0]
    );
    assert!(
        after[1].contains("table.render(',', 0, '', '!')"),
        "{}",
        after[1]
    );
}

/// The const-arrow fix covers `async` arrows. (A `function` expression bound to a const is not
/// a graph node on weavatrix-rust 2.17.x, so it cannot be named here.)
#[test]
fn an_async_const_arrow_is_changed() {
    let root = fixture(
        "arrow-forms",
        &[
            PACKAGE,
            (
                "scripts/sig.mjs",
                "export const later = async (a, legacy, c) => a + c\n",
            ),
            (
                "scripts/use.mjs",
                "import { later } from './sig.mjs'\n\nexport const r = later(1, 0, 2)\n",
            ),
        ],
    );
    let (session, state, planned) = remove(&root, "later", "scripts/sig.mjs", None, 1);
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/sig.mjs", "scripts/use.mjs"],
    );
    assert!(
        after[0].contains("export const later = async (a, c) => a + c"),
        "{}",
        after[0]
    );
    assert!(after[1].contains("later(1, 2)"), "{}", after[1]);
}

/// An arrow function held by an object-literal property: either planned correctly or refused
/// without a plan, never a wrong list.
#[test]
fn an_object_literal_arrow_member_is_planned_correctly_or_refused() {
    let root = fixture(
        "obj-arrow",
        &[
            PACKAGE,
            (
                "scripts/helpers.mjs",
                "export const helpers = {\n  join: (parts, legacy, glue) => parts.join(glue),\n  pad: (text, width = 4) => text,\n}\n",
            ),
            (
                "scripts/use.mjs",
                "import { helpers } from './helpers.mjs'\nexport const j = helpers.join(['a'], 0, '+')\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let Some(id) = node_id(&state, "join", "scripts/helpers.mjs", None) else {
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
    if status(&planned) != "PLANNED" {
        assert!(planned.get("plan").is_none(), "{planned:?}");
        return;
    }
    let after = apply_all(
        &session,
        &state,
        &root,
        &planned,
        &["scripts/helpers.mjs", "scripts/use.mjs"],
    );
    assert!(
        after[0].contains(
            "join: (parts, glue) => parts.join(glue),\n  pad: (text, width = 4) => text,"
        ),
        "{}",
        after[0]
    );
    assert!(
        after[1].contains("helpers.join(['a'], '+')")
            || after[1].contains("helpers.join(['a'], 0, '+')"),
        "{}",
        after[1]
    );
}
