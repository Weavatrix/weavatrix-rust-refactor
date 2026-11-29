//! Adversarial checks of `edit_symbol` and `share_method_body` that hold.
//!
//! Each case is a near variant of a gap the evaluation found: another language, CRLF, a nested
//! scope, an attribute or decorator, a multi-line form. They were written independently of the
//! fixes' own tests, so a later change that special-cases those fixtures still meets these.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{NodeKind, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-adv-{}-{name}", std::process::id()));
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

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), tool, arguments)
        .expect("declared tool")
}

fn edit(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    call(
        root,
        "edit_symbol",
        &json!({"symbol": symbol, "operation": operation, "content": content}),
    )
}

/// The `before` text of the first edit of a planned answer.
fn first_before(answer: &Value) -> String {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| file.get("edits"))
        .and_then(Value::as_array)
        .and_then(|edits| edits.first())
        .and_then(|edit| edit.get("before"))
        .and_then(Value::as_str)
        .map_or_else(
            || panic!("one edit expected: {answer:?}"),
            ToOwned::to_owned,
        )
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

fn bare_lf(text: &str) -> usize {
    text.matches('\n').count() - text.matches("\r\n").count()
}

// ---------------------------------------------------------------------------------------------
// edit_symbol
// ---------------------------------------------------------------------------------------------

#[test]
fn insert_before_an_indented_crlf_test_lands_above_its_doc_and_attribute() {
    let source = "pub fn value() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    /// Doc.\n    #[test]\n    fn existing() {\n        assert_eq!(value(), 1);\n    }\n}\n"
        .replace('\n', "\r\n");
    let root = repository("crlf-test", &[("src/lib.rs", &source)]);
    let (answer, written) = edit_and_apply(
        &root,
        "existing",
        "insert_before_symbol",
        "#[test]\nfn added() {\n    assert_eq!(value(), 1);\n}\n\n",
        "src/lib.rs",
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        written.contains(
            "    #[test]\r\n    fn added() {\r\n        assert_eq!(value(), 1);\r\n    }\r\n\r\n    /// Doc.\r\n    #[test]\r\n    fn existing()"
        ),
        "{written:?}"
    );
    assert_eq!(bare_lf(&written), 0, "{written:?}");
    assert_compiles(&root, &["--all-targets"]);
}

#[test]
fn insert_before_a_decorated_python_method_in_a_crlf_file_lands_above_its_comment() {
    let source = "import functools\r\n\r\n\r\nclass A:\r\n    # Cached.\r\n    @functools.cache\r\n    def m(self):\r\n        return 1\r\n";
    let root = repository("crlf-py", &[("pkg/a.py", source)]);
    let (answer, written) = edit_and_apply(
        &root,
        "m",
        "insert_before_symbol",
        "def helper(self):\n    return 0\n\n",
        "pkg/a.py",
    );
    assert!(
        written.contains(
            "class A:\r\n    def helper(self):\r\n        return 0\r\n\r\n    # Cached.\r\n    @functools.cache\r\n    def m(self):"
        ),
        "{written:?}"
    );
    assert_eq!(bare_lf(&written), 0, "{written:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        warnings(&answer).contains(&"SYNTAX_CHECK_LEXICAL_ONLY".to_owned()),
        "{answer:?}"
    );
}

const RUST_MODIFIERS: &str = "pub unsafe extern \"C\" fn both() -> u32 {
    5
}

#[unsafe(no_mangle)]
pub extern \"system\" fn sys() -> u32 {
    6
}

pub mod a {
    pub(in crate::a) async unsafe fn inner() -> u32 {
        1
    }

    /// Doc.
    pub(super) const fn konst() -> u32 {
        2
    }
}
";

#[test]
fn rust_modifier_variants_belong_to_the_declaration() {
    let root = repository("modifiers", &[("src/lib.rs", RUST_MODIFIERS)]);
    let answer = edit(
        &root,
        "both",
        "replace_symbol_body",
        "pub unsafe extern \"C\" fn both() -> u32 {\n    50\n}",
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        first_before(&answer).starts_with("pub unsafe extern \"C\" fn both()"),
        "{answer:?}"
    );
    let answer = edit(
        &root,
        "inner",
        "replace_symbol_body",
        "pub(in crate::a) async unsafe fn inner() -> u32 {\n        10\n    }",
    );
    assert!(
        first_before(&answer).starts_with("pub(in crate::a) async unsafe fn inner()"),
        "{answer:?}"
    );
    let (_, written) = edit_and_apply(
        &root,
        "sys",
        "insert_before_symbol",
        "pub fn first() -> u32 {\n    0\n}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "pub fn first() -> u32 {\n    0\n}\n\n#[unsafe(no_mangle)]\npub extern \"system\" fn sys()"
        ),
        "{written}"
    );
    let (_, written) = edit_and_apply(
        &root,
        "konst",
        "insert_before_symbol",
        "pub fn second() -> u32 {\n    0\n}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "    pub fn second() -> u32 {\n        0\n    }\n\n    /// Doc.\n    pub(super) const fn konst()"
        ),
        "{written}"
    );
    assert_compiles(&root, &[]);
}

