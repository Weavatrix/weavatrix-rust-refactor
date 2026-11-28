//! Adversarial checks of `move_symbol`, written by an independent verifier.
//!
//! Each case is a near variant of a gap the tool used to have (a missing destination, a CRLF
//! file, a name clash, a path that leaves the repository, a language the planner does not cover)
//! in a shape the tool's own tests do not exercise. Where a Rust plan is applied, the fixture
//! crate is built with `cargo check`, so "it applied" means "it still compiles".

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-move-adv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    let rust = files.iter().any(|(path, _)| {
        Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
    });
    if rust && !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    if !rust && !files.iter().any(|(path, _)| *path == "package.json") {
        fs::write(
            root.join("package.json"),
            "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
        )
        .expect("package");
    }
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap_or_else(|_| panic!("{path} is readable"))
}

/// Plans the move of `name` declared in `file`, by node id.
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
        .map_or_else(
            || panic!("{name} is indexed in {file}"),
            |node| node.id.as_str().to_owned(),
        );
    let answer = RefactorSession::read_only()
        .call(&state, "move_symbol", &json!({"symbol": id, "to_file": to}))
        .expect("declared tool");
    (answer, state)
}

fn call(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "move_symbol", arguments)
        .expect("declared tool")
}

fn apply(state: &RepositoryState, answer: &Value) {
    let plan = answer.get("plan").cloned().expect("a plan");
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}\n{answer:?}");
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
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

