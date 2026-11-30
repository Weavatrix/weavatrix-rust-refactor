//! Adversarial checks of the `move_symbol` residual fixes: near variants of the five confirmed
//! blockers (glob shadows through inline modules, item-macro names, trait imports, writes to an
//! imported `let`, `TypeScript` `type` imports) that the fixes must keep refusing, keep
//! `PARTIAL`, or plan `COMPLETE` and apply so the fixture still builds (`cargo check` or
//! `cargo test`) or still prints the same under `node`.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";
const B_PLAIN: &str = "#[must_use]\npub fn other() -> u32 {\n    0\n}\n";
const A_HELPER: &str = "#[must_use]\npub fn helper() -> u32 {\n    1\n}\n";
const JS_B: &str = "export function other() {\n  return 0;\n}\n";
const TS_B: &str = "export function other(): number {\n  return 0;\n}\n";
const PACKAGE: &str = "{\"name\":\"fixture\",\"type\":\"module\"}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-move-p0b-{}-{name}", std::process::id()));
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
        fs::write(root.join("package.json"), PACKAGE).expect("package");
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

/// Asserts the move is planned but kept `PARTIAL`, naming `mention` among its doubts.
fn partial(answer: &Value, mention: &str) {
    assert_eq!(status(answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(answer), "PARTIAL", "{answer:?}");
    let uncertain = format!("{:?}", answer.get("uncertainReferences"));
    assert!(uncertain.contains(mention), "{uncertain}");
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

// ---------------------------------------------------------------------------------------------
// 1. Destination globs
// ---------------------------------------------------------------------------------------------

#[test]
fn a_glob_through_two_inline_modules_is_a_conflict() {
    let root = repository(
        "glob-two-levels",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", A_HELPER),
            (
                "src/b.rs",
                "use self::outer::*;\n\nmod outer {\n    pub use self::inner::*;\n\n    pub mod inner {\n        #[must_use]\n        pub fn helper() -> u32 {\n            100\n        }\n    }\n}\n\n#[must_use]\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    refused(&answer, "CONFLICT");
}

#[test]
fn a_crate_root_glob_fed_by_an_inline_module_is_a_conflict() {
    let root = repository(
        "glob-root-inline",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub use self::util::*;\n\nmod util {\n    #[must_use]\n    pub fn helper() -> u32 {\n        100\n    }\n}\n",
            ),
            ("src/a.rs", A_HELPER),
            (
                "src/b.rs",
                "use super::*;\n\n#[must_use]\npub fn run() -> u32 {\n    helper()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    refused(&answer, "CONFLICT");
}

#[test]
fn a_destination_test_module_with_a_second_glob_keeps_the_move_partial() {
    // After the move `use super::*` and `use crate::c::*` both supply `helper` (E0659).
    let root = repository(
        "glob-test-module",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", A_HELPER),
            (
                "src/c.rs",
                "#[must_use]\npub fn helper() -> u32 {\n    100\n}\n",
            ),
            (
                "src/b.rs",
                "#[must_use]\npub fn run() -> u32 {\n    0\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    use crate::c::*;\n\n    #[test]\n    fn helper_is_c() {\n        assert_eq!(helper() + run(), 100);\n    }\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "helper", "src/b.rs");
    partial(&answer, "helper");
}

#[test]
fn a_glob_of_enum_variants_named_like_the_item_keeps_the_move_partial() {
    let root = repository(
        "glob-enum",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "/// Marker.\npub struct Fast;\n"),
            (
                "src/b.rs",
                "use self::Mode::*;\n\n/// Mode.\npub enum Mode {\n    Fast,\n    Slow,\n}\n\n#[must_use]\npub fn pick(m: &Mode) -> u32 {\n    match m {\n        Fast => 1,\n        Slow => 2,\n    }\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "Fast", "src/b.rs");
    partial(&answer, "Mode");
}

#[test]
fn a_prelude_name_the_destination_uses_keeps_the_move_partial() {
    let root = repository(
        "prelude-result",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "/// Short result.\npub type Result<T> = std::result::Result<T, String>;\n",
            ),
            (
                "src/b.rs",
                "/// Parses.\n///\n/// # Errors\n/// Bad input.\npub fn parse(s: &str) -> Result<u32, std::num::ParseIntError> {\n    s.parse()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "Result", "src/b.rs");
    partial(&answer, "Result");
}

#[test]
fn a_private_glob_of_another_module_supplies_nothing_and_the_move_completes() {
    let root = repository(
        "glob-private",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", A_HELPER),
            (
                "src/c.rs",
                "use self::inner::*;\n\nmod inner {\n    #[must_use]\n    pub fn helper() -> u32 {\n        100\n    }\n}\n\n#[must_use]\npub fn cee() -> u32 {\n    helper()\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::c::*;\n\n#[must_use]\npub fn run() -> u32 {\n    cee()\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "helper", "src/b.rs", "check");
}

// ---------------------------------------------------------------------------------------------
// 2. Item macros
// ---------------------------------------------------------------------------------------------

#[test]
fn an_item_macro_name_read_in_a_format_capture_is_blocked() {
    let root = repository(
        "macro-capture",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! make_static {\n    ($n:ident, $v:expr) => {\n        pub static $n: u32 = $v;\n    };\n}\n\nmake_static!(LIMIT, 5);\n\n#[must_use]\npub fn peek() -> u32 {\n    LIMIT\n}\n\n#[must_use]\npub fn shown() -> String {\n    format!(\"{LIMIT}\")\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "shown", "src/b.rs");
    let details = format!("{:?}", refused(&answer, "BLOCKED").get("details"));
    assert!(details.contains("LIMIT"), "{details}");
}

#[test]
fn every_name_a_braced_item_macro_passes_is_blocked() {
    let root = repository(
        "macro-braces",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! consts {\n    ($($n:ident = $v:expr;)*) => {\n        $(pub const $n: u32 = $v;)*\n    };\n}\n\nconsts! {\n    LOW = 1;\n    HIGH = 9;\n}\n\n#[must_use]\npub fn span() -> u32 {\n    HIGH - LOW\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "span", "src/b.rs");
    let details = format!("{:?}", refused(&answer, "BLOCKED").get("details"));
    assert!(
        details.contains("LOW") && details.contains("HIGH"),
        "{details}"
    );
}

#[test]
fn names_an_include_may_declare_keep_the_move_partial() {
    let root = repository(
        "macro-include",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/gen.rs", "pub const LIMIT: u32 = 5;\n"),
            (
                "src/a.rs",
                "include!(\"gen.rs\");\n\n#[must_use]\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    partial(&answer, "LIMIT");
}

// ---------------------------------------------------------------------------------------------
// 3. Trait imports
// ---------------------------------------------------------------------------------------------

#[test]
fn fmt_write_is_carried_under_an_alias_beside_the_destinations_io_write() {
    let root = repository(
        "trait-two-writes",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::fmt::Write;\n\n#[must_use]\npub fn render(n: u32) -> String {\n    let mut out = String::new();\n    let _ = write!(out, \"{n}\");\n    out\n}\n",
            ),
            (
                "src/b.rs",
                "use std::io::Write;\n\n/// Dumps.\n///\n/// # Errors\n/// I/O.\npub fn dump(out: &mut Vec<u8>) -> std::io::Result<()> {\n    writeln!(out, \"x\")\n}\n",
            ),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "render", "src/b.rs", "check");
    assert!(read(&root, "src/b.rs").contains("use std::fmt::Write as _;"));
}

#[test]
fn an_anonymous_trait_import_dropped_from_the_old_file_is_named_in_the_adjustment() {
    // `use ... as _` binds no name, so the adjustment names the path it imported.
    let text = |a: &str| {
        let root = repository(
            "trait-anon-adjustment",
            &[
                ("src/lib.rs", "pub mod a;\npub mod b;\n"),
                ("src/a.rs", a),
                ("src/b.rs", B_PLAIN),
            ],
        );
        let (answer, _) = plan(&root, "src/a.rs", "render", "src/b.rs");
        format!("{:?}", answer.get("adjustments"))
    };
    let source = "use std::fmt::Write as _;\n\n#[must_use]\npub fn render(n: u32) -> String {\n    let mut out = String::new();\n    let _ = write!(out, \"{n}\");\n    out\n}\n";
    for adjustments in [text(source), text(&source.replace('\n', "\r\n"))] {
        assert!(
            adjustments.contains("removed the import of std::fmt::Write as _ from src/a.rs"),
            "{adjustments}"
        );
        assert!(!adjustments.contains("import of  from"), "{adjustments}");
    }
}

#[test]
fn a_grouped_trait_import_is_narrowed_in_the_old_file() {
    let root = repository(
        "trait-group",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::{fmt::Write, io::Read};\n\n#[must_use]\npub fn render(n: u32) -> String {\n    let mut out = String::new();\n    let _ = write!(out, \"{n}\");\n    out\n}\n\n#[must_use]\npub fn slurp(mut f: std::fs::File) -> String {\n    let mut s = String::new();\n    let _ = f.read_to_string(&mut s);\n    s\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "render", "src/b.rs", "check");
    assert!(!read(&root, "src/a.rs").contains("Write"));
}

#[test]
fn a_retargeted_import_beside_a_cfg_import_leaves_the_attribute_on_its_line() {
    let root = repository(
        "retarget-cfg",
        &[
            (
                "src/lib.rs",
                "pub mod c;\npub mod evidence;\npub mod m;\npub mod util;\n",
            ),
            (
                "src/evidence.rs",
                "#[must_use]\npub fn declaring_file() -> u32 {\n    1\n}\n\n#[must_use]\npub fn read_source() -> u32 {\n    2\n}\n",
            ),
            ("src/m.rs", "#[must_use]\npub fn em() -> u32 {\n    0\n}\n"),
            (
                "src/util.rs",
                "#[must_use]\npub fn noop() -> u32 {\n    0\n}\n",
            ),
            (
                "src/c.rs",
                "use crate::evidence::{declaring_file, read_source};\n#[cfg(test)]\nuse crate::util::noop;\n\n#[must_use]\npub fn run() -> u32 {\n    declaring_file() + read_source()\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(super::noop(), 0);\n    }\n}\n",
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
    assert_eq!(cargo(&root, "build"), Ok(()), "{}", read(&root, "src/c.rs"));
    assert!(read(&root, "src/c.rs").contains("#[cfg(test)]\nuse crate::util::noop;\n"));
}

#[test]
fn moving_the_last_item_of_a_file_without_a_final_newline() {
    let root = repository(
        "eof-no-newline",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "#[must_use]\npub fn keep() -> u32 {\n    1\n}\n\n#[must_use]\npub fn moved() -> u32 {\n    2\n}",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    complete_move_builds(&root, "src/a.rs", "moved", "src/b.rs", "check");
    let source = read(&root, "src/a.rs");
    assert!(
        source.ends_with("}\n") && !source.ends_with("\n\n"),
        "{source:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// 4. Writes to an imported top-level binding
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
fn writes_to_an_imported_let_in_further_forms_are_blocked() {
    for (index, body) in [
        "  const s = `${counter = 5}`;\n  console.log(s);",
        "  [...counter] = [0];",
        "  ({ ...counter } = { a: 1 });",
        "  [{ counter }] = [{ counter: 0 }];",
        "  for ({ counter } of [{ counter: 0 }]) {\n  }",
        "  counter ||= 1;",
        "  counter\n    = 0;",
        "  for (counter = 0; counter < 1; counter += 1) {\n  }",
        "  const f = () => (counter = 0);\n  f();",
        "  ({ counter = 4 } = {});",
        "  counter--;",
    ]
    .iter()
    .enumerate()
    {
        let root = js_let(&format!("js-let-more-{index}"), body);
        let (answer, _) = plan(&root, "src/a.mjs", "reset", "src/b.mjs");
        let details = format!("{:?}", refused(&answer, "BLOCKED").get("details"));
        assert!(details.contains("counter"), "{body}: {details}");
    }
}

#[test]
fn a_var_written_by_for_of_is_blocked() {
    let root = repository(
        "js-var",
        &[
            (
                "src/a.mjs",
                "export var counter = 3;\n\nexport function bump() {\n  return counter;\n}\n\nexport function reset() {\n  for (counter of [0]) {\n  }\n  return counter;\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { bump, reset } from './a.mjs';\nconsole.log(bump(), reset());\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.mjs", "reset", "src/b.mjs");
    refused(&answer, "BLOCKED");
}

#[test]
fn a_typescript_let_written_by_destructuring_is_blocked() {
    let root = repository(
        "ts-let",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export let counter: number = 3;\n\nexport function bump(): number {\n  return counter;\n}\n\nexport function reset(): number {\n  [counter] = [0];\n  return counter;\n}\n",
            ),
            ("src/b.ts", TS_B),
            (
                "src/main.ts",
                "import { bump, reset } from './a.ts';\nconsole.log(bump(), reset());\n",
            ),
        ],
    );
    let (answer, _) = plan(&root, "src/a.ts", "reset", "src/b.ts");
    refused(&answer, "BLOCKED");
}

#[test]
fn a_function_expression_named_like_a_sibling_inside_a_call_does_not_hide_it() {
    let root = repository(
        "js-callback-name",
        &[
            (
                "src/a.mjs",
                "export function compare(a, b) {\n  return a - b;\n}\n\nexport function moved(items) {\n  const sorted = [...items].sort(function compare(x, y) {\n    return y - x;\n  });\n  return compare(sorted[0], sorted[1]);\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { moved } from './a.mjs';\nconsole.log(moved([1, 3, 2]));\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.mjs", "moved", "src/b.mjs", "src/main.mjs");
    assert!(read(&root, "src/b.mjs").contains("import { compare } from './a.mjs';"));
}

// ---------------------------------------------------------------------------------------------
// 5. TypeScript `type` imports
// ---------------------------------------------------------------------------------------------

#[test]
fn type_modifiers_survive_in_every_import_shape() {
    let root = repository(
        "ts-type-shapes",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export interface Opts {\n  x: number;\n}\n\nexport type Other = { y: number };\n\nexport function f(o: Opts): number {\n  return o.x;\n}\n",
            ),
            ("src/b.ts", TS_B),
            (
                "src/main.ts",
                "import { type Opts, f } from './a.ts';\nimport { type Opts as O2 } from './a.ts';\nimport type { Opts as O3, Other } from './a.ts';\nconst o: Opts = { x: 1 };\nconst p: O2 = { x: 2 };\nconst q: O3 = { x: 3 };\nconst r: Other = { y: 4 };\nconsole.log(f(o) + f(p) + f(q) + r.y);\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.ts", "Opts", "src/b.ts", "src/main.ts");
    let main = read(&root, "src/main.ts");
    for expected in [
        "import { f } from './a.ts';",
        "import type { Opts } from './b.ts';",
        "import { type Opts as O2 } from './b.ts';",
        "import type { Other } from './a.ts';",
        "import type { Opts as O3 } from './b.ts';",
    ] {
        assert!(main.contains(expected), "{expected}\n{main}");
    }
}

#[test]
fn a_type_re_export_is_retargeted_as_a_type() {
    let root = repository(
        "ts-type-reexport",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export interface Opts {\n  x: number;\n}\n\nexport function f(o: Opts): number {\n  return o.x;\n}\n",
            ),
            ("src/b.ts", TS_B),
            ("src/index.ts", "export { f, type Opts } from './a.ts';\n"),
            (
                "src/main.ts",
                "import { f, type Opts } from './index.ts';\nconst o: Opts = { x: 1 };\nconsole.log(f(o));\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.ts", "Opts", "src/b.ts", "src/main.ts");
    assert_eq!(
        read(&root, "src/index.ts"),
        "export { f } from './a.ts';\nexport type { Opts } from './b.ts';\n"
    );
}

#[test]
fn a_crlf_typescript_move_writes_no_bare_line_feed() {
    let root = repository(
        "ts-crlf",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export interface Opts {\r\n  x: number;\r\n}\r\n\r\nexport function f(o: Opts): number {\r\n  return o.x;\r\n}\r\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\r\n  return 0;\r\n}\r\n",
            ),
            (
                "src/main.ts",
                "import { f, type Opts } from './a.ts';\r\nconst o: Opts = { x: 1 };\r\nconsole.log(f(o));\r\n",
            ),
        ],
    );
    complete_script_move_runs(&root, "src/a.ts", "Opts", "src/b.ts", "src/main.ts");
    for file in ["src/a.ts", "src/b.ts", "src/main.ts"] {
        let text = read(&root, file);
        assert!(!text.replace("\r\n", "").contains('\n'), "{file}: {text:?}");
    }
}

#[test]
fn an_extensionless_typescript_repository_stays_extensionless() {
    let root = repository(
        "ts-extensionless",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export interface Opts {\n  x: number;\n}\n\nexport function f(o: Opts): number {\n  return o.x;\n}\n",
            ),
            ("src/b.ts", TS_B),
            (
                "src/main.ts",
                "import { f, type Opts } from './a';\nconst o: Opts = { x: 1 };\nconsole.log(f(o));\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.ts", "Opts", "src/b.ts");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    assert!(read(&root, "src/a.ts").starts_with("import type { Opts } from './b';\n"));
    let main = read(&root, "src/main.ts");
    assert!(
        main.starts_with("import { f } from './a';\nimport type { Opts } from './b';\n"),
        "{main}"
    );
}
