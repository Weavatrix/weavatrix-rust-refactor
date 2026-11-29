//! `edit_symbol` content next to an indented declaration: the lines go where the declaration
//! is, or the plan says why they cannot.
//!
//! The evaluation replaced a Python method with content that opened with a `#` comment and had
//! its `def` at column zero: the comment landed at the method's column, the kept `@classmethod`
//! and the `def` at column zero, and the method left its class while the file still parsed.
//! Each case below is that edit or a near variant (no comment, a dedented block, a decorator in
//! the content, CRLF, tabs, a braced language, an insertion), checked on the written file.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-indent-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn edit(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "edit_symbol",
            &json!({"symbol": symbol, "operation": operation, "content": content}),
        )
        .expect("declared tool")
}

fn apply(root: &Path, plan: &Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state();
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = text(&preview, "confirmToken").to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan.clone(), "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

/// Plans, applies, and returns the answer with the file as written.
fn edit_and_apply(
    root: &Path,
    symbol: &str,
    operation: &str,
    content: &str,
    file: &str,
) -> (Value, String) {
    let answer = edit(root, symbol, operation, content);
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(root, answer.get("plan").expect("plan"));
    let written = fs::read_to_string(root.join(file)).expect("edited file");
    (answer, written)
}

fn bare_lf(text: &str) -> usize {
    text.matches('\n').count() - text.matches("\r\n").count()
}

/// The class the parser puts `method` in, in the written file.
fn owner_of(path: &str, written: &str, method: &str) -> Option<String> {
    weavatrix_parse::extract_path(path, written)
        .expect("a parsed file")
        .declarations
        .into_iter()
        .find(|declaration| declaration.name == method)
        .and_then(|declaration| declaration.owner)
}

fn assert_compiles(root: &Path, extra: &[&str]) {
    let output = Command::new("cargo")
        .args(["check", "--offline", "--quiet"])
        .args(extra)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo check");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// ---------------------------------------------------------------------------------------------
// Python: the method stays in its class
// ---------------------------------------------------------------------------------------------

const PY_FILE: &str = "pkg/holder.py";

const HOLDER: &str = "\"\"\"Fixture.\"\"\"


class Holder:
    \"\"\"Holds things.\"\"\"

    @property
    def value(self) -> int:
        return 1

    @classmethod
    def build(
        cls,
        raw: str,
    ) -> \"Holder\":
        text = \"\"\"
not code:
def fake():
\"\"\"
        return cls()


def tail():
    return Holder.build(\"x\")
";

/// The written method, from its first attached line to its last body line.
const BUILT_MULTI_LINE: &str = "    # Build from raw text.
    @classmethod
    def build(
        cls,
        raw: str,
    ) -> \"Holder\":
        return cls()
";

const BUILT_ONE_LINE: &str = "    @classmethod
    def build(cls, raw: str) -> \"Holder\":
        return cls()
";

/// Replaces `build` in a fresh copy of `source`, applies the plan, and checks the method is
/// still `Holder`'s and is followed by `tail` at column zero.
fn replace_build(name: &str, source: &str, content: &str, expected: &str) -> (Value, String) {
    let root = repository(name, &[(PY_FILE, source)]);
    let (answer, written) = edit_and_apply(&root, "build", "replace_symbol_body", content, PY_FILE);
    let crlf = source.contains("\r\n");
    let expected = if crlf {
        expected.replace('\n', "\r\n")
    } else {
        expected.to_owned()
    };
    assert!(
        written.contains(&expected),
        "expected {expected:?} in {written:?}"
    );
    assert_eq!(
        owner_of(PY_FILE, &written, "build").as_deref(),
        Some("Holder"),
        "build must stay a method of Holder: {written}"
    );
    assert_eq!(written.matches("@classmethod").count(), 1, "{written}");
    if crlf {
        assert_eq!(bare_lf(&written), 0, "{written:?}");
    }
    (answer, written)
}

/// The evaluation's case: a `#` comment, then the `def` at column zero with every later line at
/// its column in the file (the shape of the plan's own `before` text).
#[test]
fn a_comment_and_a_column_zero_def_keep_the_method_in_its_class() {
    let content = "# Build from raw text.\ndef build(\n        cls,\n        raw: str,\n    ) -> \"Holder\":\n        return cls()\n";
    let (answer, _) = replace_build("py-comment-def0", HOLDER, content, BUILT_MULTI_LINE);
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
}

/// A comment, then a block written entirely at column zero.
#[test]
fn a_comment_and_a_dedented_block_keep_the_method_in_its_class() {
    let content =
        "# Build from raw text.\ndef build(cls, raw: str) -> \"Holder\":\n    return cls()\n";
    replace_build(
        "py-comment-block",
        HOLDER,
        content,
        &format!("    # Build from raw text.\n{BUILT_ONE_LINE}"),
    );
}

/// The same dedented block without the comment was refused ("expected an indented block").
#[test]
fn a_dedented_block_without_a_comment_is_reindented_not_refused() {
    let content = "def build(cls, raw: str) -> \"Holder\":\n    return cls()\n";
    replace_build("py-block", HOLDER, content, BUILT_ONE_LINE);
}

/// Content that brings its own decorator at column zero replaces the old one at the method's
/// column, not at the module's.
#[test]
fn a_decorator_in_dedented_content_stays_in_the_class() {
    let content = "@classmethod\ndef build(cls, raw: str) -> \"Holder\":\n    return cls()\n";
    replace_build("py-decorator-block", HOLDER, content, BUILT_ONE_LINE);
}

/// The cases that were already right stay right: the `def` at column zero without a comment,
/// and a comment over a `def` already at the method's column.
#[test]
fn content_already_at_the_declaration_column_is_kept_as_written() {
    let content =
        "def build(\n        cls,\n        raw: str,\n    ) -> \"Holder\":\n        return cls()\n";
    let expected = BUILT_MULTI_LINE.replace("    # Build from raw text.\n", "");
    replace_build("py-def0", HOLDER, content, &expected);

    let content = "# Build from raw text.\n    def build(\n        cls,\n        raw: str,\n    ) -> \"Holder\":\n        return cls()\n";
    replace_build("py-comment-def4", HOLDER, content, BUILT_MULTI_LINE);
}

/// Re-indenting a dedented block leaves the lines of a multi-line string where they are, so the
/// string's value does not change.
#[test]
fn reindenting_python_keeps_a_triple_quoted_string() {
    let content = "def build(cls, raw: str) -> \"Holder\":\n    text = \"\"\"\nnot code:\ndef fake():\n\"\"\"\n    return cls()\n";
    replace_build(
        "py-block-literal",
        HOLDER,
        content,
        "    @classmethod\n    def build(cls, raw: str) -> \"Holder\":\n        text = \"\"\"\nnot code:\ndef fake():\n\"\"\"\n        return cls()\n",
    );
}

#[test]
fn a_crlf_file_gets_the_same_result_with_crlf_endings() {
    let source = HOLDER.replace('\n', "\r\n");
    let content = "# Build from raw text.\ndef build(\n        cls,\n        raw: str,\n    ) -> \"Holder\":\n        return cls()\n";
    replace_build("py-crlf-def0", &source, content, BUILT_MULTI_LINE);

    let content =
        "# Build from raw text.\ndef build(cls, raw: str) -> \"Holder\":\n    return cls()\n";
    replace_build(
        "py-crlf-block",
        &source,
        content,
        &format!("    # Build from raw text.\n{BUILT_ONE_LINE}"),
    );
}

const HOLDER_TABS: &str = "class Holder:
\t\"\"\"Holds things.\"\"\"

\t@property
\tdef value(self) -> int:
\t\treturn 1

\t@classmethod
\tdef build(cls, raw: str) -> \"Holder\":
\t\treturn cls()


def tail():
\treturn Holder.build(\"x\")
";

#[test]
fn a_tab_indented_file_takes_tabs() {
    let built =
        "\t# Build.\n\t@classmethod\n\tdef build(cls, raw: str) -> \"Holder\":\n\t\treturn cls()\n";
    replace_build(
        "py-tabs-block",
        HOLDER_TABS,
        "# Build.\ndef build(cls, raw: str) -> \"Holder\":\n\treturn cls()\n",
        built,
    );
    replace_build(
        "py-tabs-def0",
        HOLDER_TABS,
        "# Build.\ndef build(cls, raw: str) -> \"Holder\":\n\t\treturn cls()\n",
        built,
    );
    replace_build(
        "py-tabs-crlf",
        &HOLDER_TABS.replace('\n', "\r\n"),
        "# Build.\ndef build(cls, raw: str) -> \"Holder\":\n\treturn cls()\n",
        built,
    );
}

/// Content whose indentation has no reading that keeps it in the class is refused with the
/// reason, not written somewhere else.
#[test]
fn indentation_that_cannot_be_reconciled_is_blocked_with_the_reason() {
    let root = repository("py-unreconciled", &[(PY_FILE, HOLDER)]);
    for (content, because) in [
        (
            "    def build(cls, raw: str) -> \"Holder\":\n        return cls()\nx = 1\n",
            "indented less",
        ),
        (
            "    def build(cls, raw: str) -> \"Holder\":\n\treturn cls()\n",
            "tabs",
        ),
    ] {
        let answer = edit(&root, "build", "replace_symbol_body", content);
        assert_eq!(status(&answer), "BLOCKED", "{content:?}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{answer:?}");
        assert!(
            text(&answer, "reason").contains(because),
            "the reason must say why ({because}): {answer:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Braced languages and insertions
// ---------------------------------------------------------------------------------------------

const SHAPE: &str = "pub trait Shape {
    fn area(&self) -> f64;

    /// A label.
    #[must_use]
    fn label(&self) -> String {
        format!(\"area={}\", self.area())
    }
}

pub struct Square(pub f64);

impl Shape for Square {
    fn area(&self) -> f64 {
        self.0 * self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The square's area.
    #[test]
    fn square_area() {
        assert!((Square(2.0).area() - 4.0).abs() < f64::EPSILON);
    }
}
";

/// A Rust method written at column zero is indented as one block, and a kept attribute goes at
/// the method's column.
#[test]
fn rust_content_at_column_zero_is_indented_as_one_block() {
    let root = repository("rust-block", &[("src/lib.rs", SHAPE)]);
    let (_, written) = edit_and_apply(
        &root,
        "label",
        "replace_symbol_body",
        "fn label(&self) -> String {\n    let area = self.area();\n    format!(\"area={area}\")\n}",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "    /// A label.\n    #[must_use]\n    fn label(&self) -> String {\n        let area = self.area();\n        format!(\"area={area}\")\n    }\n}\n"
        ),
        "{written}"
    );

    let (_, written) = edit_and_apply(
        &root,
        "square_area",
        "replace_symbol_body",
        "// plain note\nfn square_area() {\n        assert!((Square(3.0).area() - 9.0).abs() < f64::EPSILON);\n    }",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "    // plain note\n    #[test]\n    fn square_area() {\n        assert!((Square(3.0).area() - 9.0).abs() < f64::EPSILON);\n    }\n}\n"
        ),
        "{written}"
    );
    assert_compiles(&root, &["--all-targets"]);
}

/// Content that is already indented after a first line at column zero is not indented twice,
/// and its trailing indentation does not push the declaration it is inserted before.
#[test]
fn insert_before_does_not_indent_indented_lines_twice() {
    let root = repository("rust-insert", &[("src/lib.rs", SHAPE)]);
    let (_, written) = edit_and_apply(
        &root,
        "square_area",
        "insert_before_symbol",
        "/// The label mentions the area.\n    #[test]\n    fn square_label() {\n        assert!(Square(1.0).label().contains(\"area\"));\n    }\n\n    ",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "    use super::*;\n\n    /// The label mentions the area.\n    #[test]\n    fn square_label() {\n        assert!(Square(1.0).label().contains(\"area\"));\n    }\n\n    /// The square's area.\n    #[test]\n    fn square_area() {"
        ),
        "{written}"
    );
    assert_compiles(&root, &["--all-targets"]);
}

/// A JavaScript method and a body-only block written at column zero move to the method's
/// column; the continuation line of a template literal does not.
#[test]
fn javascript_content_at_column_zero_is_indented_as_one_block() {
    let source = "export class Counter {\n    static from(value) {\n        return value\n    }\n\n    twice(value) {\n        return value * 2\n    }\n}\n";
    let root = repository("js-block", &[("scripts/counter.mjs", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "from",
        "replace_symbol_body",
        "static from(value) {\n    const note = `first\nsecond`\n    return value + note.length * 0\n}",
        "scripts/counter.mjs",
    );
    assert!(
        written.contains(
            "    static from(value) {\n        const note = `first\nsecond`\n        return value + note.length * 0\n    }\n\n    twice(value)"
        ),
        "{written}"
    );
    let (_, written) = edit_and_apply(
        &root,
        "twice",
        "replace_symbol_body",
        "{\n    return value + value\n}",
        "scripts/counter.mjs",
    );
    assert!(
        written.contains("    twice(value) {\n        return value + value\n    }\n}\n"),
        "{written}"
    );
}

/// Content identical to the declaration is nothing to apply: `NO_CHANGE`, not a plan the apply
/// step rejects.
#[test]
fn a_replacement_identical_to_the_declaration_is_no_change() {
    let root = repository("no-change", &[("src/lib.rs", SHAPE)]);
    let answer = edit(
        &root,
        "Square",
        "replace_symbol_body",
        "pub struct Square(pub f64);",
    );
    assert_eq!(status(&answer), "NO_CHANGE", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}
