//! `move_symbol` held to "every name still resolves to what it meant".
//!
//! A moved item leaves the module that let it see private fields, private methods, private
//! siblings, statics an item macro declares and `crate::` paths into its old module; callers that
//! reached it through chains of glob imports, or through an alias, must still reach it; a glob
//! that supplies the same name elsewhere must not turn ambiguous or be silently shadowed; and
//! `src/lib.rs` and `src/main.rs` are two crates, not one. For scripts: TypeScript does not
//! parse as JavaScript, destructured top-level bindings are siblings, an imported binding is
//! read-only, and a destination's alias of the moved function still has to bind.
//!
//! Each case either refuses with the status that says why, labels the plan `PARTIAL`, or
//! returns a `COMPLETE` plan that is applied here and built (`cargo check --all-targets`,
//! `cargo test`, or `node` when it is installed).

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-move-res-{}-{name}", std::process::id()));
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
    } else {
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

/// Runs `cargo <subcommand>` on the fixture; the compiler output when it fails.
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

/// Runs `node <entry>` in the fixture; `Ok` when node is not installed.
fn node(root: &Path, entry: &str) -> Result<(), String> {
    let Ok(output) = Command::new("node").arg(entry).current_dir(root).output() else {
        return Ok(());
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// The answer's refusal status, asserting there is no plan with it.
fn refused<'a>(answer: &'a Value, expected: &str) -> &'a Value {
    assert_eq!(status(answer), expected, "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    answer
}

/// Plans the move, asserts it is `COMPLETE`, applies it and builds the crate.
fn complete_move_builds(root: &Path, file: &str, name: &str, to: &str, subcommand: &str) {
    assert_eq!(cargo(root, subcommand), Ok(()), "the fixture builds first");
    let (answer, state) = plan(root, file, name, to);
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    if let Err(output) = cargo(root, subcommand) {
        panic!("`cargo {subcommand}` fails after the COMPLETE move:\n{output}\n{answer:?}");
    }
}

const B_PLAIN: &str = "pub fn other() -> u32 {\n    0\n}\n";

fn details(answer: &Value) -> String {
    format!("{:?}", answer.get("details"))
}

// ---------------------------------------------------------------------------------------------
// What the moved code could reach only from inside its old module
// ---------------------------------------------------------------------------------------------

#[test]
fn moved_code_reading_a_private_field_of_a_sibling_type_is_blocked() {
    let root = repository(
        "field",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct S {\n    x: u32,\n}\n\npub fn make() -> S {\n    S { x: 1 }\n}\n\npub fn get(s: &S) -> u32 {\n    s.x\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "get", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("S::x"),
        "{answer:?}"
    );
}

#[test]
fn moved_code_calling_a_private_method_of_a_sibling_type_is_blocked() {
    let root = repository(
        "method",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct S;\n\nimpl S {\n    fn secret(&self) -> u32 {\n        1\n    }\n}\n\npub fn get(s: &S) -> u32 {\n    s.secret()\n}\n\npub fn assoc(s: &S) -> u32 {\n    S::secret(s)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    for name in ["get", "assoc"] {
        let (answer, _) = plan(&root, "src/a.rs", name, "src/b.rs");
        assert!(
            details(refused(&answer, "BLOCKED")).contains("S::secret"),
            "{answer:?}"
        );
    }
}

#[test]
fn moved_code_building_a_sibling_struct_with_a_private_field_is_blocked() {
    let root = repository(
        "literal",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct S {\n    x: u32,\n}\n\nimpl S {\n    pub fn x(&self) -> u32 {\n        self.x\n    }\n}\n\npub fn make() -> S {\n    S { x: 1 }\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "make", "src/b.rs");
    refused(&answer, "BLOCKED");
}

#[test]
fn moved_code_using_only_public_members_of_a_sibling_type_still_moves() {
    let root = repository(
        "public-members",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct S {\n    pub x: u32,\n    hidden: u32,\n}\n\nimpl S {\n    #[must_use]\n    pub fn new() -> Self {\n        Self { x: 1, hidden: 2 }\n    }\n\n    #[must_use]\n    pub fn hidden(&self) -> u32 {\n        self.hidden\n    }\n}\n\n#[must_use]\npub fn get(s: &S) -> u32 {\n    s.x + s.hidden()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "get", "src/b.rs", "check");
}

#[test]
fn a_static_an_item_macro_declares_is_not_left_behind() {
    let root = repository(
        "thread-local",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::cell::Cell;\n\nthread_local! {\n    static COUNTER: Cell<u32> = const { Cell::new(0) };\n}\n\npub fn bump() -> u32 {\n    COUNTER.with(|cell| {\n        cell.set(cell.get() + 1);\n        cell.get()\n    })\n}\n\npub fn peek() -> u32 {\n    COUNTER.with(Cell::get)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "bump", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("COUNTER"),
        "{answer:?}"
    );
}

#[test]
fn a_crate_path_to_a_private_sibling_inside_the_moved_code_is_blocked() {
    let root = repository(
        "crate-path",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "fn secret() -> u32 {\n    1\n}\n\npub fn keep() -> u32 {\n    secret()\n}\n\npub fn get() -> u32 {\n    crate::a::secret() + 1\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "get", "src/b.rs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("crate::a::secret"),
        "{answer:?}"
    );
}

#[test]
fn a_crate_path_to_a_crate_visible_sibling_still_moves() {
    let root = repository(
        "crate-path-visible",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub(crate) fn shared() -> u32 {\n    1\n}\n\n#[must_use]\npub fn get() -> u32 {\n    crate::a::shared() + 1\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "get", "src/b.rs", "check");
}

#[test]
fn a_re_exported_trait_is_followed_to_its_methods_and_carried() {
    // `crate::t::Twice` re-exports `t::inner::Twice`: the re-export is followed, the trait's
    // methods are listed, and the moved method call takes the import with it.
    let root = repository(
        "reexported-trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod t;\n"),
            (
                "src/t.rs",
                "mod inner {\n    pub trait Twice {\n        fn twice(&self) -> u32;\n    }\n\n    impl Twice for u32 {\n        fn twice(&self) -> u32 {\n            self * 2\n        }\n    }\n}\n\npub use inner::Twice;\n",
            ),
            (
                "src/a.rs",
                "use crate::t::Twice;\n\n#[must_use]\npub fn moved(x: u32) -> u32 {\n    x.twice()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
    let b = fs::read_to_string(root.join("src/b.rs")).expect("b.rs");
    assert!(b.contains("use crate::t::Twice;"), "{b}");
}

#[test]
fn a_trait_whose_methods_cannot_be_listed_keeps_the_move_partial() {
    // `crate::t::Twice` comes through a glob re-export: what it names cannot be read from `t`,
    // so whether the moved method call needs it stays open. (A standard trait such as
    // `std::error::Error` is listed and carried: see `move_symbol_residuals`.)
    let root = repository(
        "glob-reexported-trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod t;\n"),
            (
                "src/t.rs",
                "mod inner {\n    pub trait Twice {\n        fn twice(&self) -> u32;\n    }\n\n    impl Twice for u32 {\n        fn twice(&self) -> u32 {\n            self * 2\n        }\n    }\n}\n\npub use inner::*;\n",
            ),
            (
                "src/a.rs",
                "use crate::t::Twice;\n\n#[must_use]\npub fn moved(x: u32) -> u32 {\n    x.twice()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "moved", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains("crate::t::Twice"), "{uncertain}");
}

#[test]
fn a_parameter_named_like_a_private_sibling_does_not_block() {
    let root = repository(
        "shadow",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "fn seed() -> u32 {\n    1\n}\n\npub fn keep() -> u32 {\n    seed()\n}\n\n#[must_use]\npub fn moved(seed: u32) -> u32 {\n    let total = seed + 1;\n    [total].iter().map(|seed| seed + 1).sum()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
}

#[test]
fn a_parameter_named_like_a_public_sibling_is_not_imported() {
    let root = repository(
        "shadow-public",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn seed() -> u32 {\n    1\n}\n\n#[must_use]\npub fn moved(seed: u32) -> u32 {\n    seed + 1\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
    let written = read(&root, "src/b.rs");
    assert!(!written.contains("use crate::a::seed;"), "{written}");
}

#[test]
fn a_sibling_called_after_a_local_of_its_name_is_still_carried() {
    let root = repository(
        "shadow-called",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn seed() -> u32 {\n    1\n}\n\n#[must_use]\npub fn moved() -> u32 {\n    let first = seed();\n    let seed = 2;\n    first + seed\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use crate::a::seed;"));
}

#[test]
fn a_return_type_before_a_body_is_not_a_struct_literal() {
    let root = repository(
        "return-type",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Point {\n    x: i32,\n}\n\nimpl Point {\n    #[must_use]\n    pub fn new(x: i32) -> Self {\n        Self { x }\n    }\n\n    #[must_use]\n    pub fn x(&self) -> i32 {\n        self.x\n    }\n}\n\n#[must_use]\npub fn origin() -> Point {\n    Point::new(0)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "Point", "src/b.rs", "check");
}

// ---------------------------------------------------------------------------------------------
// Glob imports
// ---------------------------------------------------------------------------------------------

#[test]
fn a_caller_fed_through_a_glob_re_export_keeps_compiling() {
    let root = repository(
        "glob-chain",
        &[
            ("src/lib.rs", "pub mod x;\n"),
            (
                "src/x/mod.rs",
                "mod a;\npub mod b;\nmod c;\n\npub use a::*;\n",
            ),
            ("src/x/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "src/x/b.rs",
                "use super::*;\n\n#[must_use]\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
            ("src/x/c.rs", "pub fn c() -> u32 {\n    3\n}\n"),
        ],
    );
    complete_move_builds(&root, "src/x/a.rs", "helper", "src/x/c.rs", "check");
    assert!(read(&root, "src/x/a.rs").contains("pub use crate::x::c::helper;"));
}

#[test]
fn a_second_glob_supplying_the_name_is_a_conflict() {
    let root = repository(
        "glob-ambiguous",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub mod c;\npub mod d;\n",
            ),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/b.rs", B_PLAIN),
            ("src/c.rs", "pub fn helper() -> u32 {\n    100\n}\n"),
            (
                "src/d.rs",
                "use crate::b::*;\nuse crate::c::*;\n\npub fn run() -> u32 {\n    helper() + other()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert!(
        details(refused(&answer, "CONFLICT")).contains("src/d.rs"),
        "{answer:?}"
    );
}

#[test]
fn a_destination_glob_supplying_the_name_is_a_conflict() {
    let root = repository(
        "glob-shadow",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/c.rs", "pub fn helper() -> u32 {\n    100\n}\n"),
            (
                "src/b.rs",
                "use crate::c::*;\n\npub fn run() -> u32 {\n    helper()\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn run_calls_the_helper_of_c() {\n        assert_eq!(super::run(), 100);\n    }\n}\n",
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
fn a_destination_glob_of_the_old_module_is_no_conflict() {
    let root = repository(
        "glob-old",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn helper() -> u32 {\n    1\n}\n\npub fn keep() -> u32 {\n    2\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::*;\n\n#[must_use]\npub fn run() -> u32 {\n    helper() + keep()\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "helper", "src/b.rs", "check");
}

// ---------------------------------------------------------------------------------------------
// Aliases and crate roots
// ---------------------------------------------------------------------------------------------

#[test]
fn a_destination_alias_of_the_moved_item_keeps_binding() {
    let root = repository(
        "dest-alias",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "src/b.rs",
                "use crate::a::helper as h;\n\n#[must_use]\npub fn run() -> u32 {\n    h()\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "helper", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use crate::b::helper as h;"));
}

#[test]
fn moving_a_library_item_into_src_main_rs_is_blocked() {
    let root = repository(
        "into-main",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "src/c.rs",
                "use crate::a::helper;\n\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
            (
                "src/main.rs",
                "fn main() {\n    println!(\"{}\", fixture::c::run());\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/main.rs");
    refused(&answer, "BLOCKED");
}

#[test]
fn moving_a_binary_item_from_src_main_rs_into_src_lib_rs_is_blocked() {
    let root = repository(
        "out-of-main",
        &[
            ("src/lib.rs", "pub mod c;\n"),
            ("src/c.rs", "pub fn run() -> u32 {\n    7\n}\n"),
            (
                "src/main.rs",
                "fn helper() -> u32 {\n    1\n}\n\nfn main() {\n    println!(\"{}\", helper() + fixture::c::run());\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/main.rs", "helper", "src/lib.rs");
    refused(&answer, "BLOCKED");
}

#[test]
fn a_move_inside_the_binary_crate_still_plans() {
    let root = repository(
        "within-main",
        &[
            ("src/lib.rs", "pub mod c;\n"),
            ("src/c.rs", "pub fn run() -> u32 {\n    7\n}\n"),
            ("src/util.rs", "pub fn other() -> u32 {\n    0\n}\n"),
            (
                "src/main.rs",
                "mod util;\n\nfn helper() -> u32 {\n    1\n}\n\nfn main() {\n    println!(\"{}\", helper() + util::other() + fixture::c::run());\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/main.rs", "helper", "src/util.rs", "check");
}

// ---------------------------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------------------------

#[test]
fn typescript_into_a_javascript_file_is_not_supported() {
    let root = repository(
        "ts-to-js",
        &[
            (
                "src/a.ts",
                "export function helper(x: number): number {\n  return x + 1;\n}\n",
            ),
            ("src/b.js", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.ts",
                "import { helper } from './a';\nconsole.log(helper(1));\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.ts", "helper", "src/b.js");
    refused(&answer, "NOT_SUPPORTED");
}

#[test]
fn javascript_into_a_typescript_file_is_partial() {
    let root = repository(
        "js-to-ts",
        &[
            (
                "src/a.js",
                "export function helper(x) {\n  return x + 1;\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.js", "helper", "src/b.ts");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
}

#[test]
fn destructured_top_level_bindings_are_siblings() {
    let root = repository(
        "js-destructured",
        &[
            (
                "src/a.mjs",
                "export const { first, second } = { first: 1, second: 2 };\nconst [low, high] = [1, 9];\n\nexport function span() {\n  return high - low + first;\n}\n\nexport function keep() {\n  return low;\n}\n",
            ),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.mjs",
                "import { span } from './a.mjs';\nconsole.log(span());\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "span", "src/b.mjs");
    let reasons = details(refused(&answer, "BLOCKED"));
    assert!(
        reasons.contains("low") && reasons.contains("high"),
        "{reasons}"
    );
}

#[test]
fn an_exported_destructured_binding_is_imported() {
    let root = repository(
        "js-destructured-exported",
        &[
            (
                "src/a.mjs",
                "export const { first, second: [, last] } = { first: 1, second: [2, 3] };\n\nexport function span() {\n  return last - first;\n}\n",
            ),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.mjs",
                "import { span } from './a.mjs';\nconsole.log(span());\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "span", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let written = read(&root, "src/b.mjs");
    // Names from one module share one statement.
    assert!(
        written.contains("import { last, first } from './a.mjs';")
            || written.contains("import { first, last } from './a.mjs';"),
        "{written}"
    );
    assert_eq!(node(&root, "src/main.mjs"), Ok(()));
}

#[test]
fn a_script_destination_alias_of_the_moved_function_imports_itself() {
    let root = repository(
        "js-dest-alias",
        &[
            ("src/a.mjs", "export function helper() {\n  return 1;\n}\n"),
            (
                "src/b.mjs",
                "import { helper as h } from './a.mjs';\n\nexport function run() {\n  return h();\n}\n",
            ),
            (
                "src/main.mjs",
                "import { run } from './b.mjs';\nimport { helper } from './a.mjs';\nconsole.log(run() + helper());\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    let written = read(&root, "src/b.mjs");
    assert!(
        written.contains("import { helper as h } from './b.mjs';"),
        "{written}"
    );
    assert_eq!(node(&root, "src/main.mjs"), Ok(()));
}

#[test]
fn moved_code_assigning_a_top_level_let_is_blocked() {
    let root = repository(
        "js-let",
        &[
            (
                "src/a.mjs",
                "export let counter = 0;\n\nexport function bump() {\n  counter += 1;\n  return counter;\n}\n",
            ),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.mjs",
                "import { bump } from './a.mjs';\nconsole.log(bump());\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "bump", "src/b.mjs");
    assert!(
        details(refused(&answer, "BLOCKED")).contains("counter"),
        "{answer:?}"
    );
}

#[test]
fn a_function_after_an_expression_bodied_arrow_is_still_top_level() {
    let root = repository(
        "js-arrow",
        &[
            (
                "src/a.mjs",
                "export const twice = (x) => x * 2;\n\nexport function helper(x) {\n  return twice(x);\n}\n",
            ),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
            (
                "src/main.mjs",
                "import { helper } from './a.mjs';\nconsole.log(helper(2));\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    assert_eq!(node(&root, "src/main.mjs"), Ok(()));
}

// ---------------------------------------------------------------------------------------------
// Where inserted lines land
// ---------------------------------------------------------------------------------------------

#[test]
fn an_old_file_left_with_only_the_re_export_starts_with_it() {
    let root = repository(
        "leading-blank",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, state) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    assert_eq!(read(&root, "src/a.rs"), "pub use crate::b::helper;\n");
}

#[test]
fn a_carried_import_is_sorted_into_the_destination_block() {
    let root = repository(
        "unsorted",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod util;\n"),
            ("src/util.rs", "pub fn add(x: u32) -> u32 {\n    x + 1\n}\n"),
            (
                "src/a.rs",
                "use crate::util::add;\n\npub fn helper() -> u32 {\n    add(1)\n}\n",
            ),
            (
                "src/b.rs",
                "use std::fmt::Write;\n\npub fn other(out: &mut String) {\n    out.write_str(\"x\").ok();\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let written = read(&root, "src/b.rs");
    assert!(
        written.starts_with("use crate::util::add;\nuse std::fmt::Write;\n"),
        "{written}"
    );
}

#[test]
fn a_created_module_is_declared_where_rustfmt_sorts_it() {
    let root = repository(
        "mod-sorted",
        &[
            ("src/lib.rs", "pub mod a;\npub mod z;\n"),
            ("src/a.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("src/z.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "helper", "src/m.rs", "check");
    assert_eq!(
        read(&root, "src/lib.rs"),
        "pub mod a;\npub(crate) mod m;\npub mod z;\n"
    );
}

#[test]
fn a_replaced_script_import_leaves_one_blank_line() {
    let root = repository(
        "js-blank",
        &[
            (
                "src/a.mjs",
                "import { join } from 'node:path';\n\nexport function helper(x) {\n  return join('a', x);\n}\n\nexport function keep() {\n  return helper('b');\n}\n",
            ),
            ("src/b.mjs", "export function other() {\n  return 0;\n}\n"),
        ],
    );
    let (answer, state) = plan(&root, "src/a.mjs", "helper", "src/b.mjs");
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    apply(&state, &answer);
    let source = read(&root, "src/a.mjs");
    assert!(!source.contains("\n\n\n"), "{source:?}");
    assert!(
        source.starts_with("import { helper } from './b.mjs';\n\nexport function keep()"),
        "{source:?}"
    );
}
