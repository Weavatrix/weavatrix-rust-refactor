//! `move_symbol` residuals an end-to-end re-check found after the first safety pass.
//!
//! Each blocker was a `COMPLETE` plan that previewed and applied cleanly and then broke the
//! build or the program: a destination glob fed through an inline module, a name a user
//! `macro_rules!` item macro declares, a trait the moved code needs only for its method calls
//! (or for `write!`), a write to an imported `let` in a destructuring or loop form, and a
//! TypeScript inline `type` import modifier. Each case here either refuses with the status that
//! says why, or returns a `COMPLETE` plan that is applied and built (`cargo check --all-targets`,
//! `cargo test`, or `node` when it is installed and runs the fixture before the move).

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-move-rsd-{}-{name}", std::process::id()));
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
    if rust {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    } else if !files.iter().any(|(path, _)| *path == "package.json") {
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

/// Runs `cargo <subcommand>` on the fixture with warnings denied; the output when it fails.
fn cargo(root: &Path, subcommand: &str) -> Result<(), String> {
    let mut command = Command::new(env!("CARGO"));
    command.args([subcommand, "--offline", "--quiet"]);
    if subcommand == "check" {
        command.arg("--all-targets");
    }
    let output = command
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("RUSTFLAGS", "-D warnings")
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// Runs `node <entry>` in the fixture; `None` when node is not installed.
fn node(root: &Path, entry: &str) -> Option<Result<String, String>> {
    let output = Command::new("node")
        .arg(entry)
        .current_dir(root)
        .output()
        .ok()?;
    Some(if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    })
}

/// The answer's refusal status, asserting there is no plan with it.
fn refused<'a>(answer: &'a Value, expected: &str) -> &'a Value {
    assert_eq!(status(answer), expected, "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    answer
}

fn details(answer: &Value) -> String {
    format!("{:?}", answer.get("details"))
}

/// Plans the move, asserts it is `COMPLETE`, applies it and builds the crate.
fn complete_move_builds(root: &Path, file: &str, name: &str, to: &str, subcommand: &str) -> Value {
    assert_eq!(cargo(root, subcommand), Ok(()), "the fixture builds first");
    let (answer, state) = plan(root, file, name, to);
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    if let Err(output) = cargo(root, subcommand) {
        panic!("`cargo {subcommand}` fails after the COMPLETE move:\n{output}\n{answer:?}");
    }
    answer
}

/// Plans a script move that must be `COMPLETE`, applies it, and checks that `entry` prints
/// what it printed before (when node runs the fixture at all).
fn complete_script_move_runs(root: &Path, file: &str, name: &str, to: &str, entry: &str) {
    let before = node(root, entry);
    let (answer, state) = plan(root, file, name, to);
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    if let Some(Ok(printed)) = before {
        assert_eq!(
            node(root, entry),
            Some(Ok(printed)),
            "{entry} no longer runs the same after the move\n{answer:?}"
        );
    }
}

const B_PLAIN: &str = "pub fn other() -> u32 {\n    0\n}\n";
const JS_B: &str = "export function other() {\n  return 0;\n}\n";

// ---------------------------------------------------------------------------------------------
// 1. A destination glob that brings the moved name, through inline modules and re-exports
// ---------------------------------------------------------------------------------------------

#[test]
fn a_destination_glob_of_an_inline_module_supplying_the_name_is_a_conflict() {
    let root = repository(
        "glob-inline",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "src/b.rs",
                "use self::inner::*;\n\nmod inner {\n    pub fn helper() -> u32 {\n        100\n    }\n}\n\npub fn run() -> u32 {\n    helper()\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn run_calls_inner_helper() {\n        assert_eq!(super::run(), 100);\n    }\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert!(
        details(refused(&answer, "CONFLICT")).contains("crate::b::inner::*"),
        "{answer:?}"
    );
}

#[test]
fn a_destination_glob_re_exporting_an_inline_module_is_a_conflict() {
    let root = repository(
        "glob-inline-reexport",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "src/b.rs",
                "use crate::c::*;\n\npub fn run() -> u32 {\n    helper()\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn run_calls_c_helper() {\n        assert_eq!(super::run(), 100);\n    }\n}\n",
            ),
            (
                "src/c.rs",
                "pub use self::inner::*;\n\nmod inner {\n    pub fn helper() -> u32 {\n        100\n    }\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert!(
        details(refused(&answer, "CONFLICT")).contains("crate::c::*"),
        "{answer:?}"
    );
}

