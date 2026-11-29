//! Regressions found by the adversarial check of content placement (890c371): a one-element
//! tuple read as an argument list, kept attributes looked up at the content's unplaced offsets,
//! the owner check meeting the parser's braceless-arrow quirk, a heredoc re-indented, and an
//! insertion without a final line ending joining the declaration's first line.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-placereg-{}-{name}", std::process::id()));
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

// ---------------------------------------------------------------------------------------------
// A one-element tuple is not an argument list
// ---------------------------------------------------------------------------------------------

/// `-> (u32,)` to `-> (u32)` turns `pair().0` into E0610, and `*const (u32,)` to
/// `*const (u32)` changes a field's type: the tokenizer splits `->` into `-` `>`, and `mut` and
/// `const` are keywords, so neither `(` opens a list whose trailing comma means nothing.
#[test]
fn a_one_element_tuple_that_loses_its_comma_is_a_signature_change() {
    let source = "pub fn pair() -> (u32,) {\n    (1,)\n}\n\npub fn user() -> u32 {\n    pair().0\n}\n\npub struct Holder {\n    pub cell: *const (u32,),\n}\n\npub fn read(h: &Holder) -> *const (u32,) {\n    h.cell\n}\n";
    let root = repository("one-tuple", &[("src/lib.rs", source)]);
    let answer = edit(
        &root,
        "pair",
        "replace_symbol_body",
        "pub fn pair() -> (u32) {\n    (1)\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        warnings(&answer).contains(&"SIGNATURE_CHANGED".to_owned()),
        "`-> (u32,)` to `-> (u32)` changes what `pair().0` compiles against: {answer:?}"
    );
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let answer = edit(
        &root,
        "Holder",
        "replace_symbol_body",
        "pub struct Holder {\n    pub cell: *const (u32),\n}",
    );
    assert!(
        warnings(&answer).contains(&"SIGNATURE_CHANGED".to_owned()),
        "`*const (u32,)` to `*const (u32)` changes the field's type: {answer:?}"
    );
}

