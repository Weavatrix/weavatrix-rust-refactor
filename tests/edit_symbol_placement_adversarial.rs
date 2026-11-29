//! Adversarial checks of how `edit_symbol` places content next to an indented declaration,
//! written independently of the fix's own tests.
//!
//! Each case is a near variant of the evaluation's Python repro (a method left its class when the
//! content opened with a comment and had its `def` at column zero): a nested class, the last item
//! of a file without a final newline, CRLF with tabs, a docstring, a backslash continuation,
//! insertions, Java text blocks, and the plans around a `const fn` and a braceless arrow that the
//! new owner check must not refuse.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-place-{}-{name}", std::process::id()));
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

fn warnings(value: &Value) -> Vec<String> {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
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

/// Plans one edit on a fresh repository, applies it, and returns the answer and the written file.
fn planned_and_applied(
    name: &str,
    files: &[(&str, &str)],
    symbol: &str,
    operation: &str,
    content: &str,
    file: &str,
) -> (Value, String) {
    let root = repository(name, files);
    let answer = edit(&root, symbol, operation, content);
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&root, answer.get("plan").expect("plan"));
    let written = fs::read_to_string(root.join(file)).expect("edited file");
    (answer, written)
}

/// The owner the parser gives the first declaration named `name` in the written file.
fn owner_of(path: &str, written: &str, name: &str) -> Option<String> {
    weavatrix_parse::extract_path(path, written)
        .expect("a parsed file")
        .declarations
        .into_iter()
        .find(|declaration| declaration.name == name)
        .and_then(|declaration| declaration.owner)
}

const NESTED: &str = "def outer():
    class Inner:
        @staticmethod
        def build(raw):
            return raw";

/// The evaluation's shape (a comment, then the `def` at column zero) for a method two levels
/// deep that is also the last item of a file without a final newline.
#[test]
fn a_comment_and_a_column_zero_def_keep_a_nested_last_method_in_its_class() {
    let (_, written) = planned_and_applied(
        "py-nested-last",
        &[("pkg/nested.py", NESTED)],
        "build",
        "replace_symbol_body",
        "# Build.\ndef build(raw):\n    return raw * 2\n",
        "pkg/nested.py",
    );
    assert_eq!(
        written,
        "def outer():\n    class Inner:\n        # Build.\n        @staticmethod\n        def build(raw):\n            return raw * 2\n"
    );
    assert_eq!(
        owner_of("pkg/nested.py", &written, "build").as_deref(),
        Some("Inner")
    );
}

const NESTED_TABS_CRLF: &str = "class Holder:\r\n\tclass Inner:\r\n\t\t@staticmethod\r\n\t\tdef build(raw):\r\n\t\t\treturn raw\r\n\r\n\r\ndef tail():\r\n\treturn 1\r\n";

/// The same content in a tab-indented CRLF file: the method stays in `Inner`, the decorator at
/// its column, and no bare LF is written.
#[test]
fn a_tab_indented_crlf_nested_method_stays_in_its_class() {
    let (_, written) = planned_and_applied(
        "py-nested-tabs-crlf",
        &[("pkg/tabs.py", NESTED_TABS_CRLF)],
        "build",
        "replace_symbol_body",
        "# Build.\ndef build(raw):\n\treturn raw * 2\n",
        "pkg/tabs.py",
    );
    assert!(
        written.contains(
            "\t\t# Build.\r\n\t\t@staticmethod\r\n\t\tdef build(raw):\r\n\t\t\treturn raw * 2\r\n"
        ),
        "{written:?}"
    );
    assert_eq!(
        written.matches('\n').count(),
        written.matches("\r\n").count(),
        "{written:?}"
    );
    assert_eq!(
        owner_of("pkg/tabs.py", &written, "build").as_deref(),
        Some("Inner")
    );
    assert_eq!(owner_of("pkg/tabs.py", &written, "tail"), None);
}

const HOLDER: &str = "class Holder:
    \"\"\"Holds.\"\"\"

    @classmethod
    def build(cls, raw):
        return cls()


def tail():
    return Holder.build(1)
";

/// Re-indenting a dedented block must not change a docstring's value: its continuation lines
/// keep their text exactly.
#[test]
fn a_dedented_block_keeps_its_docstring_text() {
    let (_, written) = planned_and_applied(
        "py-docstring",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "replace_symbol_body",
        "# c\ndef build(cls, raw):\n    \"\"\"Build.\n\n    More text.\n    \"\"\"\n    return cls()\n",
        "pkg/holder.py",
    );
    assert!(
        written.contains(
            "    # c\n    @classmethod\n    def build(cls, raw):\n        \"\"\"Build.\n\n    More text.\n    \"\"\"\n        return cls()\n"
        ),
        "{written}"
    );
    assert_eq!(
        owner_of("pkg/holder.py", &written, "build").as_deref(),
        Some("Holder")
    );
}

/// A backslash continuation in a dedented block is not refused as a line "indented less".
#[test]
fn a_backslash_continuation_in_a_dedented_block_is_placed() {
    let (_, written) = planned_and_applied(
        "py-backslash",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "replace_symbol_body",
        "def build(cls, raw):\n    x = 1 + \\\n        2\n    return cls()\n",
        "pkg/holder.py",
    );
    assert!(
        written.contains(
            "    @classmethod\n    def build(cls, raw):\n        x = 1 + \\\n            2\n        return cls()\n"
        ),
        "{written}"
    );
}

