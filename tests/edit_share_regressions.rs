//! `edit_symbol` and `share_method_body` on the near variants an adversarial verification found
//! after the first P0 pass: each plan either refuses with a reason or, once applied, still
//! compiles and keeps what the code meant.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{NodeKind, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-regress-{}-{name}", std::process::id()));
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

/// `cargo check` of a fixture: whether it passed, and its output.
fn cargo_check(root: &Path, extra: &[&str], rustflags: Option<&str>) -> (bool, String) {
    let mut command = Command::new("cargo");
    command
        .args(["check", "--offline", "--quiet"])
        .args(extra)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"));
    if let Some(flags) = rustflags {
        command.env("RUSTFLAGS", flags);
    }
    let output = command.output().expect("cargo check");
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

fn assert_compiles(root: &Path, extra: &[&str]) {
    let (ok, log) = cargo_check(root, extra, None);
    assert!(ok, "{log}");
}

// ---------------------------------------------------------------------------------------------
// edit_symbol
// ---------------------------------------------------------------------------------------------

const TS_RETURN_ON_NEXT_LINE: &str = "export function load(a: number):
  Promise<number> {
  return Promise.resolve(a)
}

export function after(): number {
  return 2
}
";

/// A TypeScript function whose return type starts on the next line is not a bodyless signature:
/// the replacement covers the whole function and an insertion after it lands after its body.
#[test]
fn a_typescript_return_type_on_the_next_line_is_not_a_bodyless_signature() {
    let whole =
        "export function load(a: number):\n  Promise<number> {\n  return Promise.resolve(a)\n}";
    let root = repository("ts-next-line", &[("scripts/a.ts", TS_RETURN_ON_NEXT_LINE)]);
    let answer = edit(
        &root,
        "load",
        "replace_symbol_body",
        "export function load(a: number): Promise<number> {\n  return Promise.resolve(a + 1)\n}",
    );
    assert_eq!(first_before(&answer), whole, "{answer:?}");
    assert!(
        !warnings(&answer).contains(&"DECLARATION_END_UNPROVEN".to_owned()),
        "{answer:?}"
    );

    let answer = edit(&root, "load", "replace_symbol_body", "{\n  return a\n}");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "scope"), "body", "{answer:?}");

    let (_, written) = edit_and_apply(
        &root,
        "load",
        "insert_after_symbol",
        "\n\nexport function mid(): number {\n  return 3\n}",
        "scripts/a.ts",
    );
    assert!(
        written.contains("  return Promise.resolve(a)\n}\n\nexport function mid()"),
        "{written}"
    );
}

const SHAPES: &str = "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n\npub enum Mode {\n    A,\n    B,\n}\n";

const USER: &str = "use crate::shapes::{Mode, Point};

pub fn sum(p: &Point) -> u32 {
    p.x + p.y
}

pub fn code(m: &Mode) -> u32 {
    match m {
        Mode::A => 1,
        Mode::B => 2,
    }
}
";

fn shapes_repository(name: &str) -> PathBuf {
    repository(
        name,
        &[
            ("src/lib.rs", "pub mod shapes;\npub mod user;\n"),
            ("src/shapes.rs", SHAPES),
            ("src/user.rs", USER),
        ],
    )
}

/// For a struct or enum the body is its shape: a `{ ... }` replacement that drops a field or a
/// variant used elsewhere is checked against its users like a whole-declaration one.
#[test]
fn a_body_only_change_to_a_type_is_checked_against_its_users() {
    for (symbol, body) in [("Point", "{\n    pub x: u32,\n}"), ("Mode", "{\n    A,\n}")] {
        let root = shapes_repository(&format!("type-body-{symbol}"));
        let answer = edit(&root, symbol, "replace_symbol_body", body);
        assert_eq!(status(&answer), "PLANNED", "{answer:?}");
        assert_eq!(text(&answer, "scope"), "body", "{answer:?}");
        assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
        assert!(
            warnings(&answer).contains(&"SIGNATURE_CHANGED".to_owned()),
            "{answer:?}"
        );
        assert!(
            format!("{:?}", answer.get("uncertainReferences")).contains("src/user.rs"),
            "{symbol}: {answer:?}"
        );
    }
}