#[test]
fn a_destination_glob_through_a_re_export_inside_an_inline_module_is_a_conflict() {
    let root = repository(
        "glob-inline-use",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod d;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/d.rs", "pub fn helper() -> u32 {\n    100\n}\n"),
            (
                "src/b.rs",
                "use self::inner::*;\n\nmod inner {\n    pub use crate::d::helper;\n}\n\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    refused(&answer, "CONFLICT");
}

#[test]
fn a_destination_glob_of_an_inline_module_without_the_name_still_moves() {
    let root = repository(
        "glob-inline-other",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "src/b.rs",
                "use self::inner::*;\n\nmod inner {\n    pub fn unrelated() -> u32 {\n        100\n    }\n}\n\n#[must_use]\npub fn run() -> u32 {\n    unrelated()\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "helper", "src/b.rs", "test");
}

#[test]
fn a_destination_naming_the_item_through_another_crates_glob_is_partial() {
    // `swap` in b.rs is `std::mem::swap` today; declaring the moved `swap` there shadows it.
    let root = repository(
        "glob-extern",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "#[must_use]\npub fn swap(pair: (u32, u32)) -> (u32, u32) {\n    (pair.1, pair.0)\n}\n",
            ),
            (
                "src/b.rs",
                "use std::mem::*;\n\n#[must_use]\npub fn run() -> (u32, u32) {\n    let (mut x, mut y) = (1, 2);\n    swap(&mut x, &mut y);\n    (x, y)\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "swap", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("std::mem::*"), "{uncertain}");
}

#[test]
fn a_destination_glob_of_another_crate_that_never_meets_the_name_still_moves() {
    let root = repository(
        "glob-extern-unused",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "#[must_use]\npub fn helper() -> u32 {\n    1\n}\n",
            ),
            (
                "src/b.rs",
                "use std::collections::*;\n\n#[must_use]\npub fn run() -> usize {\n    HashSet::<u32>::new().len()\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "helper", "src/b.rs", "check");
}

#[test]
fn a_foreign_item_macro_beside_the_moved_code_keeps_the_move_partial() {
    // `make!` is defined in another module; what it declares cannot be read, and `LIMIT` is
    // declared by nothing the planner sees.
    let root = repository(
        "item-macro-foreign",
        &[
            (
                "src/lib.rs",
                "#[macro_use]\nmod macros;\npub mod a;\npub mod b;\n",
            ),
            (
                "src/macros.rs",
                "macro_rules! make {\n    () => {\n        pub const LIMIT: u32 = 5;\n    };\n}\n",
            ),
            (
                "src/a.rs",
                "make!();\n\n#[must_use]\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("LIMIT"), "{uncertain}");
}

#[test]
fn a_literal_name_a_macro_rules_of_the_file_declares_is_blocked() {
    let root = repository(
        "item-macro-literal",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! make {\n    () => {\n        pub const LIMIT: u32 = 5;\n    };\n}\n\nmake!();\n\n#[must_use]\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("LIMIT"),
        "{answer:?}"
    );
}

#[test]
fn a_trait_of_the_old_file_its_method_calls_need_is_imported() {
    let root = repository(
        "sibling-trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub trait Twice {\n    fn twice(&self) -> u32;\n}\n\nimpl Twice for u32 {\n    fn twice(&self) -> u32 {\n        self * 2\n    }\n}\n\n#[must_use]\npub fn moved(x: u32) -> u32 {\n    x.twice()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use crate::a::Twice;"));
}

// ---------------------------------------------------------------------------------------------
// 2. Names a user `macro_rules!` item macro declares
// ---------------------------------------------------------------------------------------------

#[test]
fn a_static_a_user_item_macro_declares_is_blocked() {
    let root = repository(
        "item-macro",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! make_static {\n    ($n:ident, $v:expr) => {\n        pub static $n: u32 = $v;\n    };\n}\n\nmake_static!(LIMIT, 5);\n\npub fn peek() -> u32 {\n    LIMIT\n}\n\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("LIMIT"),
        "{answer:?}"
    );
}

#[test]
fn a_function_a_user_item_macro_declares_is_blocked() {
    let root = repository(
        "item-macro-fn",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! make_fn {\n    ($n:ident) => {\n        pub fn $n() -> u32 {\n            7\n        }\n    };\n}\n\nmake_fn!(seven);\n\npub fn fourteen() -> u32 {\n    seven() * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "fourteen", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("seven"),
        "{answer:?}"
    );
}

#[test]
fn an_item_macro_whose_names_the_moved_code_does_not_use_does_not_block() {
    let root = repository(
        "item-macro-unused",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::cell::Cell;\n\nthread_local! {\n    static COUNTER: Cell<u32> = const { Cell::new(0) };\n}\n\npub fn bump() -> u32 {\n    COUNTER.with(|cell| {\n        cell.set(cell.get() + 1);\n        cell.get()\n    })\n}\n\n#[must_use]\npub fn plain(x: u32) -> Option<u32> {\n    Some(x + 1)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "plain", "src/b.rs", "check");
}

// ---------------------------------------------------------------------------------------------
// 3. Traits the moved code needs only for method calls or macros
// ---------------------------------------------------------------------------------------------

const IO_TRAITS: &str = "use std::fmt::Write;\nuse std::io::Read;\n\n#[must_use]\npub fn first(mut r: impl std::io::BufRead) -> String {\n    let mut s = String::new();\n    let _ = r.read_line(&mut s);\n    s\n}\n\n#[must_use]\npub fn render(n: u32) -> String {\n    let mut out = String::new();\n    let _ = write!(out, \"{n}\");\n    out\n}\n\n#[must_use]\npub fn slurp(mut f: std::fs::File) -> String {\n    let mut s = String::new();\n    let _ = f.read_to_string(&mut s);\n    s\n}\n";

#[test]
fn a_trait_write_needs_is_carried_and_dropped_from_the_old_file() {
    let root = repository(
        "fmt-write",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", IO_TRAITS),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "render", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use std::fmt::Write;"));
    assert!(!read(&root, "src/a.rs").contains("std::fmt::Write"));
}

#[test]
fn a_trait_a_method_call_needs_is_carried() {
    let root = repository(
        "io-read",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", IO_TRAITS),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "slurp", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use std::io::Read;"));
    assert!(!read(&root, "src/b.rs").contains("std::fmt::Write"));
}

#[test]
fn traits_whose_methods_the_moved_code_does_not_call_are_not_carried() {
    let root = repository(
        "io-none",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", IO_TRAITS),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "first", "src/b.rs", "check");
    let written = read(&root, "src/b.rs");
    assert!(!written.contains("use std::"), "{written}");
}

#[test]
fn the_error_trait_a_source_call_needs_is_carried() {
    let root = repository(
        "error-trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::error::Error;\n\n#[must_use]\npub fn wrapped(error: &dyn Error) -> bool {\n    error.source().is_some()\n}\n\n#[must_use]\npub fn chained(error: &std::io::Error) -> bool {\n    error.source().is_some()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "chained", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use std::error::Error;"));
    assert!(read(&root, "src/a.rs").contains("use std::error::Error;"));
}

#[test]
fn a_display_impl_writing_into_its_formatter_does_not_carry_fmt_write() {
    let root = repository(
        "display-formatter",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::fmt::{self, Write};\n\n/// A point.\npub struct P(pub u32);\n\nimpl fmt::Display for P {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(f, \"{}\", self.0)\n    }\n}\n\n#[must_use]\npub fn render(n: u32) -> String {\n    let mut out = String::new();\n    let _ = write!(out, \"{n}\");\n    out\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "P", "src/b.rs", "check");
    let written = read(&root, "src/b.rs");
    assert!(!written.contains("Write"), "{written}");
    assert!(read(&root, "src/a.rs").contains("Write"));
}

#[test]
fn an_underscore_trait_import_a_macro_needs_is_carried_in_a_crlf_file() {
    let root = repository(
        "write-underscore",
        &[
            ("src/lib.rs", "pub mod cf_a;\r\npub mod cf_b;\r\n"),
            (
                "src/cf_a.rs",
                "use std::fmt::Write as _;\r\n\r\nconst fn seed() -> u32 {\r\n    1\r\n}\r\n\r\n/// Adds two.\r\n#[inline]\r\n#[must_use]\r\npub fn moved_one(x: u32) -> u32 {\r\n    let mut s = String::new();\r\n    let _ = write!(s, \"{x}\");\r\n    x + 2\r\n}\r\n\r\n#[must_use]\r\npub fn keep() -> u32 {\r\n    seed() + moved_one(1)\r\n}\r\n",
            ),
            (
                "src/cf_b.rs",
                "//! Destination.\r\n\r\n#[must_use]\r\npub fn other() -> u32 {\r\n    0\r\n}\r\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/cf_a.rs", "moved_one", "src/cf_b.rs", "check");
    assert!(read(&root, "src/cf_b.rs").contains("use std::fmt::Write as _;\r\n"));
}

#[test]
fn a_crate_trait_a_method_call_needs_is_carried() {
    let root = repository(
        "crate-trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod t;\n"),
            (
                "src/t.rs",
                "pub trait Twice {\n    fn twice(&self) -> u32;\n}\n\nimpl Twice for u32 {\n    fn twice(&self) -> u32 {\n        self * 2\n    }\n}\n",
            ),
            (
                "src/a.rs",
                "use crate::t::Twice;\n\n#[must_use]\npub fn moved(x: u32) -> u32 {\n    x.twice()\n}\n\n#[must_use]\npub fn keep(x: u32) -> u32 {\n    x.twice() + 1\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use crate::t::Twice;"));
}

// ---------------------------------------------------------------------------------------------
// 4. Writes to a top-level `let` the moved code would import read-only
// ---------------------------------------------------------------------------------------------

fn js_let(name: &str, reset_body: &str) -> PathBuf {
    let source = format!(
        "export let counter = 3;\n\nexport function bump() {{\n  return counter;\n}}\n\nexport function reset() {{\n{reset_body}\n  return counter;\n}}\n"
    );
    repository(
        name,
        &[
            ("src/a.mjs", &source),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { bump, reset } from './a.mjs';\nconsole.log(bump(), reset());\n",
            ),
        ],
    )
}

#[test]
fn writes_to_an_imported_let_in_every_form_are_blocked() {
    for (index, body) in [
        "  [counter] = [0];",
        "  ({ counter } = { counter: 0 });",
        "  ({ value: counter } = { value: 0 });",
        "  [, [counter = 1]] = [0, [0]];",
        "  for (counter of [0]) {\n  }",
        "  for (counter in { x: 1 }) {\n  }",
        "  counter = 0;",
        "  counter **= 2;",
        "  ++counter;",
    ]
    .iter()
    .enumerate()
    {
        let root = js_let(&format!("js-let-{index}"), body);
        let (answer, _) = plan(&root, "src/a.mjs", "reset", "src/b.mjs");
        let refusal = refused(&answer, "BLOCKED");
        assert!(details(refusal).contains("counter"), "{body}: {answer:?}");
        let reason = refusal
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(!reason.contains("export them first"), "{body}: {reason}");
    }
}

#[test]
fn moving_a_let_the_old_file_still_writes_is_refused() {
    let root = repository(
        "js-let-moved",
        &[
            (
                "src/a.mjs",
                "export let counter = 3;\n\nexport function reset() {\n  [counter] = [0];\n  return counter;\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { reset } from './a.mjs';\nconsole.log(reset());\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "counter", "src/b.mjs");
    assert!(
        matches!(status(&answer), "BLOCKED" | "NOT_SUPPORTED"),
        "{answer:?}"
    );
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn reads_of_an_imported_let_still_move() {
    for (index, body) in [
        "  const [first] = [counter];",
        "  const values = [];\n  values[counter] = 1;",
        "  const pair = { counter };\n  console.log(pair.counter === counter, [counter] == 3);",
        "  for (const item of [counter]) {\n    console.log(item);\n  }",
    ]
    .iter()
    .enumerate()
    {
        let root = js_let(&format!("js-let-read-{index}"), body);
        complete_script_move_runs(&root, "src/a.mjs", "reset", "src/b.mjs", "src/main.mjs");
    }
}

// ---------------------------------------------------------------------------------------------
// 5. TypeScript `type` imports
// ---------------------------------------------------------------------------------------------

#[test]
fn an_inline_type_import_modifier_survives_the_move() {
    let root = repository(
        "ts-type",
        &[
            (
                "package.json",
                "{\"name\":\"fixture\",\"type\":\"module\"}\n",
            ),
            (
                "src/a.ts",
                "export interface Opts {\n  x: number;\n}\n\nexport function f(o: Opts): number {\n  return o.x;\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
            (
                "src/main.ts",
                "import { f, type Opts } from './a.ts';\nconst o: Opts = { x: 1 };\nconsole.log(f(o));\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.ts", "Opts", "src/b.ts", "src/main.ts");
    let main = read(&root, "src/main.ts");
    assert!(main.contains("import { f } from './a.ts';"), "{main}");
    assert!(
        main.contains("import type { Opts } from './b.ts';"),
        "{main}"
    );
    let source = read(&root, "src/a.ts");
    assert!(
        source.contains("import type { Opts } from './b.ts';"),
        "{source}"
    );
}

#[test]
fn a_moved_function_imports_a_sibling_interface_as_a_type() {
    let root = repository(
        "ts-type-sibling",
        &[
            (
                "package.json",
                "{\"name\":\"fixture\",\"type\":\"module\"}\n",
            ),
            (
                "src/a.ts",
                "export interface Opts {\n  x: number;\n}\n\nexport function f(o: Opts): number {\n  return o.x;\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
            (
                "src/main.ts",
                "import { f, type Opts } from './a.ts';\nconst o: Opts = { x: 1 };\nconsole.log(f(o));\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.ts", "f", "src/b.ts", "src/main.ts");
    let written = read(&root, "src/b.ts");
    assert!(
        written.contains("import type { Opts } from './a.ts';"),
        "{written}"
    );
}

#[test]
fn a_js_specifier_written_for_a_ts_file_stays_a_js_specifier() {
    let root = repository(
        "ts-nodenext",
        &[
            (
                "package.json",
                "{\"name\":\"fixture\",\"type\":\"module\"}\n",
            ),
            (
                "src/a.ts",
                "export function f(): number {\n  return 1;\n}\n\nexport function g(): number {\n  return 2;\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
            (
                "src/main.ts",
                "import { f, g } from './a.js';\nconsole.log(f() + g());\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.ts", "f", "src/b.ts");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    let main = read(&root, "src/main.ts");
    assert!(main.contains("import { g } from './a.js';"), "{main}");
    assert!(main.contains("import { f } from './b.js';"), "{main}");
}

// ---------------------------------------------------------------------------------------------
// Minor residuals
// ---------------------------------------------------------------------------------------------

#[test]
fn script_locals_named_like_a_sibling_are_not_uses_of_it() {
    let root = repository(
        "js-shadow",
        &[
            (
                "src/a.mjs",
                "function arm() {\n  return 1;\n}\n\nexport function keep() {\n  return arm();\n}\n\nexport function moved(x) {\n  const arm = x + 1;\n  return arm * 2;\n}\n\nexport function moved2(arm) {\n  return [1, 2].map((run) => run + arm);\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { keep, moved, moved2 } from './a.mjs';\nconsole.log(keep(), moved(1), moved2(3));\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.mjs", "moved", "src/b.mjs", "src/main.mjs");
    complete_script_move_runs(&root, "src/a.mjs", "moved2", "src/b.mjs", "src/main.mjs");
    assert!(!read(&root, "src/b.mjs").contains("arm }"));
}

#[test]
fn a_private_tuple_field_read_by_the_moved_code_is_blocked() {
    let root = repository(
        "private-tuple",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct W(u32);\n\npub fn wrap(v: u32) -> W {\n    W(v)\n}\n\npub fn unwrap_it(w: &W) -> u32 {\n    w.0\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "unwrap_it", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("W::0"),
        "{answer:?}"
    );
}

#[test]
fn code_left_behind_calling_a_public_method_named_like_a_private_field_is_complete() {
    let root = repository(
        "left-method",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "/// A point.\n#[derive(Debug, Clone, PartialEq, Default)]\npub struct P {\n    x: u32,\n}\n\nimpl P {\n    /// Makes one.\n    #[must_use]\n    pub fn new() -> Self {\n        P { x: 1 }\n    }\n\n    #[must_use]\n    pub fn x(&self) -> u32 {\n        self.x\n    }\n}\n\n#[must_use]\npub fn keep() -> u32 {\n    P::new().x()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "P", "src/b.rs", "check");
}

#[test]
fn moving_the_last_item_leaves_no_blank_line_at_the_end() {
    let root = repository(
        "trailing-blank",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub const LIMIT: u32 = 3;\n\n#[must_use]\npub fn helper() -> u32 {\n    1\n}\n\n#[must_use]\npub fn shout() -> String {\n    format!(\"{LIMIT} {}\", helper())\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "shout", "src/b.rs", "check");
    let source = read(&root, "src/a.rs");
    assert!(
        source.ends_with("}\n") && !source.ends_with("\n\n"),
        "{source:?}"
    );
    let js = repository(
        "trailing-blank-js",
        &[
            (
                "src/a.mjs",
                "export function helper() {\n  return 1;\n}\n\nexport function shout() {\n  return helper() + 1;\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { helper, shout } from './a.mjs';\nconsole.log(helper(), shout());\n",
            ),
        ],
    );
    complete_script_move_runs(&js, "src/a.mjs", "shout", "src/b.mjs", "src/main.mjs");
    let source = read(&js, "src/a.mjs");
    assert!(!source.ends_with("\n\n"), "{source:?}");
}

#[test]
fn a_retargeted_import_joins_its_group_where_rustfmt_sorts_it() {
    let root = repository(
        "fmt-retarget",
        &[
            (
                "src/lib.rs",
                "pub mod c;\npub mod d;\npub mod evidence;\npub mod k;\npub mod m;\npub mod util;\n",
            ),
            (
                "src/evidence.rs",
                "#[must_use]\npub fn declaring_file() -> u32 {\n    1\n}\n\n#[must_use]\npub fn read_source() -> u32 {\n    2\n}\n",
            ),
            ("src/k.rs", "#[must_use]\npub fn kay() -> u32 {\n    0\n}\n"),
            ("src/m.rs", "#[must_use]\npub fn em() -> u32 {\n    0\n}\n"),
            (
                "src/util.rs",
                "#[must_use]\npub fn noop() -> u32 {\n    0\n}\n",
            ),
            (
                "src/c.rs",
                "use crate::evidence::{declaring_file, read_source};\nuse crate::util::noop;\n\n#[must_use]\npub fn run() -> u32 {\n    declaring_file() + read_source() + noop()\n}\n",
            ),
            (
                "src/d.rs",
                "use crate::evidence::declaring_file;\nuse crate::k::kay;\n\n#[must_use]\npub fn run() -> u32 {\n    declaring_file() + kay()\n}\n",
            ),
        ],
    );
    complete_move_builds(
        &root,
        "src/evidence.rs",
        "declaring_file",
        "src/m.rs",
        "check",
    );
    let c = read(&root, "src/c.rs");
    assert!(
        c.starts_with(
            "use crate::evidence::read_source;\nuse crate::m::declaring_file;\nuse crate::util::noop;\n\n"
        ),
        "{c}"
    );
    let d = read(&root, "src/d.rs");
    assert!(
        d.starts_with("use crate::k::kay;\nuse crate::m::declaring_file;\n\n"),
        "{d}"
    );
}

#[test]
fn a_namespace_consumer_still_finds_the_moved_function_through_a_re_export() {
    let root = repository(
        "js-namespace",
        &[
            (
                "src/a.mjs",
                "export function helper() {\n  return 1;\n}\n\nexport function keep() {\n  return 2;\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import * as A from './a.mjs';\nconsole.log(A.helper(), A.keep());\n",
            ),
        ],
    );
    let before = node(&root, "src/main.mjs");
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let source = read(&root, "src/a.mjs");
    assert!(
        source.contains("export { helper } from './b.mjs';"),
        "{source}"
    );
    if let Some(Ok(printed)) = before {
        assert_eq!(node(&root, "src/main.mjs"), Some(Ok(printed)), "{answer:?}");
    }
}

#[test]
fn script_imports_from_one_module_share_one_statement() {
    let root = repository(
        "js-one-statement",
        &[
            (
                "src/a.mjs",
                "export const low = 1;\nexport const high = 9;\n\nexport function span() {\n  return high - low;\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { span } from './a.mjs';\nconsole.log(span());\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.mjs", "span", "src/b.mjs", "src/main.mjs");
    let written = read(&root, "src/b.mjs");
    assert!(
        written.contains("import { low, high } from './a.mjs';"),
        "{written}"
    );
}