/// Insertions written at column zero next to a method land in its class, comments included.
#[test]
fn column_zero_insertions_next_to_a_method_land_in_its_class() {
    let (_, written) = planned_and_applied(
        "py-insert-before",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "insert_before_symbol",
        "@staticmethod\ndef helper():\n    return 2\n\n",
        "pkg/holder.py",
    );
    assert!(
        written.contains(
            "    @staticmethod\n    def helper():\n        return 2\n\n    @classmethod\n    def build(cls, raw):"
        ),
        "{written}"
    );
    assert_eq!(
        owner_of("pkg/holder.py", &written, "helper").as_deref(),
        Some("Holder")
    );

    let (_, written) = planned_and_applied(
        "py-insert-after",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "insert_after_symbol",
        "\n# helper\ndef helper(self):\n    return 2\n",
        "pkg/holder.py",
    );
    assert!(
        written.contains(
            "        return cls()\n\n    # helper\n    def helper(self):\n        return 2\n\n\ndef tail():"
        ),
        "{written}"
    );
    assert_eq!(
        owner_of("pkg/holder.py", &written, "helper").as_deref(),
        Some("Holder")
    );
}

/// A Java text block's lines are part of its value; only the code around it moves.
#[test]
fn a_java_text_block_keeps_its_lines() {
    let source = "package p;\n\npublic class Greeter {\n    public String greet() {\n        return \"hi\";\n    }\n}\n";
    let (_, written) = planned_and_applied(
        "java-text-block",
        &[("src/main/java/p/Greeter.java", source)],
        "greet",
        "replace_symbol_body",
        "public String greet() {\n    return \"\"\"\n        hello\n          world\n        \"\"\";\n}",
        "src/main/java/p/Greeter.java",
    );
    assert!(
        written.contains(
            "    public String greet() {\n        return \"\"\"\n        hello\n          world\n        \"\"\";\n    }\n}\n"
        ),
        "{written}"
    );
}

const ARROWS: &str = "export const triple = (value) => value * 3

export function tail() {
    return triple(1)
}
";

/// The parser gives `tail` the braceless arrow before it as its owner. Inserting a braced
/// function between them does not change that, so the owner check lets the plan through.
#[test]
fn a_braced_function_inserted_after_a_braceless_arrow_is_planned() {
    let (answer, written) = planned_and_applied(
        "js-braced-insert",
        &[("scripts/arrows.mjs", ARROWS)],
        "tail",
        "insert_before_symbol",
        "export function helper() {\n    return 1\n}\n\n",
        "scripts/arrows.mjs",
    );
    assert_eq!(
        warnings(&answer),
        ["SYNTAX_CHECK_LEXICAL_ONLY"],
        "{answer:?}"
    );
    assert!(
        written.contains(
            "export const triple = (value) => value * 3\n\nexport function helper() {\n    return 1\n}\n\nexport function tail() {"
        ),
        "{written}"
    );
}

/// A `const fn` the parser has no record of: a comment in the content does not make its
/// unchanged signature look changed, and an insertion next to one in an `impl` is complete.
#[test]
fn const_fn_neighbours_stay_complete() {
    let source = "pub const fn const_fn() -> u32 {\n    20\n}\n\npub fn caller() -> u32 {\n    const_fn() + 1\n}\n";
    let (answer, written) = planned_and_applied(
        "rust-const-fn-comment",
        &[("src/lib.rs", source)],
        "const_fn",
        "replace_symbol_body",
        "// note\npub const fn const_fn() -> u32 {\n    21\n}",
        "src/lib.rs",
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        written.starts_with("// note\npub const fn const_fn() -> u32 {\n    21\n}\n"),
        "{written}"
    );

    let source = "pub struct A;\n\nimpl A {\n    pub const fn new() -> Self {\n        A\n    }\n\n    pub fn get(&self) -> u32 {\n        1\n    }\n}\n";
    let (answer, written) = planned_and_applied(
        "rust-const-fn-impl",
        &[("src/lib.rs", source)],
        "get",
        "insert_before_symbol",
        "pub const fn other() -> u32 {\n    2\n}\n\n",
        "src/lib.rs",
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        written.contains(
            "    pub const fn other() -> u32 {\n        2\n    }\n\n    pub fn get(&self) -> u32 {"
        ),
        "{written}"
    );
}

/// Two same-named methods: the bare name stays ambiguous, and the exact id edits only the one it
/// names, inside its own class.
#[test]
fn an_exact_id_edits_only_its_own_same_named_method() {
    let source = "class A:\n    def run(self):\n        return 1\n\n\nclass B:\n    def run(self):\n        return 2\n";
    let root = repository("py-same-named", &[("pkg/ab.py", source)]);
    let answer = edit(
        &root,
        "run",
        "replace_symbol_body",
        "def run(self):\n    return 3\n",
    );
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert_eq!(answer.get("ambiguous"), Some(&json!(true)), "{answer:?}");

    let answer = edit(
        &root,
        "symbol:pkg/ab.py#method:run@7:5",
        "replace_symbol_body",
        "# x\ndef run(self):\n    return 3\n",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&root, answer.get("plan").expect("plan"));
    let written = fs::read_to_string(root.join("pkg/ab.py")).expect("edited file");
    assert_eq!(
        written,
        "class A:\n    def run(self):\n        return 1\n\n\nclass B:\n    # x\n    def run(self):\n        return 3\n"
    );
}

/// An insertion with nothing in it is nothing to apply.
#[test]
fn an_empty_insertion_is_no_change() {
    let root = repository("empty-insert", &[("pkg/holder.py", HOLDER)]);
    let answer = edit(&root, "build", "insert_before_symbol", "");
    assert_eq!(status(&answer), "NO_CHANGE", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}
