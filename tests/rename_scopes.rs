//! What the new name already means where a rename puts it, and which uses of the old name a
//! rename may claim.
//!
//! A rename is only safe when every renamed reference still resolves to the renamed symbol and
//! nothing that resolved elsewhere starts resolving to it. These fixtures pin the scope rules
//! that decide both: inline modules and glob imports, block items and block-level `use`, the
//! functions around a call, the module scope, the prelude, builtins and globals, and the import
//! that binds a renamed call. Each behaviour was also checked outside the plan: the applied
//! fixture was compiled with cargo, run with node or imported with python.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

/// One requested rename: the symbol's name, its file, optionally its line, and the new name.
type Request<'a> = (&'a str, &'a str, Option<u32>, &'a str);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-scopes-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    if !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    root
}

fn id_of(state: &RepositoryState, name: &str, file: &str, line: Option<u32>) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node.span.as_ref().is_some_and(|span| {
                    span.file.replace('\\', "/") == file
                        && line.is_none_or(|wanted| span.start.line == wanted)
                })
        })
        .map_or_else(
            || panic!("{name} in {file} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

fn arguments(
    state: &RepositoryState,
    renames: &[Request<'_>],
    batch: bool,
) -> (&'static str, Value) {
    let entries = renames
        .iter()
        .map(|(symbol, file, line, new_name)| {
            json!({"symbol": id_of(state, symbol, file, *line), "new_name": *new_name})
        })
        .collect::<Vec<_>>();
    if batch {
        ("rename_related_symbols", json!({"renames": entries}))
    } else {
        (
            "rename_symbol",
            entries.first().cloned().expect("one rename"),
        )
    }
}

/// Previews the renames through `rename_symbol` (one) or `rename_related_symbols` (`batch`).
fn preview(name: &str, files: &[(&str, &str)], renames: &[Request<'_>], batch: bool) -> Value {
    let root = fixture(name, files);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state();
    let (tool, arguments) = arguments(state, renames, batch);
    RefactorSession::read_only()
        .call(state, tool, &arguments)
        .expect("tool")
}

/// Previews one rename, applies it with the token, and returns the preview and the tree.
fn applied(name: &str, files: &[(&str, &str)], rename: Request<'_>) -> (Value, PathBuf) {
    let root = fixture(name, files);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state();
    let session = RefactorSession::new(true);
    let (tool, arguments) = arguments(state, &[rename], false);
    let answer = session.call(state, tool, &arguments).expect("tool");
    let token = answer
        .get("confirmToken")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no token: {answer:?}"))
        .to_owned();
    let mut apply = arguments;
    if let Some(object) = apply.as_object_mut() {
        object.insert("mode".to_owned(), json!("apply"));
        object.insert("confirm_token".to_owned(), json!(token));
    }
    let written = session.call(state, tool, &apply).expect("tool");
    assert_eq!(status(&written), "APPLIED", "{written:?}");
    (answer, root)
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("readable")
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A plan that claims every site is proven.
fn claims_complete(answer: &Value) -> bool {
    matches!(status(answer), "PLANNED" | "PREVIEW_OK")
        && answer.get("completeness").and_then(Value::as_str) == Some("COMPLETE")
}

fn conflict(answer: &Value, kind: &str, file: &str, line: u64) -> bool {
    answer
        .get("conflicts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|entry| {
            entry.get("kind").and_then(Value::as_str) == Some(kind)
                && entry.get("file").and_then(Value::as_str) == Some(file)
                && entry.get("line").and_then(Value::as_u64) == Some(line)
        })
}

/// Whether the plan edits `path` on 1-based `line`.
fn edits_line(answer: &Value, path: &str, line: u64) -> bool {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|file| file.get("path").and_then(Value::as_str) == Some(path))
        .flat_map(|file| {
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .any(|edit| edit.get("startLine").and_then(Value::as_u64) == Some(line))
}

fn listed(answer: &Value, path: &str, line: u64) -> bool {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some(path)
                && entry.get("line").and_then(Value::as_u64) == Some(line)
        })
}

const PY_CORE: (&str, &str) = (
    "pkg/core.py",
    "def resolve_target(x):\n    return x * 2\n\n\ndef other(x):\n    return x\n",
);
const JS_PKG: (&str, &str) = ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n");
const JS_PACK: (&str, &str) = (
    "src/pack.mjs",
    "export function packRecords(list) {\n  return list.length\n}\n\nexport function other() {\n  return 0\n}\n",
);
const RUST_A: (&str, &str) = ("src/a.rs", "pub fn alpha() -> u8 {\n    1\n}\n");

// ---------------------------------------------------------------------------------------------
// Rust modules: inline `mod` blocks, globs and block items bind names of their own. Renaming
// `alpha` to `beta` where one of them already has a `beta` is E0255 or, through a glob or a
// block item, a call that silently goes to the other function.
// ---------------------------------------------------------------------------------------------

const INLINE_USE: [(&str, &str); 2] = [
    ("src/lib.rs", "pub mod a;\n"),
    (
        "src/a.rs",
        "pub fn alpha() -> u8 {\n    1\n}\n\npub mod inner {\n    use super::alpha;\n\n    fn beta() -> u8 {\n        2\n    }\n\n    pub fn x() -> u8 {\n        alpha()\n    }\n\n    pub fn y() -> u8 {\n        beta()\n    }\n}\n",
    ),
];

#[test]
fn an_inline_module_importing_the_item_beside_its_own_item_of_the_new_name_is_a_conflict() {
    let answer = preview(
        "inline-use",
        &INLINE_USE,
        &[("alpha", "src/a.rs", Some(1), "beta")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(conflict(&answer, "NAME_TAKEN", "src/a.rs", 8), "{answer:?}");
}

#[test]
fn an_inline_module_collision_is_a_conflict_in_a_batch_too() {
    let answer = preview(
        "inline-use-batch",
        &INLINE_USE,
        &[("alpha", "src/a.rs", Some(1), "beta")],
        true,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
}

#[test]
fn another_files_inline_module_importing_the_item_is_a_conflict() {
    let answer = preview(
        "inline-use-other-file",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            RUST_A,
            (
                "src/c.rs",
                "pub mod inner {\n    use crate::a::alpha;\n\n    pub fn beta() -> u8 {\n        2\n    }\n\n    pub fn x() -> u8 {\n        alpha()\n    }\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "beta")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(conflict(&answer, "NAME_TAKEN", "src/c.rs", 4), "{answer:?}");
}

#[test]
fn a_child_module_glob_shadowed_by_its_own_item_is_a_capture() {
    let answer = preview(
        "glob-child",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn alpha() -> u8 {\n    1\n}\n\npub mod inner {\n    use super::*;\n\n    fn beta() -> u8 {\n        2\n    }\n\n    pub fn x() -> u8 {\n        alpha()\n    }\n\n    pub fn y() -> u8 {\n        beta()\n    }\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", Some(1), "beta")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(conflict(&answer, "CAPTURE", "src/a.rs", 8), "{answer:?}");
}

#[test]
fn a_glob_importing_file_with_an_item_of_the_new_name_is_a_capture() {
    let answer = preview(
        "glob-file",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            RUST_A,
            (
                "src/c.rs",
                "use crate::a::*;\n\nfn beta() -> u8 {\n    2\n}\n\npub fn x() -> u8 {\n    alpha()\n}\n\npub fn y() -> u8 {\n    beta()\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "beta")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(conflict(&answer, "CAPTURE", "src/c.rs", 3), "{answer:?}");
}

#[test]
fn a_block_item_of_the_new_name_around_a_nested_fn_is_a_capture() {
    let answer = preview(
        "block-item",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            RUST_A,
            (
                "src/c.rs",
                "use crate::a::alpha;\n\npub fn outer() -> u8 {\n    fn proven() -> u8 {\n        5\n    }\n    fn inner() -> u8 {\n        alpha()\n    }\n    inner() + proven()\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "proven")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(conflict(&answer, "CAPTURE", "src/c.rs", 4), "{answer:?}");
}

/// The `use super::*` of a test module is the commonest glob there is: the call through it is
/// the item, and is renamed with it.
#[test]
fn a_call_through_a_test_modules_glob_is_renamed_and_the_plan_is_complete() {
    let (answer, root) = applied(
        "glob-tests",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn alpha() -> u8 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn t() {\n        assert_eq!(Some(2).map(|alpha| alpha + 1), Some(3));\n        assert_eq!(alpha(), 1);\n    }\n}\n",
            ),
        ],
        ("alpha", "src/a.rs", Some(1), "first"),
    );
    assert!(claims_complete(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        "pub fn first() -> u8 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn t() {\n        assert_eq!(Some(2).map(|alpha| alpha + 1), Some(3));\n        assert_eq!(first(), 1);\n    }\n}\n"
    );
}

// ---------------------------------------------------------------------------------------------
// The new name already resolves somewhere — the Rust prelude, a Python builtin, a JavaScript
// global — in a file the rename binds it in. The renamed import would shadow it there: `drop(s)`
// fails with E0061, `len(items)` doubles a list, `parseInt('42', 10)` returns 2.
// ---------------------------------------------------------------------------------------------

#[test]
fn renaming_onto_a_prelude_name_used_in_a_binding_file_is_a_conflict() {
    let answer = preview(
        "prelude-shadow",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            RUST_A,
            (
                "src/c.rs",
                "use crate::a::alpha;\n\npub fn x() -> u8 {\n    alpha()\n}\n\npub fn y(s: String) {\n    drop(s);\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "drop")],
        false,
    );
    assert!(!claims_complete(&answer), "{answer:?}");
    assert!(conflict(&answer, "SHADOWS", "src/c.rs", 8), "{answer:?}");
}

#[test]
fn renaming_onto_a_python_builtin_used_in_a_binding_file_is_a_conflict() {
    let answer = preview(
        "builtin-shadow",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\n\ndef run():\n    return resolve_target(1)\n\n\ndef size(items):\n    return len(items)\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "len")],
        false,
    );
    assert!(!claims_complete(&answer), "{answer:?}");
    assert!(
        conflict(&answer, "SHADOWS", "pkg/caller.py", 9),
        "{answer:?}"
    );
}

#[test]
fn renaming_onto_a_js_global_used_in_a_binding_file_is_a_conflict() {
    let answer = preview(
        "global-shadow",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nexport function a() {\n  return packRecords([1])\n}\n\nexport function b(text) {\n  return parseInt(text, 10)\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "parseInt")],
        false,
    );
    assert!(!claims_complete(&answer), "{answer:?}");
    assert!(
        conflict(&answer, "SHADOWS", "src/consumer.mjs", 8),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Python and JavaScript resolve a bare name through every function around it and then the
// module: a binding of the new name in an enclosing function, at module level, or as a
// module-level loop target captures the renamed call.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_python_enclosing_function_local_captures_a_nested_call() {
    let answer = preview(
        "py-closure",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\n\ndef outer():\n    locate = 1\n\n    def inner():\n        return resolve_target(2)\n\n    return inner() + locate\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        conflict(&answer, "CAPTURE", "pkg/caller.py", 5),
        "{answer:?}"
    );
}

#[test]
fn a_js_enclosing_function_const_captures_a_nested_call() {
    let answer = preview(
        "js-closure",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nexport function outer() {\n  const collect = 1\n  function inner() {\n    return packRecords([2])\n  }\n  return inner() + collect\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        conflict(&answer, "CAPTURE", "src/consumer.mjs", 4),
        "{answer:?}"
    );
}

#[test]
fn a_python_module_level_assignment_in_a_binding_file_is_a_conflict() {
    let answer = preview(
        "py-module-assign",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\nlocate = 5\n\n\ndef run():\n    return resolve_target(1)\n\n\ndef limit():\n    return locate\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        conflict(&answer, "NAME_TAKEN", "pkg/caller.py", 3),
        "{answer:?}"
    );
}

#[test]
fn a_python_module_level_loop_target_is_a_conflict() {
    let answer = preview(
        "py-module-loop",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\nfor locate in [1, 2]:\n    print(resolve_target(locate))\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// A binding of the new name in a function that never sees the renamed symbol is not in the way:
// a local, a parameter, an arrow function's parameter.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_rust_local_of_the_new_name_in_an_unrelated_function_is_not_in_the_way() {
    let answer = preview(
        "rust-unrelated-local",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            RUST_A,
            (
                "src/c.rs",
                "use crate::a::alpha;\n\npub fn x() -> u8 {\n    alpha()\n}\n\npub fn y(limit: u8) -> u8 {\n    let first = limit + 1;\n    first * 2\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "first")],
        false,
    );
    assert!(claims_complete(&answer), "{answer:?}");
}

#[test]
fn a_python_parameter_of_the_new_name_in_an_unrelated_function_is_not_in_the_way() {
    let answer = preview(
        "py-unrelated-parameter",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\n\ndef run():\n    return resolve_target(1)\n\n\ndef echo(locate):\n    return locate\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
}

#[test]
fn a_js_arrow_parameter_of_the_new_name_elsewhere_is_not_in_the_way() {
    let answer = preview(
        "js-unrelated-arrow",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nexport const twice = (collect) => collect * 2\nexport const thrice = collect => collect * 3\n\nexport function run() {\n  return packRecords([1])\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// A block-level `use` binds the name for its block. A call it binds to another module's item is
// not the renamed item (renaming it compiled and returned 1 instead of 2); a `use` of the item
// itself is renamed together with the call it binds.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_call_bound_by_a_fn_local_use_of_another_item_in_the_declaring_file_is_not_renamed() {
    let answer = preview(
        "local-use-declaring",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub fn helper() -> u8 {\n    1\n}\n\npub fn caller() -> u8 {\n    use crate::b::helper;\n    helper()\n}\n",
            ),
            ("src/b.rs", "pub fn helper() -> u8 {\n    2\n}\n"),
        ],
        &[("helper", "src/a.rs", Some(1), "helper_a")],
        false,
    );
    assert!(edits_line(&answer, "src/a.rs", 1), "{answer:?}");
    assert!(!edits_line(&answer, "src/a.rs", 7), "{answer:?}");
}

#[test]
fn a_call_bound_by_a_fn_local_use_of_another_item_in_a_binding_file_is_not_renamed() {
    let answer = preview(
        "local-use-binding",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn helper() -> u8 {\n    1\n}\n"),
            ("src/b.rs", "pub fn helper() -> u8 {\n    2\n}\n"),
            (
                "src/c.rs",
                "use crate::a::helper;\n\npub fn one() -> u8 {\n    helper()\n}\n\npub fn two() -> u8 {\n    use crate::b::helper;\n    helper()\n}\n",
            ),
        ],
        &[("helper", "src/a.rs", None, "helper_a")],
        false,
    );
    assert!(edits_line(&answer, "src/c.rs", 4), "{answer:?}");
    assert!(!edits_line(&answer, "src/c.rs", 9), "{answer:?}");
}

#[test]
fn a_fn_local_use_of_the_item_is_renamed_with_its_call() {
    let (answer, root) = applied(
        "local-use-own",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            RUST_A,
            (
                "src/c.rs",
                "pub fn run() -> u8 {\n    use crate::a::alpha;\n    alpha()\n}\n",
            ),
        ],
        ("alpha", "src/a.rs", None, "gamma"),
    );
    assert!(claims_complete(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/c.rs"),
        "pub fn run() -> u8 {\n    use crate::a::gamma;\n    gamma()\n}\n"
    );
}

/// `match x { LIMIT => .. }` reads the constant; a pattern of that name is never taken as proof
/// that the name means something else.
#[test]
fn a_constant_in_a_match_pattern_is_never_silently_left_behind() {
    let answer = preview(
        "const-pattern",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub const LIMIT: u8 = 3;\n\npub fn classify(x: u8) -> u8 {\n    match x {\n        LIMIT => LIMIT + 1,\n        _ => 0,\n    }\n}\n",
            ),
        ],
        &[("LIMIT", "src/a.rs", Some(1), "CAP")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        edits_line(&answer, "src/a.rs", 5) || !claims_complete(&answer),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// A renamed call and the import that binds it in the same file are renamed together or left
// together; otherwise the result names nothing. Re-exports — a Python package `__init__`, a Rust
// `pub use` — carry the proof on to their consumers.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_js_default_import_consumer_is_renamed_consistently() {
    let (_, root) = applied(
        "js-default",
        &[
            JS_PKG,
            (
                "src/pack.mjs",
                "export default function packRecords(list) {\n  return list.length\n}\n",
            ),
            (
                "src/consumer.mjs",
                "import packRecords from './pack.mjs'\n\nconsole.log(packRecords([1, 2]))\n",
            ),
        ],
        ("packRecords", "src/pack.mjs", None, "collectRecords"),
    );
    assert_eq!(
        read(&root, "src/consumer.mjs"),
        "import collectRecords from './pack.mjs'\n\nconsole.log(collectRecords([1, 2]))\n"
    );
}

#[test]
fn a_commonjs_consumer_is_renamed_consistently() {
    let answer = preview(
        "js-commonjs",
        &[
            ("package.json", "{\"name\":\"x\"}\n"),
            (
                "src/pack.cjs",
                "function packRecords(list) {\n  return list.length\n}\nmodule.exports = { packRecords }\n",
            ),
            (
                "src/consumer.cjs",
                "const { packRecords } = require('./pack.cjs')\n\nconsole.log(packRecords([1]))\n",
            ),
        ],
        &[("packRecords", "src/pack.cjs", None, "collectRecords")],
        false,
    );
    assert_eq!(
        edits_line(&answer, "src/consumer.cjs", 1),
        edits_line(&answer, "src/consumer.cjs", 3),
        "{answer:?}"
    );
    assert!(!claims_complete(&answer), "{answer:?}");
    assert!(listed(&answer, "src/consumer.cjs", 3), "{answer:?}");
}

#[test]
fn a_python_parenthesized_import_is_renamed_with_its_call() {
    let (_, root) = applied(
        "py-parenthesized",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import (\n    other,\n    resolve_target,\n)\n\n\ndef run():\n    return resolve_target(1) + other(1)\n",
            ),
        ],
        ("resolve_target", "pkg/core.py", None, "locate"),
    );
    assert_eq!(
        read(&root, "pkg/caller.py"),
        "from .core import (\n    other,\n    locate,\n)\n\n\ndef run():\n    return locate(1) + other(1)\n"
    );
}

#[test]
fn a_python_package_re_export_consumer_is_renamed_consistently() {
    let (answer, root) = applied(
        "py-package-reexport",
        &[
            ("pkg/__init__.py", "from .core import resolve_target\n"),
            PY_CORE,
            (
                "main.py",
                "from pkg import resolve_target\n\nprint(resolve_target(2))\n",
            ),
        ],
        ("resolve_target", "pkg/core.py", None, "locate"),
    );
    assert!(claims_complete(&answer), "{answer:?}");
    assert_eq!(read(&root, "pkg/__init__.py"), "from .core import locate\n");
    assert_eq!(
        read(&root, "main.py"),
        "from pkg import locate\n\nprint(locate(2))\n"
    );
}

#[test]
fn a_rust_pub_use_re_export_consumer_is_renamed_consistently() {
    let (answer, root) = applied(
        "rust-pub-use",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod c;\npub use crate::a::alpha;\n",
            ),
            RUST_A,
            (
                "src/c.rs",
                "use crate::alpha;\n\npub fn x() -> u8 {\n    alpha()\n}\n",
            ),
        ],
        ("alpha", "src/a.rs", None, "gamma"),
    );
    assert!(claims_complete(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/lib.rs"),
        "pub mod a;\npub mod c;\npub use crate::a::gamma;\n"
    );
    assert_eq!(
        read(&root, "src/c.rs"),
        "use crate::gamma;\n\npub fn x() -> u8 {\n    gamma()\n}\n"
    );
}

/// `__all__` lists the module's public names as strings: a `from .core import *` consumer reads
/// it, so a renamed function must be renamed there too or the import fails.
#[test]
fn a_dunder_all_entry_is_renamed_with_the_function() {
    let (_, root) = applied(
        "py-dunder-all",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/core.py",
                "__all__ = [\"resolve_target\", \"other\"]\n\n\ndef resolve_target(x):\n    return x\n\n\ndef other(x):\n    return x\n",
            ),
            (
                "pkg/caller.py",
                "from .core import *\n\n\ndef run():\n    return other(1)\n",
            ),
        ],
        ("resolve_target", "pkg/core.py", None, "locate"),
    );
    assert!(read(&root, "pkg/core.py").starts_with("__all__ = [\"locate\", \"other\"]\n"));
}

// ---------------------------------------------------------------------------------------------
// Spellings that bind nothing: a struct-literal field, an object key, a keyword argument, and a
// module imported under the new name (another namespace). All four renames are legal.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_struct_field_named_like_the_new_name_is_not_a_capture() {
    let answer = preview(
        "field-init",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            ("src/a.rs", "pub fn compute() -> u32 {\n    1\n}\n"),
            (
                "src/c.rs",
                "use crate::a::compute;\n\npub struct Rect {\n    pub width: u32,\n}\n\npub fn make() -> Rect {\n    Rect { width: compute() }\n}\n",
            ),
        ],
        &[("compute", "src/a.rs", None, "width")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
}

#[test]
fn an_object_key_named_like_the_new_name_is_not_a_capture() {
    let answer = preview(
        "object-key",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nexport function make() {\n  return { collect: packRecords([1]) }\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
}

#[test]
fn a_keyword_argument_named_like_the_new_name_is_not_a_capture() {
    let answer = preview(
        "keyword-arg",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\n\ndef run():\n    return dict(locate=resolve_target(1))\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
}

#[test]
fn an_imported_module_of_the_new_name_does_not_block_a_fn_rename() {
    let answer = preview(
        "module-namespace",
        &[
            ("src/lib.rs", "pub mod a;\npub mod width;\npub mod c;\n"),
            ("src/a.rs", "pub fn compute() -> u32 {\n    1\n}\n"),
            ("src/width.rs", "pub fn base() -> u32 {\n    1\n}\n"),
            (
                "src/c.rs",
                "use crate::a::compute;\nuse crate::width;\n\npub fn run() -> u32 {\n    compute() + width::base()\n}\n",
            ),
        ],
        &[("compute", "src/a.rs", None, "width")],
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// A confirmation presented with renames other than the previewed ones is refused without being
// spent: the previewed batch can still be applied with it.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_mismatched_apply_does_not_burn_the_token() {
    let root = fixture(
        "token-burn",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn alpha() -> u8 {\n    1\n}\n\npub fn beta() -> u8 {\n    alpha() + 1\n}\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state();
    let session = RefactorSession::new(true);
    let alpha = id_of(state, "alpha", "src/a.rs", None);
    let beta = id_of(state, "beta", "src/a.rs", None);
    let full = json!([
        {"symbol": alpha.clone(), "new_name": "first"},
        {"symbol": beta, "new_name": "second"}
    ]);
    let previewed = session
        .call(
            state,
            "rename_related_symbols",
            &json!({"renames": full.clone()}),
        )
        .expect("tool");
    let token = previewed
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let subset = json!({
        "mode": "apply",
        "confirm_token": token.clone(),
        "renames": [{"symbol": alpha, "new_name": "first"}],
    });
    let refused = session
        .call(state, "rename_related_symbols", &subset)
        .expect("tool");
    assert_eq!(status(&refused), "TOKEN_PLAN_MISMATCH", "{refused:?}");
    let applied = session
        .call(
            state,
            "rename_related_symbols",
            &json!({"mode": "apply", "confirm_token": token, "renames": full}),
        )
        .expect("tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        "pub fn first() -> u8 {\n    1\n}\n\npub fn second() -> u8 {\n    first() + 1\n}\n"
    );
}