/// `cargo check --all-targets` of the fixture crate, panicking with the compiler output.
fn assert_compiles(root: &Path, answer: &Value) {
    let output = Command::new(env!("CARGO"))
        .args([
            "check",
            "--offline",
            "--quiet",
            "--all-targets",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "the applied plan does not compile:\n{}\n{answer:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Plans, applies and builds a Rust move that must be planned.
fn move_and_build(root: &Path, file: &str, name: &str, to: &str) -> Value {
    let (answer, state) = plan(root, file, name, to);
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    assert_compiles(root, &answer);
    answer
}

fn line_endings(text: &str) -> (usize, usize) {
    let crlf = text.matches("\r\n").count();
    (crlf, text.matches('\n').count() - crlf)
}

const B_PLAIN: &str = "pub fn other() -> u32 {\n    0\n}\n";

// ---------------------------------------------------------------------------------------------
// A destination that does not exist yet, in shapes the tool's own tests do not cover
// ---------------------------------------------------------------------------------------------

#[test]
fn a_missing_child_module_of_the_old_module_can_reach_its_private_siblings() {
    let root = repository(
        "child",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "fn seed() -> u32 {\n    1\n}\n\npub fn helper() -> u32 {\n    seed() + 1\n}\n\npub fn other() -> u32 {\n    helper()\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::helper;\n\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "helper", "src/a/inner.rs");
    let created = read(&root, "src/a/inner.rs");
    assert!(created.contains("pub fn helper()"), "{created}");
    assert!(read(&root, "src/a.rs").contains("mod inner;"));
}

#[test]
fn a_missing_destination_under_a_mod_rs_parent_is_declared_there() {
    let root = repository(
        "mod-rs",
        &[
            ("src/lib.rs", "pub mod x;\n"),
            (
                "src/x/mod.rs",
                "pub mod a;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(super::a::helper(), 1);\n    }\n}\n",
            ),
            ("src/x/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
        ],
    );
    move_and_build(&root, "src/x/a.rs", "helper", "src/x/fresh.rs");
    assert!(read(&root, "src/x/mod.rs").contains("mod fresh;"));
}

#[test]
fn a_crlf_crate_gets_a_crlf_destination_and_a_crlf_module_line() {
    let root = repository(
        "crlf-create",
        &[
            ("src/lib.rs", "pub mod a;\r\npub mod b;\r\n"),
            (
                "src/a.rs",
                "/// Doc.\r\n#[must_use]\r\npub fn helper() -> u32 {\r\n    1\r\n}\r\n\r\npub fn other() -> u32 {\r\n    helper()\r\n}\r\n",
            ),
            (
                "src/b.rs",
                "use crate::a::helper;\r\n\r\npub fn run() -> u32 {\r\n    helper()\r\n}\r\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "helper", "src/positions.rs");
    for file in ["src/lib.rs", "src/a.rs", "src/b.rs", "src/positions.rs"] {
        let (_, bare) = line_endings(&read(&root, file));
        assert_eq!(bare, 0, "{file} gained bare LF lines");
    }
    let created = read(&root, "src/positions.rs");
    assert!(
        created.contains("/// Doc.\r\n#[must_use]\r\npub fn helper()"),
        "{created}"
    );
    assert!(!read(&root, "src/a.rs").contains("/// Doc."));
}

#[test]
fn an_existing_empty_destination_receives_the_declaration() {
    let root = repository(
        "empty-dest",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/b.rs", ""),
        ],
    );
    move_and_build(&root, "src/a.rs", "helper", "src/b.rs");
    assert!(read(&root, "src/b.rs").contains("pub fn helper()"));
}

#[test]
fn a_missing_destination_named_by_a_keyword_is_refused_without_a_plan() {
    let root = repository(
        "keyword",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/type.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_missing_script_destination_in_a_new_directory_keeps_crlf_and_the_semicolon_free_style() {
    let root = repository(
        "js-create",
        &[
            (
                "src/a.mjs",
                "import { join } from 'node:path'\r\n\r\n/** Joins. */\r\nexport function helper(x) {\r\n  return join('a', x)\r\n}\r\n\r\nexport function keep() {\r\n  return helper('b')\r\n}\r\n",
            ),
            (
                "src/main.mjs",
                "import { helper } from './a.mjs'\r\nconsole.log(helper('c'))\r\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/lib/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let created = read(&root, "src/lib/b.mjs");
    assert!(
        created.contains("/** Joins. */\r\nexport function helper(x)"),
        "{created}"
    );
    assert!(
        created.contains("import { join } from 'node:path'\r\n"),
        "{created}"
    );
    for file in ["src/a.mjs", "src/main.mjs", "src/lib/b.mjs"] {
        let text = read(&root, file);
        assert_eq!(line_endings(&text).1, 0, "{file}: {text:?}");
        assert!(
            text.lines()
                .filter(|line| line.starts_with("import"))
                .all(|line| !line.trim_end().ends_with(';')),
            "{file}: {text}"
        );
    }
    assert!(read(&root, "src/main.mjs").contains("from './lib/b.mjs'"));
    assert!(read(&root, "src/a.mjs").contains("from './lib/b.mjs'"));
}

// ---------------------------------------------------------------------------------------------
// References the move has to keep resolving
// ---------------------------------------------------------------------------------------------

#[test]
fn a_child_module_file_that_glob_imports_the_old_module_keeps_compiling() {
    let root = repository(
        "child-glob",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "mod child;\n\nfn helper() -> u32 {\n    1\n}\n\npub fn api() -> u32 {\n    child::run()\n}\n",
            ),
            (
                "src/a/child.rs",
                "use super::*;\n\npub fn run() -> u32 {\n    helper() + 1\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    move_and_build(&root, "src/a.rs", "helper", "src/b.rs");
}

#[test]
fn an_aliased_caller_and_a_use_inside_a_function_body_keep_compiling() {
    let root = repository(
        "callers",
        &[
            (
                "src/lib.rs",
                "mod a;\nmod b;\nmod c;\nmod d;\n\npub fn api() -> u32 {\n    c::run() + d::run() + b::other()\n}\n",
            ),
            ("src/a.rs", "pub(crate) fn helper() -> u32 {\n    1\n}\n"),
            ("src/b.rs", B_PLAIN),
            (
                "src/c.rs",
                "use crate::a::helper as h;\n\npub fn run() -> u32 {\n    h()\n}\n",
            ),
            (
                "src/d.rs",
                "pub fn run() -> u32 {\n    use crate::a::helper;\n    helper()\n}\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "helper", "src/b.rs");
    assert!(read(&root, "src/c.rs").contains("use crate::b::helper as h;"));
}

#[test]
fn a_trait_move_splits_the_callers_group_import() {
    let root = repository(
        "trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            (
                "src/a.rs",
                "pub trait Speak {\n    fn speak(&self) -> u32;\n}\n\npub struct Dog;\n\nimpl Speak for Dog {\n    fn speak(&self) -> u32 {\n        1\n    }\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
            (
                "src/c.rs",
                "use crate::a::{Dog, Speak};\n\npub fn run() -> u32 {\n    Dog.speak()\n}\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "Speak", "src/b.rs");
    let caller = read(&root, "src/c.rs");
    assert!(caller.contains("use crate::a::Dog;"), "{caller}");
    assert!(caller.contains("use crate::b::Speak;"), "{caller}");
}

#[test]
fn an_enum_named_through_a_glob_import_keeps_compiling() {
    let root = repository(
        "enum-glob",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub enum Mode {\n    On,\n    Off,\n}\n\npub fn flip(mode: &Mode) -> Mode {\n    match mode {\n        Mode::On => Mode::Off,\n        Mode::Off => Mode::On,\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::*;\n\npub fn run() -> u32 {\n    match flip(&Mode::On) {\n        Mode::On => 1,\n        Mode::Off => 0,\n    }\n}\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "Mode", "src/b.rs");
}

#[test]
fn an_exported_macro_that_calls_the_moved_function_keeps_compiling() {
    let root = repository(
        "macro",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            (
                "src/a.rs",
                "pub fn helper() -> u32 {\n    1\n}\n\n#[macro_export]\nmacro_rules! call_helper {\n    () => {\n        helper()\n    };\n}\n\npub fn keep() -> u32 {\n    call_helper!()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
            (
                "src/c.rs",
                "use crate::a::helper;\n\npub fn run() -> u32 {\n    crate::call_helper!() + helper()\n}\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "helper", "src/b.rs");
}

// ---------------------------------------------------------------------------------------------
// What the moved code takes with it
// ---------------------------------------------------------------------------------------------

#[test]
fn a_struct_with_derives_docs_and_a_display_impl_moves_whole() {
    let root = repository(
        "struct",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            (
                "src/a.rs",
                "use std::fmt;\n\n/// A point.\n#[derive(Debug, Clone, Copy)]\npub struct Point {\n    pub x: i32,\n    y: i32,\n}\n\nimpl Point {\n    #[must_use]\n    pub fn new(x: i32, y: i32) -> Self {\n        Self { x, y }\n    }\n\n    pub fn y(&self) -> i32 {\n        self.y\n    }\n}\n\nimpl fmt::Display for Point {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(f, \"{} {}\", self.x, self.y)\n    }\n}\n\npub fn origin() -> Point {\n    Point::new(0, 0)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
            (
                "src/c.rs",
                "use crate::a::Point;\n\npub fn run() -> i32 {\n    Point::new(1, 2).y()\n}\n",
            ),
        ],
    );
    move_and_build(&root, "src/a.rs", "Point", "src/b.rs");
    let destination = read(&root, "src/b.rs");
    assert!(
        destination.contains("/// A point.\n#[derive(Debug, Clone, Copy)]\npub struct Point"),
        "{destination}"
    );
    assert!(
        destination.contains("impl fmt::Display for Point"),
        "{destination}"
    );
    let source = read(&root, "src/a.rs");
    assert!(!source.contains("impl"), "{source}");
    assert!(!source.contains("#[derive"), "{source}");
}

#[test]
fn a_const_named_only_inside_a_format_string_is_carried() {
    let root = repository(
        "format",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub const LIMIT: u32 = 3;\n\npub fn describe() -> String {\n    format!(\"limit {LIMIT}\")\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    move_and_build(&root, "src/a.rs", "describe", "src/b.rs");
}

#[test]
fn an_inline_module_impl_reading_a_private_field_keeps_a_type_move_partial() {
    let root = repository(
        "inline-impl",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct S {\n    v: u32,\n}\n\nmod imp {\n    impl super::S {\n        pub fn v(&self) -> u32 {\n            self.v\n        }\n    }\n}\n\npub fn make() -> S {\n    S { v: 1 }\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "S", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// Name clashes at the destination
// ---------------------------------------------------------------------------------------------

#[test]
fn a_rust_destination_importing_another_item_of_the_name_is_a_conflict() {
    let root = repository(
        "rs-import-clash",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/c.rs", "pub fn helper() -> u32 {\n    100\n}\n"),
            (
                "src/b.rs",
                "use crate::c::helper;\n\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_destination_declaring_a_sibling_the_moved_code_imports_is_a_conflict() {
    let root = repository(
        "rs-sibling-clash",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn util() -> u32 {\n    1\n}\n\npub fn helper() -> u32 {\n    util() + 1\n}\n",
            ),
            ("src/b.rs", "pub fn util() -> u32 {\n    2\n}\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
}

#[test]
fn a_script_destination_re_exporting_another_binding_of_the_name_is_a_conflict() {
    let root = repository(
        "js-reexport-clash",
        &[
            ("src/a.mjs", "export function helper() {\n  return 1;\n}\n"),
            ("src/c.mjs", "export function helper() {\n  return 3;\n}\n"),
            (
                "src/b.mjs",
                "export { helper } from './c.mjs';\n\nexport function other() {\n  return 0;\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// Script moves
// ---------------------------------------------------------------------------------------------

#[test]
fn an_export_clause_with_an_alias_keeps_exporting_the_moved_function() {
    let root = repository(
        "js-clause",
        &[
            (
                "src/a.mjs",
                "function helper() {\n  return 1;\n}\n\nfunction keep() {\n  return helper() + 1;\n}\n\nexport { helper as h, keep };\n",
            ),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.mjs",
                "import { h, keep } from './a.mjs';\nconsole.log(h() + keep());\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let source = read(&root, "src/a.mjs");
    assert!(
        source.contains("import { helper } from './b.mjs';"),
        "{source}"
    );
    assert!(source.contains("export { helper as h, keep };"), "{source}");
    assert!(read(&root, "src/b.mjs").contains("export function helper()"));
}

#[test]
fn a_namespace_import_of_the_old_file_keeps_the_move_partial() {
    let root = repository(
        "js-namespace",
        &[
            ("src/a.mjs", "export function helper() {\n  return 1;\n}\n"),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.mjs",
                "import * as A from './a.mjs';\nconsole.log(A.helper());\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("src/main.mjs"), "{uncertain}");
}

#[test]
fn a_common_js_file_is_not_supported() {
    let root = repository(
        "cjs",
        &[
            (
                "src/a.js",
                "const path = require('path');\nfunction helper() {\n  return path.sep;\n}\nmodule.exports = { helper };\n",
            ),
            (
                "src/b.js",
                "function other() {\n  return 0;\n}\nmodule.exports = { other };\n",
            ),
            ("package.json", "{\"name\":\"fixture\"}\n"),
        ],
    );
    let (answer, _) = plan(&root, "src/a.js", "helper", "src/b.js");
    assert_eq!(status(&answer), "NOT_SUPPORTED", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------------------------

#[test]
fn destinations_outside_the_repository_are_invalid_in_every_spelling() {
    let root = repository(
        "outside",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
        ],
    );
    for outside in [
        "..\\outside.rs",
        "src\\..\\..\\outside.rs",
        "./src/../../outside.rs",
        "\\\\server\\share\\x.rs",
        "D:x.rs",
        "/etc/x.rs",
        ".weavatrix/x.rs",
        ".git/hooks/x.rs",
    ] {
        let answer = call(
            &root,
            &json!({"symbol": "src/a.rs#helper", "to_file": outside}),
        );
        assert_eq!(status(&answer), "INVALID_ARGS", "{outside}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{outside}: {answer:?}");
    }
}

#[test]
fn moves_across_languages_and_into_unplanned_languages_are_not_supported() {
    let root = repository(
        "languages",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("pkg/col_a.py", "def helper():\n    return 1\n"),
            ("pkg/col_b.py", "def other():\n    return 2\n"),
        ],
    );
    let (to_script, _) = plan(&root, "src/a.rs", "helper", "src/b.mjs");
    assert_eq!(status(&to_script), "NOT_SUPPORTED", "{to_script:?}");
    let (python, _) = plan(&root, "pkg/col_a.py", "helper", "pkg/col_b.py");
    assert_eq!(status(&python), "NOT_SUPPORTED", "{python:?}");
    assert!(python.get("plan").is_none(), "{python:?}");
}