/// The fix keeps a reformatted parameter list what it was: one parameter with a trailing comma
/// over several lines is the same signature.
#[test]
fn a_reformatted_single_parameter_list_is_still_the_same_signature() {
    let source = "pub fn one(value: u32) -> (u32,) {\n    (value,)\n}\n\npub fn user() -> u32 {\n    one(1).0\n}\n";
    let root = repository("one-param", &[("src/lib.rs", source)]);
    let answer = edit(
        &root,
        "one",
        "replace_symbol_body",
        "pub fn one(\n    value: u32,\n) -> (u32,) {\n    (value + 1,)\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// Kept attributes are read in the placed text
// ---------------------------------------------------------------------------------------------

/// The attribute a replacement repeats after a comment is found in the placed reading, not at the
/// offsets it had in the content as written: no false `ATTRIBUTES_REMOVED`.
#[test]
fn a_repeated_attribute_after_a_comment_is_not_reported_removed() {
    let shape = "pub trait Shape {\n    fn area(&self) -> f64;\n\n    /// A label.\n    #[must_use]\n    fn label(&self) -> String {\n        format!(\"area={}\", self.area())\n    }\n}\n";
    for (name, content) in [
        (
            "rust-doc-attr",
            "/// A new label.\n#[must_use]\nfn label(&self) -> String {\n    format!(\"area={}\", self.area())\n}",
        ),
        (
            "rust-doc-attr-indented",
            "    /// A new label.\n    #[must_use]\n    fn label(&self) -> String {\n        format!(\"area={}\", self.area())\n    }",
        ),
    ] {
        let (answer, written) = planned_and_applied(
            name,
            &[("src/lib.rs", shape)],
            "label",
            "replace_symbol_body",
            content,
            "src/lib.rs",
        );
        assert!(
            answer.get("removedAttributes").is_none(),
            "#[must_use] is repeated and kept: {answer:?}"
        );
        assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
        assert!(
            written.contains(
                "    /// A new label.\n    #[must_use]\n    fn label(&self) -> String {\n        format!"
            ),
            "{written}"
        );
    }

    let holder =
        "class Holder:\n    @classmethod\n    def build(cls, raw):\n        return cls()\n";
    let (answer, written) = planned_and_applied(
        "py-comment-decorator",
        &[("pkg/holder.py", holder)],
        "build",
        "replace_symbol_body",
        "# Build.\n@classmethod\ndef build(cls, raw):\n    return cls()\n",
        "pkg/holder.py",
    );
    assert!(
        written.contains(
            "    # Build.\n    @classmethod\n    def build(cls, raw):\n        return cls()\n"
        ),
        "{written}"
    );
    assert!(
        !warnings(&answer).contains(&"ATTRIBUTES_REMOVED".to_owned())
            && answer.get("removedAttributes").is_none(),
        "the written file keeps @classmethod: {answer:?}"
    );
    assert_eq!(
        owner_of("pkg/holder.py", &written, "build").as_deref(),
        Some("Holder")
    );
}

/// A decorator the content really drops is still reported, after placement too.
#[test]
fn a_dropped_decorator_after_a_comment_is_still_reported() {
    let holder = "class Holder:\n    @classmethod\n    @cache\n    def build(cls, raw):\n        return cls()\n";
    let root = repository("py-dropped-decorator", &[("pkg/holder.py", holder)]);
    let answer = edit(
        &root,
        "build",
        "replace_symbol_body",
        "# Build.\n@classmethod\ndef build(cls, raw):\n    return cls()\n",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        warnings(&answer).contains(&"ATTRIBUTES_REMOVED".to_owned()),
        "{answer:?}"
    );
    assert_eq!(answer.get("removedAttributes"), Some(&json!(["@cache"])));
}

// ---------------------------------------------------------------------------------------------
// The owner check and braceless arrows
// ---------------------------------------------------------------------------------------------

const ARROWS: &str = "export const triple = (value) => value * 3

export function tail() {
    return triple(1)
}

export class K {
    run() {
        return 1
    }
}
";

/// The parser makes `tail` and `K` members of the braceless arrow before them. Another braceless
/// arrow inserted in front of them moves nothing: both stay at the top level of the module.
#[test]
fn inserting_a_braceless_arrow_before_a_declaration_that_follows_one_is_planned() {
    for symbol in ["tail", "K"] {
        let (answer, written) = planned_and_applied(
            &format!("js-arrow-owner-{symbol}"),
            &[("scripts/arrows.mjs", ARROWS)],
            symbol,
            "insert_before_symbol",
            "export const quad = (value) => value * 4\n\n",
            "scripts/arrows.mjs",
        );
        assert_eq!(
            warnings(&answer),
            ["SYNTAX_CHECK_LEXICAL_ONLY"],
            "{answer:?}"
        );
        assert!(
            written.contains(&format!(
                "export const quad = (value) => value * 4\n\nexport {}",
                if symbol == "tail" {
                    "function tail()"
                } else {
                    "class K"
                }
            )),
            "{written}"
        );
    }
}

/// The block comparison still refuses an insertion that really moves the declaration: braces
/// that close the class and open another one put the method in the new class.
#[test]
fn an_insertion_that_moves_a_method_into_another_class_is_blocked() {
    let source = "export class A {\n    first() {\n        return 1\n    }\n\n    second() {\n        return 2\n    }\n}\n";
    let root = repository("js-moved-method", &[("scripts/a.mjs", source)]);
    let answer = edit(
        &root,
        "second",
        "insert_before_symbol",
        "}\n\nexport class Z {\n",
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(
        text(&answer, "reason").contains("moves `second`"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Heredocs keep their lines
// ---------------------------------------------------------------------------------------------

const GREET: &str =
    "#!/bin/bash\nif true; then\n    greet() {\n        echo hi\n    }\nfi\necho done\n";

/// Re-indenting content at column zero for a shell function inside an indented block moves its
/// code, never a heredoc's body or terminator: `EOF` at column 4 would leave the heredoc open to
/// the end of the file.
#[test]
fn a_heredoc_terminator_stays_at_column_zero() {
    let (_, written) = planned_and_applied(
        "bash-heredoc",
        &[("scripts/greet.sh", GREET)],
        "greet",
        "replace_symbol_body",
        "greet() {\n    cat <<EOF\nhello\nEOF\n}",
        "scripts/greet.sh",
    );
    assert_eq!(
        written,
        "#!/bin/bash\nif true; then\n    greet() {\n        cat <<EOF\nhello\nEOF\n    }\nfi\necho done\n"
    );
}

/// The same with CRLF line endings, a quoted marker, and `<<-` with a tab-indented body.
#[test]
fn a_crlf_heredoc_with_a_quoted_marker_keeps_its_lines() {
    let source = GREET.replace('\n', "\r\n");
    let (_, written) = planned_and_applied(
        "bash-heredoc-crlf",
        &[("scripts/greet.sh", &source)],
        "greet",
        "replace_symbol_body",
        "greet() {\n    cat <<'EOF'\n  $raw\nEOF\n    cat <<-END\n\tbody\n\tEND\n}",
        "scripts/greet.sh",
    );
    assert_eq!(
        written,
        "#!/bin/bash\r\nif true; then\r\n    greet() {\r\n        cat <<'EOF'\r\n  $raw\r\nEOF\r\n        cat <<-END\r\n\tbody\r\n\tEND\r\n    }\r\nfi\r\necho done\r\n"
    );
}

// ---------------------------------------------------------------------------------------------
// Content in front of a line start ends its line
// ---------------------------------------------------------------------------------------------

const HOLDER: &str = "class Holder:\n    @classmethod\n    def build(cls, raw):\n        return cls()\n    def other(self):\n        return 2\n";

/// `x = 1` inserted before a decorated method gets its own line: glued to the decorator it was
/// `x = 1    @classmethod`, the matrix product `1 @ classmethod`, and `build` lost its decorator.
#[test]
fn an_insertion_without_a_final_newline_does_not_join_the_declaration_line() {
    let (_, written) = planned_and_applied(
        "py-insert-no-newline",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "insert_before_symbol",
        "x = 1",
        "pkg/holder.py",
    );
    assert!(
        written.contains("class Holder:\n    x = 1\n    @classmethod\n    def build(cls, raw):"),
        "{written}"
    );

    let (_, written) = planned_and_applied(
        "py-insert-no-newline-other",
        &[("pkg/holder.py", HOLDER)],
        "other",
        "insert_before_symbol",
        "y = 2",
        "pkg/holder.py",
    );
    assert!(
        written.contains("        return cls()\n    y = 2\n    def other(self):"),
        "{written}"
    );
    assert_eq!(
        owner_of("pkg/holder.py", &written, "other").as_deref(),
        Some("Holder")
    );
}

/// After a Python block, whose end is a line start, and in a CRLF file the line ending added is
/// the file's own.
#[test]
fn an_insertion_after_a_block_and_in_a_crlf_file_ends_its_line() {
    let (_, written) = planned_and_applied(
        "py-insert-after-no-newline",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "insert_after_symbol",
        "z = 3",
        "pkg/holder.py",
    );
    assert!(
        written.contains("        return cls()\n    z = 3\n    def other(self):"),
        "{written}"
    );

    let crlf = HOLDER.replace('\n', "\r\n");
    let (_, written) = planned_and_applied(
        "py-insert-no-newline-crlf",
        &[("pkg/holder.py", &crlf)],
        "build",
        "insert_before_symbol",
        "x = 1",
        "pkg/holder.py",
    );
    assert!(
        written.contains("class Holder:\r\n    x = 1\r\n    @classmethod\r\n"),
        "{written:?}"
    );
    assert_eq!(
        written.matches('\n').count(),
        written.matches("\r\n").count(),
        "{written:?}"
    );
}

/// A Python replacement without a final line ending ends its line too: the method after it keeps
/// its own line and its class.
#[test]
fn a_python_replacement_without_a_final_newline_keeps_the_next_method() {
    let (_, written) = planned_and_applied(
        "py-replace-no-newline",
        &[("pkg/holder.py", HOLDER)],
        "build",
        "replace_symbol_body",
        "def build(cls, raw):\n    return cls(raw)",
        "pkg/holder.py",
    );
    assert_eq!(
        written,
        "class Holder:\n    @classmethod\n    def build(cls, raw):\n        return cls(raw)\n    def other(self):\n        return 2\n"
    );
    assert_eq!(
        owner_of("pkg/holder.py", &written, "other").as_deref(),
        Some("Holder")
    );
}