/// A body-only replacement that keeps a type's shape (only whitespace differs) changes nothing
/// its users see.
#[test]
fn a_body_only_reformat_of_a_type_stays_complete() {
    let root = shapes_repository("type-body-same");
    let answer = edit(
        &root,
        "Point",
        "replace_symbol_body",
        "{ pub x: u32, pub y: u32, }",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
}

/// Content that opens with a doc or plain comment replaces the old comments only; the attached
/// attributes (`#[cfg(test)]`, `#[derive]`, `#[test]`) stay between it and the declaration.
#[test]
fn a_doc_comment_in_the_content_keeps_the_attributes() {
    let source = "#[cfg(test)]\nuse std::collections::BTreeMap;\n\npub fn keep() -> u32 {\n    1\n}\n\n#[cfg(test)]\n/// Test only.\nfn test_helper() -> BTreeMap<u32, u32> {\n    BTreeMap::new()\n}\n";
    let root = repository("doc-keeps-cfg", &[("src/lib.rs", source)]);
    let (answer, written) = edit_and_apply(
        &root,
        "test_helper",
        "replace_symbol_body",
        "/// Builds an empty map.\nfn test_helper() -> BTreeMap<u32, u32> {\n    BTreeMap::new()\n}",
        "src/lib.rs",
    );
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        written.contains("/// Builds an empty map.\n#[cfg(test)]\nfn test_helper()"),
        "{written}"
    );
    assert!(!written.contains("/// Test only."), "{written}");
    assert_compiles(&root, &[]);

    let source = "#[derive(Debug, Clone)]\n/// A point.\npub struct Point {\n    pub x: u32,\n}\n\npub fn show(p: &Point) -> String {\n    format!(\"{p:?}\")\n}\n";
    let root = repository("doc-keeps-derive", &[("src/lib.rs", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "Point",
        "replace_symbol_body",
        "/// A point in one dimension.\npub struct Point {\n    pub x: u32,\n}",
        "src/lib.rs",
    );
    assert!(
        written
            .contains("/// A point in one dimension.\n#[derive(Debug, Clone)]\npub struct Point"),
        "{written}"
    );
    assert_compiles(&root, &[]);

    let source = "pub fn value() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn checks_value() {\n        assert_eq!(value(), 1);\n    }\n}\n";
    let root = repository("doc-keeps-test", &[("src/lib.rs", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "checks_value",
        "replace_symbol_body",
        "/// Value is one.\n    fn checks_value() {\n        assert_eq!(value(), 1);\n    }",
        "src/lib.rs",
    );
    assert!(
        written.contains("    /// Value is one.\n    #[test]\n    fn checks_value() {"),
        "{written}"
    );
    assert_compiles(&root, &["--all-targets"]);
}

/// Content that opens with attributes replaces the old attributes and keeps the old docs; each
/// attribute it drops is reported and the plan is not complete.
#[test]
fn attributes_in_the_content_replace_the_old_ones_and_report_what_they_drop() {
    let source =
        "/// Doubles.\n#[inline]\n#[must_use]\npub fn double(x: u32) -> u32 {\n    x * 2\n}\n";
    let root = repository("attributes-replace", &[("src/lib.rs", source)]);
    let (answer, written) = edit_and_apply(
        &root,
        "double",
        "replace_symbol_body",
        "#[must_use]\npub fn double(x: u32) -> u32 {\n    x + x\n}",
        "src/lib.rs",
    );
    assert!(
        written.contains("/// Doubles.\n#[must_use]\npub fn double(x: u32) -> u32 {\n    x + x\n}"),
        "{written}"
    );
    assert!(!written.contains("#[inline]"), "{written}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert!(
        warnings(&answer).contains(&"ATTRIBUTES_REMOVED".to_owned()),
        "{answer:?}"
    );
    assert_eq!(
        answer.get("removedAttributes"),
        Some(&json!(["#[inline]"])),
        "{answer:?}"
    );
}

/// A `#` comment at the head of Python content keeps the function's decorators; a decorator in
/// the content replaces them and names the one it drops.
#[test]
fn a_comment_in_python_content_keeps_the_decorators() {
    let source = "import functools\n\n\n@functools.lru_cache(maxsize=None)\ndef cached(x):\n    return x * 2\n\n\ndef tail():\n    return cached(1)\n";
    let root = repository("comment-keeps-decorator", &[("pkg/mod.py", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "cached",
        "replace_symbol_body",
        "# Doubles x.\ndef cached(x):\n    return x + x\n",
        "pkg/mod.py",
    );
    assert!(
        written.contains(
            "# Doubles x.\n@functools.lru_cache(maxsize=None)\ndef cached(x):\n    return x + x\n"
        ),
        "{written}"
    );

    let root = repository("decorator-replaces", &[("pkg/mod.py", source)]);
    let answer = edit(
        &root,
        "cached",
        "replace_symbol_body",
        "@functools.cache\ndef cached(x):\n    return x + x\n",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        answer.get("removedAttributes"),
        Some(&json!(["@functools.lru_cache(maxsize=None)"])),
        "{answer:?}"
    );
}

/// A replacement whose content also declares a name the file already declares is not complete
/// (it would not compile: E0428).
#[test]
fn a_replacement_that_redeclares_an_existing_name_is_not_complete() {
    let source = "pub fn keep() -> u32 {\n    1\n}\n\npub fn target() -> u32 {\n    2\n}\n";
    let root = repository("replace-duplicate", &[("src/lib.rs", source)]);
    let answer = edit(
        &root,
        "target",
        "replace_symbol_body",
        "pub fn target() -> u32 {\n    keep() + 1\n}\n\npub fn keep() -> u32 {\n    9\n}",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "PARTIAL", "{answer:?}");
    assert_eq!(answer.get("alreadyDeclared"), Some(&json!(["keep"])));

    let answer = edit(
        &root,
        "target",
        "replace_symbol_body",
        "pub fn target() -> u32 {\n    keep() + 1\n}",
    );
    assert_eq!(
        text(&answer, "completeness"),
        "COMPLETE",
        "the replaced declaration itself is no duplicate: {answer:?}"
    );
}

/// Re-indenting column-zero content leaves the continuation lines of a multi-line string literal
/// where they are, so the literal's value does not change.
#[test]
fn reindenting_content_keeps_multi_line_string_literals() {
    let source = "pub fn value() -> &'static str {\n    \"a\"\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn existing() {\n        assert_eq!(value(), \"a\");\n    }\n}\n";
    let root = repository("reindent-literal", &[("src/lib.rs", source)]);
    let (_, written) = edit_and_apply(
        &root,
        "existing",
        "insert_before_symbol",
        "#[test]\nfn multi() {\n    let text = \"first\nsecond\";\n    assert_eq!(text.len(), 12);\n}\n\n",
        "src/lib.rs",
    );
    assert!(
        written.contains("    #[test]\n    fn multi() {\n        let text = \"first\nsecond\";\n"),
        "{written}"
    );
    assert_compiles(&root, &["--all-targets"]);
}

/// The parser's spurious `unsafe` declaration of a `const unsafe fn` is no duplicate.
#[test]
fn const_unsafe_insertions_are_not_false_duplicates() {
    let source = "/// Doc.\npub(crate) const unsafe fn modded(x: u32) -> u32 {\n    x\n}\n";
    let root = repository("const-unsafe-dup", &[("src/lib.rs", source)]);
    let answer = edit(
        &root,
        "modded",
        "insert_before_symbol",
        "pub const unsafe fn other(x: u32) -> u32 {\n    x\n}\n\n",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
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

/// The fixture compiles, and the family is refused with a reason that mentions `because`.
fn refused(root: &Path, file: &str, label: &str, because: &str) {
    let (ok, log) = cargo_check(root, &[], None);
    assert!(ok, "the fixture itself must compile: {log}");
    let answer = share(root, file, label);
    assert_eq!(status(&answer), "NO_EDITS", "{answer:?}");
    assert!(
        format!("{:?}", answer.get("kept")).contains(because),
        "the refusal must say why ({because}): {answer:?}"
    );
}

/// The fixture compiles, the family is planned, and the applied plan still compiles. Returns
/// the plan's text.
fn planned_and_compiles(root: &Path, file: &str, label: &str, extra: &[&str]) -> String {
    let (ok, log) = cargo_check(root, extra, None);
    assert!(ok, "the fixture itself must compile: {log}");
    let answer = share(root, file, label);
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(root, answer.get("plan").expect("plan"));
    let (ok, log) = cargo_check(root, extra, None);
    assert!(ok, "plan {:?}\n{log}", answer.get("plan"));
    format!("{:?}", answer.get("plan"))
}

fn same_impl_twice(header: &str, fields: &str, signature: &str, body: &str) -> String {
    ["A", "B"]
        .map(|name| {
            let header = header.replace("{T}", name);
            format!(
                "pub struct {name}{fields}\n\n{header} {{\n    {signature} {{\n        {body}\n    }}\n}}\n"
            )
        })
        .join("\n")
}

/// A method that returns a borrow and reads two fields through `&` gets a helper that ties both
/// and the returned borrow to one declared lifetime (no E0106).
#[test]
fn a_reference_return_with_two_borrowed_fields_declares_its_lifetime() {
    let source = same_impl_twice(
        "impl {T}",
        " {\n    pub a: String,\n    pub b: String,\n}",
        "pub fn pick(&self) -> &str",
        "self.a.as_str().max(self.b.as_str())",
    );
    let root = repository("share-e0106", &[("src/lib.rs", &source)]);
    let plan = planned_and_compiles(&root, "src/lib.rs", "pick", &[]);
    assert!(
        plan.contains("fn pick_of<'a>(a: &'a String, b: &'a String) -> &'a str"),
        "{plan}"
    );
}

/// Two `&'static str` fields passed by value give the helper no borrowed input to tie the
/// returned borrow to, so the family is refused.
#[test]
fn a_reference_return_with_no_borrowed_field_is_refused() {
    let source = same_impl_twice(
        "impl {T}",
        " {\n    pub a: &'static str,\n    pub b: &'static str,\n}",
        "pub fn pick(&self) -> &str",
        "self.a.max(self.b)",
    );
    let root = repository("share-e0106-static", &[("src/lib.rs", &source)]);
    refused(&root, "src/lib.rs", "pick", "borrow");
}

/// A `Copy` field the body calls a method on from `&mut self` may be changed by that call: it is
/// borrowed mutably, so the change still reaches `self.c`.
#[test]
fn a_copy_field_mutated_through_a_method_is_borrowed_mutably() {
    let source = same_impl_twice(
        "impl {T}",
        " {\n    pub c: char,\n}",
        "pub fn up(&mut self)",
        "self.c.make_ascii_uppercase()",
    );
    let root = repository("share-copy-mut", &[("src/lib.rs", &source)]);
    let plan = planned_and_compiles(&root, "src/lib.rs", "up", &[]);
    assert!(plan.contains("up_of(&mut self.c)"), "{plan}");
    assert!(plan.contains("c: &mut char"), "{plan}");
}

/// A field typed with its struct's lifetime (`&'a str`) is refused: a free helper cannot name
/// `'a` (E0261).
#[test]
fn a_field_typed_with_the_struct_lifetime_is_refused() {
    let source = same_impl_twice(
        "impl {T}<'_>",
        "<'a> {\n    pub s: &'a str,\n}",
        "pub fn size(&self) -> usize",
        "self.s.len()",
    );
    let root = repository("share-lifetime", &[("src/lib.rs", &source)]);
    refused(&root, "src/lib.rs", "size", "lifetime");
}

/// `Self::Out` means a different type in every impl and nothing in a free helper (E0433).
#[test]
fn a_self_associated_return_type_is_refused() {
    let source = format!(
        "pub trait Shape {{\n    type Out;\n    fn area(&self) -> Self::Out;\n}}\n\n{}",
        same_impl_twice(
            "impl Shape for {T}",
            " {\n    pub w: u32,\n    pub h: u32,\n}",
            "type Out = u32;\n    fn area(&self) -> Self::Out",
            "self.w * self.h",
        )
    );
    let root = repository("share-self-out", &[("src/lib.rs", &source)]);
    refused(&root, "src/lib.rs", "area", "Self");
}

fn two_area_files() -> (String, String) {
    let types = same_impl_twice(
        "impl {T}",
        " {\n    pub w: u32,\n    pub h: u32,\n}",
        "pub fn area(&self) -> u32",
        "self.w * self.h",
    );
    let (a, b) = types.split_at(types.find("pub struct B").expect("B"));
    (a.to_owned(), b.to_owned())
}

/// A module gated by `#[cfg(test)] pub mod a;` in its parent, or by an inner `#![cfg(test)]`, is
/// compiled under a cfg the ungated module is not: no one place fits the helper.
#[test]
fn module_level_cfg_is_compared_across_files() {
    let (a, b) = two_area_files();
    let root = repository(
        "share-mod-cfg",
        &[
            ("src/lib.rs", "#[cfg(test)]\npub mod a;\npub mod b;\n"),
            ("src/a.rs", &a),
            ("src/b.rs", &b),
        ],
    );
    refused(&root, "src/b.rs", "area", "cfg");

    let gated = format!("#![cfg(test)]\n\n{a}");
    let root = repository(
        "share-inner-cfg",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", &gated),
            ("src/b.rs", &b),
        ],
    );
    refused(&root, "src/b.rs", "area", "cfg");
}

/// Two modules gated alike share a helper, which needs no cfg of its own inside them.
#[test]
fn modules_gated_alike_share_a_helper() {
    let (a, b) = two_area_files();
    let root = repository(
        "share-both-gated",
        &[
            (
                "src/lib.rs",
                "#[cfg(test)]\npub mod a;\n#[cfg(test)]\npub mod b;\n",
            ),
            ("src/a.rs", &a),
            ("src/b.rs", &b),
        ],
    );
    let plan = planned_and_compiles(&root, "src/b.rs", "area", &["--all-targets"]);
    assert!(!plan.contains("#[cfg(test)]"), "{plan}");
    assert_compiles(&root, &[]);
}

/// A helper in a module private to another module cannot be called from outside it (E0603); a
/// private module at the crate root can be called from anywhere in the crate.
#[test]
fn a_helper_module_a_wrapper_cannot_reach_is_refused() {
    let (a, b) = two_area_files();
    let root = repository(
        "share-private-nested",
        &[
            ("src/lib.rs", "pub mod x;\npub mod y;\n"),
            ("src/x.rs", "mod a;\n"),
            ("src/x/a.rs", &a),
            ("src/y.rs", "pub mod b;\n"),
            ("src/y/b.rs", &b),
        ],
    );
    refused(&root, "src/y/b.rs", "area", "private");

    let root = repository(
        "share-private-root",
        &[
            (
                "src/lib.rs",
                "mod a;\nmod b;\n\npub use a::A;\npub use b::B;\n",
            ),
            ("src/a.rs", &a),
            ("src/b.rs", &b),
        ],
    );
    planned_and_compiles(&root, "src/b.rs", "area", &[]);
}

/// When the body calls a trait method, a wrapper's file whose `use` of the trait would be left
/// unused is refused (an unused import fails `-D warnings`).
#[test]
fn a_trait_import_the_wrapper_would_leave_unused_is_refused() {
    let ext = "pub trait Twice {\n    fn twice(&self) -> u32;\n}\n\nimpl Twice for u32 {\n    fn twice(&self) -> u32 {\n        self * 2\n    }\n}\n";
    let types = same_impl_twice(
        "impl {T}",
        " {\n    pub n: u32,\n}",
        "pub fn double(&self) -> u32",
        "self.n.twice()",
    );
    let (a, b) = types.split_at(types.find("pub struct B").expect("B"));
    let a = format!("use crate::ext::Twice;\n\n{a}");
    let b = format!("use crate::ext::Twice;\n\n{b}");
    let root = repository(
        "share-unused-import",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod ext;\n"),
            ("src/a.rs", &a),
            ("src/b.rs", &b),
            ("src/ext.rs", ext),
        ],
    );
    let (ok, log) = cargo_check(&root, &[], Some("-D warnings"));
    assert!(ok, "the fixture itself must compile: {log}");
    refused(&root, "src/b.rs", "double", "import");
}
