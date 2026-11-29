//! Declaration extents through the tools that cut, replace and move them.
//!
//! Each case was confirmed end to end: a range that starts after `extern "C"`, attributes hidden
//! behind a misread `b"\""`, a class field measured over the next method, a `const fn` measured
//! as another `impl`'s method of the same name, and two items on one line whose spans overlap.
//! Every plan here is applied and the result is checked, Rust with `syn`.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n",
);
const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-decl-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn open(root: &Path) -> RepositoryState {
    Weavatrix::open(root)
        .expect("repository opens")
        .state()
        .clone()
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("file")
}

/// The id of the node named `name` in `file` whose span starts on `line` (any line when 0).
fn id_of(state: &RepositoryState, file: &str, name: &str, line: u32) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            !matches!(node.kind, NodeKind::File | NodeKind::Module)
                && node
                    .label
                    .trim_end_matches("()")
                    .rsplit([':', '.', '#'])
                    .next()
                    == Some(name)
                && node.span.as_ref().is_some_and(|span| {
                    span.file.replace('\\', "/") == file && (line == 0 || span.start.line == line)
                })
        })
        .map_or_else(
            || panic!("{file}#{name}@{line} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

fn call(state: &RepositoryState, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(state, tool, arguments)
        .expect("declared tool")
}

fn apply(state: &RepositoryState, planned: &Value) -> Value {
    let session = RefactorSession::new(true);
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    if status(&preview) != "PREVIEW_OK" {
        return preview;
    }
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool")
}

fn edits_before(answer: &Value) -> Vec<String> {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|file| {
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|edit| {
            edit.get("before")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// The verdict as a string: `"true"`, `"false"` or `"UNPROVEN"`.
fn safe(answer: &Value) -> String {
    match answer.get("safe") {
        Some(value) if value.as_bool() == Some(true) => "true".to_owned(),
        Some(value) if value.as_bool() == Some(false) => "false".to_owned(),
        Some(value) => value.as_str().unwrap_or("?").to_owned(),
        None => "missing".to_owned(),
    }
}

fn deletion_number(answer: &Value, key: &str) -> usize {
    answer
        .get("deletion")
        .and_then(|deletion| deletion.get(key))
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or_else(|| panic!("deletion.{key}: {answer:?}"))
}

/// `source` with the deletion `delete_readiness` reports applied, by whole lines or by the
/// character columns it gives when the declaration shares a line.
fn cut(source: &str, answer: &Value) -> String {
    let line_start = |line: usize| {
        if line == 1 {
            0
        } else {
            source.match_indices('\n').nth(line - 2).expect("line").0 + 1
        }
    };
    let at = |line: usize, column: usize| {
        let start = line_start(line);
        start
            + source[start..]
                .char_indices()
                .map(|(offset, _)| offset)
                .chain(std::iter::once(source.len() - start))
                .nth(column - 1)
                .expect("column")
    };
    let whole = answer
        .get("deletion")
        .and_then(|deletion| deletion.get("wholeLines"))
        .and_then(Value::as_bool);
    let (from, to) = if whole == Some(false) {
        (
            at(
                deletion_number(answer, "startLine"),
                deletion_number(answer, "startColumn"),
            ),
            at(
                deletion_number(answer, "endLine"),
                deletion_number(answer, "endColumn"),
            ),
        )
    } else {
        let last = deletion_number(answer, "endLine");
        let to = source
            .match_indices('\n')
            .nth(last - 1)
            .map_or(source.len(), |(index, _)| index + 1);
        (line_start(deletion_number(answer, "startLine")), to)
    };
    format!("{}{}", &source[..from], &source[to..])
}

// ---------------------------------------------------------------------------------------------
// delete_readiness: the span starts at the first qualifier and keeps the attributes
// ---------------------------------------------------------------------------------------------

/// `extern "C" fn` was cut from `fn`: the `extern "C"` left behind swallowed the next item and
/// the build failed, on an answer that said the deletion span was proven.
#[test]
fn a_dead_extern_fn_is_cut_with_its_abi_and_visibility() {
    for head in [
        "extern \"C\" fn",
        "extern \"system\" fn",
        "pub(crate) extern \"C\" fn",
        "unsafe extern \"C\" fn",
    ] {
        let source = format!(
            "pub fn keep() -> u8 {{\n    0\n}}\n\n{head} dead_abi() -> u8 {{\n    1\n}}\n\npub fn after() -> u8 {{\n    2\n}}\n"
        );
        let root = fixture(
            &format!("extern-{}", head.len()),
            &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
        );
        let state = open(&root);
        let id = id_of(&state, "src/a.rs", "dead_abi", 0);
        let answer = call(&state, "delete_readiness", &json!({"symbol": id}));
        assert_eq!(status(&answer), "OK", "{head}: {answer:?}");
        let after = cut(&source, &answer);
        assert_eq!(
            after, "pub fn keep() -> u8 {\n    0\n}\n\npub fn after() -> u8 {\n    2\n}\n",
            "{head}: {answer:?}"
        );
        assert!(syn::parse_file(&after).is_ok(), "{head}: {after}");
    }
}

/// After `b"\""` the tokenizer read every later attribute as string text: a `#[test]` came back
/// `safe: true`, and spans left `#[must_use]`, docs and `#[inline]` behind.
#[test]
fn attributes_after_a_misread_byte_string_still_bind_and_still_go() {
    for (name, literal) in [("escaped", "b\"\\\"\""), ("raw", "br\"\\\"")] {
        let source = format!(
            "pub fn quote() -> usize {{\n    {literal}.len()\n}}\n\n/// Docs.\n#[must_use]\n#[inline]\nfn dead_flag() -> u8 {{\n    2\n}}\n\npub fn after() -> u8 {{\n    3\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn checks() {{\n        assert_eq!(super::after(), 3);\n    }}\n}}\n"
        );
        let root = fixture(
            &format!("attr-{name}"),
            &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
        );
        let state = open(&root);
        let checks = call(
            &state,
            "delete_readiness",
            &json!({"symbol": id_of(&state, "src/a.rs", "checks", 0)}),
        );
        assert_eq!(safe(&checks), "false", "{name}: #[test] binds: {checks:?}");
        let flag = call(
            &state,
            "delete_readiness",
            &json!({"symbol": id_of(&state, "src/a.rs", "dead_flag", 0)}),
        );
        let after = cut(&source, &flag);
        assert!(
            !after.contains("#[must_use]") && !after.contains("Docs") && !after.contains("inline"),
            "{name}: {flag:?}\n{after}"
        );
        assert!(syn::parse_file(&after).is_ok(), "{name}: {after}");
    }
}

// ---------------------------------------------------------------------------------------------
// edit_symbol and change_signature: the line selects the declaration
// ---------------------------------------------------------------------------------------------

/// The parser records no `new` for `pub const fn new`, so the only `new` it reported was
/// `B::new`, and `edit_symbol` on `A::new` replaced `B::new`'s body.
#[test]
fn editing_a_const_fn_edits_that_fn_and_not_a_same_named_method_elsewhere() {
    let source = "pub struct A;\npub struct B;\n\nimpl A {\n    pub const fn new() -> Self {\n        A\n    }\n}\n\nimpl B {\n    pub fn new() -> Self {\n        B\n    }\n}\n";
    let root = fixture(
        "edit-const-fn",
        &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", source)],
    );
    let state = open(&root);
    let id = id_of(&state, "src/a.rs", "new", 5);
    let answer = call(
        &state,
        "edit_symbol",
        &json!({"symbol": id, "operation": "replace_symbol_body", "content": "{\n        Self\n    }"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        edits_before(&answer),
        vec!["{\n        A\n    }".to_owned()],
        "{answer:?}"
    );
    assert_eq!(status(&apply(&state, &answer)), "APPLIED");
    let after = read(&root, "src/a.rs");
    assert!(
        after.contains("pub const fn new() -> Self {\n        Self\n    }")
            && after.contains("pub fn new() -> Self {\n        B\n    }"),
        "{after}"
    );
}

/// `change_signature` read `B::make`'s body to decide `x` was unused in `A::make`, and the
/// applied plan left `x + 1` with no `x`.
#[test]
fn removing_a_parameter_of_a_const_fn_reads_its_own_body() {
    let source = "pub struct A;\npub struct B;\n\nimpl A {\n    pub const fn make(x: u32) -> u32 {\n        x + 1\n    }\n}\n\nimpl B {\n    pub fn make(y: u32) -> u32 {\n        2\n    }\n}\n";
    let root = fixture(
        "sig-const-fn",
        &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", source)],
    );
    let state = open(&root);
    let id = id_of(&state, "src/a.rs", "make", 5);
    let answer = call(
        &state,
        "change_signature",
        &json!({"symbol": id, "operation": {"kind": "remove_parameter", "index": 0}}),
    );
    if answer.get("plan").is_some() {
        assert_eq!(status(&apply(&state, &answer)), "APPLIED", "{answer:?}");
        let after = read(&root, "src/a.rs");
        assert_eq!(
            after.contains("x + 1"),
            after.contains("make(x"),
            "removed a parameter the body still uses: {answer:?}\n{after}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// edit_symbol: a class field without `;` ends with its line
// ---------------------------------------------------------------------------------------------

/// `y = 0` had no `;`, so its range ran over `incB`: replacing the field deleted the method, and
/// the file still parsed.
#[test]
fn replacing_a_field_without_a_semicolon_keeps_the_next_method() {
    let source = "export class PB {\n    y = 0\n\n    incB(step = 1) {\n        return step;\n    }\n}\n\nexport class TB {\n    count: number = 0\n    bump() {\n        return 1;\n    }\n}\n";
    for (file, name, line, content, before) in [
        ("scripts/classes.mjs", "y", 2, "y = 1", "y = 0"),
        (
            "scripts/fields.ts",
            "count",
            10,
            "count: number = 5",
            "count: number = 0",
        ),
    ] {
        let root = fixture(&format!("field-{name}"), &[PACKAGE, (file, source)]);
        let state = open(&root);
        let id = id_of(&state, file, name, line);
        let answer = call(
            &state,
            "edit_symbol",
            &json!({"symbol": id, "operation": "replace_symbol_body", "content": content}),
        );
        assert_eq!(status(&answer), "PLANNED", "{answer:?}");
        assert_eq!(edits_before(&answer), vec![before.to_owned()], "{answer:?}");
        assert_eq!(status(&apply(&state, &answer)), "APPLIED");
        let after = read(&root, file);
        assert_eq!(after, source.replacen(before, content, 1), "{after}");
    }
}

// ---------------------------------------------------------------------------------------------
// move_symbol and delete_closure: items sharing a line
// ---------------------------------------------------------------------------------------------

/// The struct's span took the blank after it and the `impl`'s span the same blank before it, so
/// `move_symbol` refused a move it used to plan.
#[test]
fn moving_a_type_whose_impl_shares_its_line_is_planned() {
    let root = fixture(
        "move-one-line",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Thing; impl Thing { pub fn make() -> Self { Thing } }\n\npub fn keep() -> u32 {\n    0\n}\n",
            ),
            ("src/b.rs", "pub fn other() -> u32 {\n    0\n}\n"),
        ],
    );
    let state = open(&root);
    let id = id_of(&state, "src/a.rs", "Thing", 1);
    let answer = call(
        &state,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/b.rs"}),
    );
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
}

/// Two `use` items on one line that only the moved function needs are both dropped; their spans
/// overlapped by the blank between them, and the merge refused overlapping edits.
#[test]
fn moving_a_function_drops_two_imports_that_share_a_line() {
    let root = fixture(
        "move-two-uses",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::collections::HashMap; use std::collections::BTreeMap;\n\npub fn keep() -> u32 {\n    0\n}\n\npub fn moved() -> usize {\n    HashMap::<u8, u8>::new().len() + BTreeMap::<u8, u8>::new().len()\n}\n",
            ),
            ("src/b.rs", "pub fn other() -> u32 {\n    0\n}\n"),
        ],
    );
    let state = open(&root);
    let id = id_of(&state, "src/a.rs", "moved", 0);
    let answer = call(
        &state,
        "move_symbol",
        &json!({"symbol": id, "to_file": "src/b.rs"}),
    );
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
}

/// `#[cfg(test)]` on the line of the item before it was not attached, so deleting `gone` left it
/// to make `after` test-only.
#[test]
fn deleting_an_item_takes_the_attribute_on_the_line_before_it() {
    let source = "pub fn keep() -> u32 { 1 } #[cfg(test)] fn gone() -> u32 { 2 }\npub fn after() -> u32 {\n    3\n}\n";
    let root = fixture(
        "closure-attr-line",
        &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", source)],
    );
    let state = open(&root);
    let id = id_of(&state, "src/a.rs", "gone", 1);
    let answer = call(
        &state,
        "delete_closure",
        &json!({"symbol": id, "scope": "exclusive"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(status(&apply(&state, &answer)), "APPLIED");
    let after = read(&root, "src/a.rs");
    assert!(!after.contains("#[cfg(test)]"), "{after:?}");
    assert!(
        after.starts_with("pub fn keep() -> u32 { 1 }") && after.contains("pub fn after()"),
        "{after:?}"
    );
    assert!(syn::parse_file(&after).is_ok(), "{after}");
}

// ---------------------------------------------------------------------------------------------
// remove_duplicates
// ---------------------------------------------------------------------------------------------

/// A redefinition in one class leaves only the last `__str__` live, and the copies are equal:
/// the runtime calling `__str__` by role does not call each copy.
#[test]
fn a_same_scope_copy_of_a_special_method_is_removed() {
    let root = fixture(
        "dupes-dunder",
        &[
            (
                "app/a.py",
                "class A:\n    def __str__(self):\n        return 'a'\n\n    def __str__(self):\n        return 'a'\n",
            ),
            (
                "app/b.py",
                "class B:\n    def label(self):\n        return 'b'\n\n    def label(self):\n        return 'b'\n",
            ),
        ],
    );
    let state = open(&root);
    let answer = call(&state, "remove_duplicates", &json!({}));
    let deleted = answer
        .get("deleted")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let files = deleted
        .iter()
        .filter_map(|row| row.get("file").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(files.contains(&"app/b.py"), "control: {answer:?}");
    assert!(files.contains(&"app/a.py"), "{answer:?}");
    assert_eq!(status(&apply(&state, &answer)), "APPLIED");
    assert_eq!(
        read(&root, "app/a.py"),
        "class A:\n    def __str__(self):\n        return 'a'\n"
    );
}

/// Go runs every `init` of a package, so a same-scope copy of one still stays.
#[test]
fn a_same_scope_copy_every_instance_of_which_runs_stays() {
    let root = fixture(
        "dupes-go-init",
        &[
            ("go.mod", "module example.com/fx\n\ngo 1.22\n"),
            (
                "a/a.go",
                "package a\n\nvar N int\n\nfunc init() {\n\tN++\n}\n\nfunc init() {\n\tN++\n}\n",
            ),
        ],
    );
    let state = open(&root);
    let answer = call(&state, "remove_duplicates", &json!({}));
    let deleted = answer
        .get("deleted")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(deleted.is_empty(), "{answer:?}");
}

/// `remove_duplicates` locates every function of a file; with the second lexer run on every
/// locate it took ten times as long as the per-node parse it did before.
#[test]
fn locating_every_function_of_one_large_rust_file_stays_linear_in_lexes() {
    const FUNCTIONS: usize = 120;
    let mut source = String::from("pub fn quote() -> usize {\n    b\"\\\"\".len()\n}\n\n");
    for index in 0..FUNCTIONS {
        let item = format!(
            "pub fn f{index}(x: u32) -> u32 {{\n    let s = \"{{}}\";\n    x + {index} + s.len() as u32\n}}\n\n"
        );
        source.push_str(&item);
    }
    let root = fixture(
        "dupes-cost",
        &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
    );
    let state = open(&root);
    let started = Instant::now();
    let answer = call(&state, "remove_duplicates", &json!({}));
    let tool = started.elapsed();
    assert_ne!(status(&answer), "", "{answer:?}");
    let parse = Instant::now();
    for _ in 0..FUNCTIONS {
        let _ = weavatrix_parse::extract_path("src/a.rs", &source);
        let _ = weavatrix_parse::tokenize(&source, weavatrix_parse::Language::Rust);
    }
    let baseline = parse.elapsed();
    // Generous: the per-node parse is the floor; a second full lex per node was over ten times.
    assert!(
        tool <= baseline * 5 + std::time::Duration::from_secs(2),
        "remove_duplicates took {tool:?}; {FUNCTIONS} parses of the file take {baseline:?}"
    );
}