#[test]
fn insert_after_a_method_with_a_trailing_comment_stays_in_its_impl() {
    let source = "pub struct S;\n\nimpl S {\n    /// One.\n    pub fn one(&self) -> u32 {\n        1\n    } // end one\n\n    pub fn two(&self) -> u32 {\n        2\n    }\n}\n";
    let root = repository("trailing-method", &[("src/lib.rs", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "one",
        "insert_after_symbol",
        "\n\n/// Three.\npub fn three(&self) -> u32 {\n    3\n}",
        "src/lib.rs",
    );
    assert!(
        written.contains(
            "    } // end one\n\n    /// Three.\n    pub fn three(&self) -> u32 {\n        3\n    }\n\n    pub fn two"
        ),
        "{written}"
    );
    assert_compiles(&root, &[]);
}

#[test]
fn lexically_gated_languages_are_never_complete_and_unbalanced_results_are_blocked() {
    let python = "def add(a, b):\n    return a + b\n\n\ndef tail():\n    return add(1, 2)\n";
    let root = repository("gate-py", &[("pkg/m.py", python)]);
    for (operation, content) in [
        ("replace_symbol_body", "def add(a, b):\n    return a +* b\n"),
        ("insert_after_symbol", "\n\n@functools.cache\n"),
    ] {
        let answer = edit(&root, "add", operation, content);
        assert_eq!(status(&answer), "PLANNED", "{answer:?}");
        assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
        assert!(
            warnings(&answer).contains(&"SYNTAX_CHECK_LEXICAL_ONLY".to_owned()),
            "{answer:?}"
        );
    }
    let typescript = "export function add(a: number, b: number): number {\n  return a + b\n}\n";
    let root = repository("gate-ts", &[("scripts/a.ts", typescript)]);
    let answer = edit(
        &root,
        "add",
        "replace_symbol_body",
        "export function add(a: number, b: number): number {\n  return a +* b\n}",
    );
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    let answer = edit(
        &root,
        "add",
        "replace_symbol_body",
        "export function add(a: number, b: number): number {\n  return a + b\n",
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn bodyless_typescript_variants_end_at_their_own_line() {
    let nested = "export abstract class Base {\n  abstract load(): Promise<Array<number>>\n  other(): number {\n    return 1\n  }\n}\n";
    let root = repository("bodyless-nested", &[("scripts/a.ts", nested)]);
    let answer = edit(
        &root,
        "load",
        "replace_symbol_body",
        "abstract load(): Promise<Array<string>>",
    );
    assert_eq!(
        first_before(&answer),
        "abstract load(): Promise<Array<number>>"
    );
    // The line break after the closed type argument list ends the signature: a proven end.
    assert!(
        !warnings(&answer).contains(&"DECLARATION_END_UNPROVEN".to_owned()),
        "{answer:?}"
    );

    let overloads = "export class A {\n  f(x: string): string\n  f(x: number): number\n  f(x: any): any {\n    return x\n  }\n}\n";
    let root = repository("bodyless-overload", &[("scripts/a.ts", overloads)]);
    let answer = edit(
        &root,
        "symbol:scripts/a.ts#method:f@2:3",
        "replace_symbol_body",
        "f(x: string): number",
    );
    assert_eq!(first_before(&answer), "f(x: string): string");

    let abstract_then_arrow = "export abstract class Base {\n  abstract run(): void\n  handler = (x: number) => {\n    return x + 1\n  }\n  other(): number {\n    return 1\n  }\n}\n";
    let root = repository(
        "bodyless-after",
        &[("scripts/probe.ts", abstract_then_arrow)],
    );
    let (_, written) = edit_and_apply(
        &root,
        "run",
        "insert_after_symbol",
        "\n  abstract stop(): void",
        "scripts/probe.ts",
    );
    assert!(
        written.contains(
            "  abstract run(): void\n  abstract stop(): void\n  handler = (x: number) => {\n    return x + 1\n  }"
        ),
        "{written}"
    );
}

#[test]
fn a_javascript_arrow_property_body_is_replaced_and_a_field_shadowed_method_is_refused() {
    let source = "export class PA {\n  #x = 0\n  incA(step = 1) {\n    this.#x += step\n  }\n}\n\nexport class Base {\n  handler = (x) => {\n    return x + 1\n  }\n  other() {\n    return 1\n  }\n}\n";
    let root = repository("js-classes", &[("scripts/classes.mjs", source)]);
    let answer = edit(&root, "incA", "replace_symbol_body", "{\n    return 0\n  }");
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let (answer, written) = edit_and_apply(
        &root,
        "handler",
        "replace_symbol_body",
        "{\n    return 0\n  }",
        "scripts/classes.mjs",
    );
    assert_eq!(text(&answer, "scope"), "body", "{answer:?}");
    assert!(
        written.contains("  handler = (x) => {\n    return 0\n  }\n  other() {"),
        "{written}"
    );
}

#[test]
fn a_typescript_object_literal_return_type_is_not_taken_for_the_body() {
    let source = "export function f(): { x: number } {\n  return { x: 1 }\n}\n\nexport function g(): number {\n  return 1\n}\n";
    let root = repository("ts-object-return", &[("scripts/a.ts", source)]);
    let (answer, written) = edit_and_apply(
        &root,
        "f",
        "replace_symbol_body",
        "{\n  return { x: 2 }\n}",
        "scripts/a.ts",
    );
    assert_eq!(text(&answer, "scope"), "body", "{answer:?}");
    assert!(
        written.starts_with("export function f(): { x: number } {\n  return { x: 2 }\n}\n\n"),
        "{written}"
    );
}

#[test]
fn a_top_level_name_shared_with_a_test_module_helper_is_not_a_duplicate() {
    let source = "pub fn keep() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    fn helper() -> u32 {\n        2\n    }\n\n    #[test]\n    fn t() {\n        assert_eq!(helper(), 2);\n    }\n}\n";
    let root = repository("nested-name", &[("src/lib.rs", source)]);
    let (answer, _) = edit_and_apply(
        &root,
        "keep",
        "insert_after_symbol",
        "\n\npub fn helper() -> u32 {\n    3\n}",
        "src/lib.rs",
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_compiles(&root, &["--all-targets"]);
}

#[test]
fn a_whole_struct_replacement_that_drops_a_used_field_is_partial() {
    let root = repository(
        "struct-whole",
        &[
            ("src/lib.rs", "pub mod shapes;\npub mod user;\n"),
            (
                "src/shapes.rs",
                "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n",
            ),
            (
                "src/user.rs",
                "use crate::shapes::Point;\n\npub fn sum(p: &Point) -> u32 {\n    p.x + p.y\n}\n",
            ),
        ],
    );
    let answer = edit(
        &root,
        "Point",
        "replace_symbol_body",
        "pub struct Point {\n    pub x: u32,\n}",
    );
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        format!("{:?}", answer.get("uncertainReferences")).contains("src/user.rs"),
        "{answer:?}"
    );
}

#[test]
fn an_allman_javascript_function_is_replaced_whole() {
    let source = "export function f(a)\n{\n  return a\n}\n\nexport function g() {\n  return 1\n}\n";
    let root = repository("js-allman", &[("scripts/a.mjs", source)]);
    let answer = edit(
        &root,
        "f",
        "replace_symbol_body",
        "export function f(a)\n{\n  return a + 1\n}",
    );
    assert_eq!(
        first_before(&answer),
        "export function f(a)\n{\n  return a\n}"
    );
}

#[test]
fn an_ambiguous_python_method_name_lists_its_candidates() {
    let source = "class A:\n    def area(self):\n        return 1\n\n\nclass B:\n    def area(self):\n        return 2\n";
    let root = repository("ambiguous-py", &[("pkg/shapes.py", source)]);
    let answer = edit(&root, "area", "insert_after_symbol", "\n");
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert_eq!(
        answer.get("ambiguous").and_then(Value::as_bool),
        Some(true),
        "{answer:?}"
    );
    assert_eq!(
        answer.get("candidateCount").and_then(Value::as_u64),
        Some(2),
        "{answer:?}"
    );
}

/// The round-trip test of a non-ASCII file now inserts at the top of the file, where byte and
/// UTF-16 columns agree. This one keeps an insertion after multi-byte text on the same line.
#[test]
fn an_insertion_after_multi_byte_text_on_the_same_line_lands_at_the_declaration() {
    let source = "pub const S: &str = \"naïve café\"; pub fn one() -> u32 {\n    1\n}\n";
    let root = repository("utf16-before", &[("src/lib.rs", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "one",
        "insert_before_symbol",
        "#[inline] ",
        "src/lib.rs",
    );
    assert_eq!(
        written,
        "pub const S: &str = \"naïve café\"; #[inline] pub fn one() -> u32 {\n    1\n}\n"
    );
}

// ---------------------------------------------------------------------------------------------
// share_method_body
// ---------------------------------------------------------------------------------------------

fn share(root: &Path, file: &str, label: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state();
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind == NodeKind::Method
                && node.label.trim_end_matches("()") == label
                && node.span.as_ref().is_some_and(|span| span.file == file)
        })
        .map_or_else(
            || panic!("missing method {label} in {file}"),
            |node| node.id.as_str().to_owned(),
        );
    RefactorSession::read_only()
        .call(state, "share_method_body", &json!({"symbol": id}))
        .expect("declared tool")
}

fn plan_text(answer: &Value) -> String {
    format!("{:?}", answer.get("plan"))
}

fn two_types(field: &str, receiver: &str, ret: &str, body: &str, impl_cfg: &str) -> [String; 2] {
    ["A", "B"].map(|name| {
        format!(
            "pub struct {name} {{\n    {field}\n}}\n\n{impl_cfg}impl {name} {{\n    pub fn run({receiver}){ret} {{\n        {body}\n    }}\n}}\n"
        )
    })
}

#[test]
fn helpers_for_cfg_test_impls_in_two_files_are_placed_under_the_same_cfg() {
    let [a, b] = two_types(
        "pub w: u32,\n    pub h: u32,",
        "&self",
        " -> u32",
        "self.w * self.h",
        "#[cfg(test)]\n",
    );
    let root = repository(
        "share-cfg",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", &a),
            ("src/b.rs", &b),
        ],
    );
    let answer = share(&root, "src/b.rs", "run");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        plan_text(&answer).contains("#[cfg(test)]\\npub(crate) fn run_of("),
        "{answer:?}"
    );
    apply(&root, answer.get("plan").expect("plan"));
    assert_compiles(&root, &[]);
    assert_compiles(&root, &["--all-targets"]);
}

#[test]
fn a_mut_self_family_borrows_a_non_copy_field_mutably() {
    let [a, b] = two_types("pub s: String,", "&mut self", "", "self.s.push('!')", "");
    let root = repository("share-mut", &[("src/lib.rs", &format!("{a}\n{b}"))]);
    let answer = share(&root, "src/lib.rs", "run");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let plan = plan_text(&answer);
    assert!(plan.contains("run_of(&mut self.s)"), "{plan}");
    assert!(plan.contains("s: &mut String"), "{plan}");
    apply(&root, answer.get("plan").expect("plan"));
    assert_compiles(&root, &[]);
}

#[test]
fn a_non_copy_field_read_by_value_is_refused() {
    let [a, b] = two_types("pub s: String,", "&self", " -> String", "self.s", "");
    let root = repository("share-move", &[("src/lib.rs", &format!("{a}\n{b}"))]);
    let answer = share(&root, "src/lib.rs", "run");
    assert_eq!(status(&answer), "NO_EDITS", "{answer:?}");
    assert!(
        format!("{:?}", answer.get("kept")).contains("move"),
        "{answer:?}"
    );
}

#[test]
fn a_generic_field_type_is_refused() {
    let source = "pub struct A<T> {\n    pub v: Vec<T>,\n}\n\nimpl<T> A<T> {\n    pub fn count(&self) -> usize {\n        self.v.len()\n    }\n}\n\npub struct B<T> {\n    pub v: Vec<T>,\n}\n\nimpl<T> B<T> {\n    pub fn count(&self) -> usize {\n        self.v.len()\n    }\n}\n";
    let root = repository("share-generic", &[("src/lib.rs", source)]);
    let answer = share(&root, "src/lib.rs", "count");
    assert_eq!(status(&answer), "NO_EDITS", "{answer:?}");
}

#[test]
fn a_crlf_cross_file_family_stays_rustfmt_clean() {
    let [a, b] = two_types(
        "pub w: u32,\n    pub h: u32,",
        "&self",
        " -> u32",
        "self.w * self.h",
        "",
    )
    .map(|text| text.replace('\n', "\r\n"));
    let root = repository(
        "share-crlf",
        &[
            ("src/lib.rs", "pub mod a;\r\npub mod b;\r\n"),
            ("src/a.rs", &a),
            ("src/b.rs", &b),
        ],
    );
    let answer = share(&root, "src/b.rs", "run");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&root, answer.get("plan").expect("plan"));
    for file in ["src/a.rs", "src/b.rs"] {
        let written = fs::read_to_string(root.join(file)).expect("edited");
        assert_eq!(bare_lf(&written), 0, "{file}: {written:?}");
    }
    let output = Command::new("rustfmt")
        .args(["--edition", "2024", "--check"])
        .arg(root.join("src/a.rs"))
        .arg(root.join("src/b.rs"))
        .output()
        .expect("rustfmt");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_compiles(&root, &[]);
}
