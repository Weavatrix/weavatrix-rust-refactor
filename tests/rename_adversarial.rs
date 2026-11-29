//! Adversarial checks of `rename_symbol` and `rename_related_symbols` that hold.
//!
//! Each fixture is a near variant of a reported gap — another language, CRLF, a nested scope, a
//! multi-line import, an alias, a re-export — written independently of the fix's own tests.
//! Where a plan is applied, the whole resulting file is compared, so a misplaced column or a
//! half-renamed import fails here rather than in a build.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

/// One requested rename: the symbol's name, its file, optionally its line, and the new name.
type Request<'a> = (&'a str, &'a str, Option<u32>, &'a str);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-adversarial-{}-{name}", std::process::id()));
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

/// Previews the renames (one through `rename_symbol`, or a batch), and applies the preview's
/// token when `apply` is set. Returns the fixture root and the preview answer.
fn run(
    name: &str,
    files: &[(&str, &str)],
    renames: &[Request<'_>],
    batch: bool,
    apply: bool,
) -> (PathBuf, Value) {
    let root = fixture(name, files);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let entries = renames
        .iter()
        .map(|(symbol, file, line, new_name)| {
            let id = if file.is_empty() {
                (*symbol).to_owned()
            } else {
                id_of(&state, symbol, file, *line)
            };
            json!({"symbol": id, "new_name": *new_name})
        })
        .collect::<Vec<_>>();
    let (tool, mut arguments) = if batch {
        ("rename_related_symbols", json!({"renames": entries}))
    } else {
        (
            "rename_symbol",
            entries.first().cloned().expect("one rename"),
        )
    };
    let answer = session.call(&state, tool, &arguments).expect("tool");
    if apply {
        let token = answer
            .get("confirmToken")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no token to apply: {answer:?}"))
            .to_owned();
        if let Some(object) = arguments.as_object_mut() {
            object.insert("mode".to_owned(), json!("apply"));
            object.insert("confirm_token".to_owned(), json!(token));
        }
        let applied = session.call(&state, tool, &arguments).expect("tool");
        assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    }
    (root, answer)
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A plan whose only open sites are method calls renamed by the method's name alone. Such a call
/// is `LEXICAL_EXACT`, so the evidence labels keep the plan `PARTIAL`, warn
/// `METHOD_CALLS_MATCHED_BY_UNIQUE_NAME` and list each of those calls; nothing else is open.
fn open_only_for_calls_by_name(answer: &Value) -> bool {
    let listed = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let open = listed("uncertainReferences");
    answer.get("completeness").and_then(Value::as_str) == Some("PARTIAL")
        && listed("warnings")
            .iter()
            .any(|warning| warning.as_str() == Some("METHOD_CALLS_MATCHED_BY_UNIQUE_NAME"))
        && !open.is_empty()
        && open.iter().all(|entry| {
            entry.get("kind").and_then(Value::as_str) == Some("METHOD_CALL_MATCHED_BY_NAME")
        })
}
fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("readable")
}

/// Whether a conflict of `kind` names `file` (and `line`, when given).
fn names_conflict(answer: &Value, kind: &str, file: &str, line: Option<u64>) -> bool {
    answer
        .get("conflicts")
        .and_then(Value::as_array)
        .is_some_and(|conflicts| {
            conflicts.iter().any(|conflict| {
                conflict.get("kind").and_then(Value::as_str) == Some(kind)
                    && conflict.get("file").and_then(Value::as_str) == Some(file)
                    && line.is_none_or(|wanted| {
                        conflict.get("line").and_then(Value::as_u64) == Some(wanted)
                    })
            })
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

// ---------------------------------------------------------------------------------------------
// Captures and clashes in other languages, line endings and scopes.
// ---------------------------------------------------------------------------------------------

#[test]
fn python_crlf_method_and_async_parameters_capture_the_renamed_call() {
    let (_, answer) = run(
        "py-crlf-capture",
        &[
            ("pkg/__init__.py", ""),
            PY_CORE,
            (
                "pkg/caller.py",
                "from .core import resolve_target\r\n\r\n\r\nclass Runner:\r\n    def go(self, locate):\r\n        return resolve_target(locate)\r\n\r\n\r\nasync def later(locate):\r\n    return resolve_target(locate)\r\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        names_conflict(&answer, "CAPTURE", "pkg/caller.py", Some(5)),
        "{answer:?}"
    );
    assert!(
        names_conflict(&answer, "CAPTURE", "pkg/caller.py", Some(9)),
        "{answer:?}"
    );
}

#[test]
fn js_class_method_and_arrow_parameters_capture_the_renamed_call() {
    let (_, answer) = run(
        "js-param-capture",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nexport class Runner {\n  go(collect) {\n    return packRecords(collect)\n  }\n}\n\nexport const run = (collect) => packRecords(collect)\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        names_conflict(&answer, "CAPTURE", "src/consumer.mjs", Some(4)),
        "{answer:?}"
    );
}

#[test]
fn a_js_const_beside_an_arrow_that_calls_the_symbol_is_a_capture() {
    let (_, answer) = run(
        "js-arrow-capture",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nexport function outer() {\n  const collect = 1\n  const inner = () => packRecords([2])\n  return inner() + collect\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        names_conflict(&answer, "CAPTURE", "src/consumer.mjs", Some(4)),
        "{answer:?}"
    );
}

#[test]
fn a_ts_local_used_in_a_template_interpolation_is_a_capture() {
    let (_, answer) = run(
        "ts-template-capture",
        &[
            ("package.json", "{\"name\":\"x\"}\n"),
            (
                "src/shape.ts",
                "export interface Shape {\n  area: number\n}\n\nexport function measure(s: Shape): number {\n  return s.area\n}\n",
            ),
            (
                "src/use.ts",
                "import type { Shape } from './shape'\nimport { measure } from './shape'\n\nexport function show(s: Shape): string {\n  const size = 1\n  return `${measure(s)} ${size}`\n}\n",
            ),
        ],
        &[("measure", "src/shape.ts", None, "size")],
        false,
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        names_conflict(&answer, "CAPTURE", "src/use.ts", Some(5)),
        "{answer:?}"
    );
}

#[test]
fn a_rust_impl_method_parameter_captures_the_renamed_call() {
    let (_, answer) = run(
        "rust-impl-capture",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            ("src/a.rs", "pub fn alpha(x: u8) -> u8 {\n    x\n}\n"),
            (
                "src/c.rs",
                "use crate::a::alpha;\n\npub struct S;\n\nimpl S {\n    pub fn go(&self, proven: u8) -> u8 {\n        alpha(proven)\n    }\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "proven")],
        false,
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        names_conflict(&answer, "CAPTURE", "src/c.rs", Some(6)),
        "{answer:?}"
    );
}

#[test]
fn a_js_module_level_const_or_loop_binding_of_the_new_name_is_a_conflict() {
    let (_, constant) = run(
        "js-module-const",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nconst collect = 5\n\nconsole.log(packRecords([2]) + collect)\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
        false,
    );
    assert_eq!(status(&constant), "CONFLICT", "{constant:?}");
    assert!(
        names_conflict(&constant, "NAME_TAKEN", "src/consumer.mjs", Some(3)),
        "{constant:?}"
    );
    let (_, looped) = run(
        "js-module-loop",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import { packRecords } from './pack.mjs'\n\nfor (const collect of [[1], [2, 3]]) {\n  console.log(packRecords(collect))\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collect")],
        false,
        false,
    );
    assert_eq!(status(&looped), "CONFLICT", "{looped:?}");
}

#[test]
fn a_method_of_the_new_name_in_another_impl_file_is_a_conflict() {
    let (_, answer) = run(
        "rust-sibling-method",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Store;\n\nimpl Store {\n    pub fn issue(&self) -> u8 {\n        1\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::Store;\n\nimpl Store {\n    pub fn token(&self) -> u8 {\n        2\n    }\n}\n\npub fn go(s: &Store) -> u8 {\n    s.issue() + s.token()\n}\n",
            ),
        ],
        &[("issue", "src/a.rs", None, "token")],
        false,
        false,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        names_conflict(&answer, "NAME_TAKEN", "src/b.rs", Some(4)),
        "{answer:?}"
    );
}

#[test]
fn a_fn_may_take_the_name_of_a_sibling_module() {
    let (_, answer) = run(
        "rust-fn-like-module",
        &[
            (
                "src/lib.rs",
                "pub mod width;\n\npub fn compute() -> u32 {\n    width::base() + 1\n}\n\npub fn call() -> u32 {\n    compute()\n}\n",
            ),
            ("src/width.rs", "pub fn base() -> u32 {\n    1\n}\n"),
        ],
        &[("compute", "src/lib.rs", None, "width")],
        false,
        false,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// Batches.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_batch_swap_in_one_module_applies_consistently() {
    let (root, answer) = run(
        "batch-swap",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            (
                "src/a.rs",
                "pub fn alpha() -> u8 {\n    1\n}\n\npub fn beta() -> u8 {\n    2\n}\n",
            ),
            (
                "src/c.rs",
                "use crate::a::{alpha, beta};\n\npub fn x() -> u8 {\n    alpha() * 10 + beta()\n}\n",
            ),
        ],
        &[
            ("alpha", "src/a.rs", None, "beta"),
            ("beta", "src/a.rs", None, "alpha"),
        ],
        true,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        "pub fn beta() -> u8 {\n    1\n}\n\npub fn alpha() -> u8 {\n    2\n}\n"
    );
    assert_eq!(
        read(&root, "src/c.rs"),
        "use crate::a::{beta, alpha};\n\npub fn x() -> u8 {\n    beta() * 10 + alpha()\n}\n"
    );
}

#[test]
fn a_shared_new_name_collides_only_where_one_file_binds_both() {
    let (_, both) = run(
        "batch-shared-bound",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn alpha() -> u8 {\n    1\n}\n"),
            ("src/b.rs", "pub fn gamma() -> u8 {\n    2\n}\n"),
            (
                "src/c.rs",
                "use crate::a::alpha;\nuse crate::b::gamma;\n\npub fn x() -> u8 {\n    alpha() + gamma()\n}\n",
            ),
        ],
        &[
            ("alpha", "src/a.rs", None, "shared"),
            ("gamma", "src/b.rs", None, "shared"),
        ],
        true,
        false,
    );
    assert_eq!(status(&both), "CONFLICT", "{both:?}");
    assert!(
        names_conflict(&both, "NAME_COLLISION", "src/c.rs", None),
        "{both:?}"
    );
    let (_, apart) = run(
        "batch-shared-apart",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "fn alpha() -> u8 {\n    1\n}\n\npub fn ua() -> u8 {\n    alpha()\n}\n",
            ),
            (
                "src/b.rs",
                "fn gamma() -> u8 {\n    2\n}\n\npub fn ub() -> u8 {\n    gamma()\n}\n",
            ),
        ],
        &[
            ("alpha", "src/a.rs", None, "shared"),
            ("gamma", "src/b.rs", None, "shared"),
        ],
        true,
        false,
    );
    assert_eq!(status(&apart), "PREVIEW_OK", "{apart:?}");
}

#[test]
fn a_batch_leaves_another_modules_same_named_import_alone() {
    let consumer = "use crate::seed_a::other;\nuse crate::seed_b::helper;\npub fn combined() -> u8 {\n    helper() + other()\n}\n";
    let (root, answer) = run(
        "batch-seed",
        &[
            (
                "src/lib.rs",
                "pub mod seed_a;\npub mod seed_b;\npub mod seed_c;\n",
            ),
            (
                "src/seed_a.rs",
                "pub fn helper() -> u8 {\n    1\n}\npub fn other() -> u8 {\n    3\n}\n",
            ),
            ("src/seed_b.rs", "pub fn helper() -> u8 {\n    2\n}\n"),
            ("src/seed_c.rs", consumer),
        ],
        &[("helper", "src/seed_a.rs", None, "helper_a")],
        true,
        true,
    );
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert_eq!(read(&root, "src/seed_c.rs"), consumer);
    assert!(read(&root, "src/seed_a.rs").starts_with("pub fn helper_a()"));
}

#[test]
fn a_batch_method_rename_leaves_the_same_named_module_alone() {
    let files = [
        ("src/lib.rs", "pub mod edits;\npub mod plan;\n"),
        ("src/edits.rs", "pub fn count() -> usize {\n    0\n}\n"),
        (
            "src/plan.rs",
            "use crate::edits;\n\npub struct Rename {\n    pub n: usize,\n}\n\nimpl Rename {\n    pub fn edits(&self) -> usize {\n        self.n + edits::count()\n    }\n}\n\npub fn total(all: &[Rename]) -> usize {\n    all.iter().map(|r| r.edits()).sum::<usize>()\n}\n",
        ),
    ];
    // No other function, method or field is named `edits` (a module is never called with a dot),
    // so `r.edits()` is the method's call and is renamed with it, proven by the name alone (the
    // one open site); the module's paths are not.
    let (root, answer) = run(
        "batch-method",
        &files,
        &[("edits", "src/plan.rs", None, "edit_count")],
        true,
        true,
    );
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/plan.rs"),
        "use crate::edits;\n\npub struct Rename {\n    pub n: usize,\n}\n\nimpl Rename {\n    pub fn edit_count(&self) -> usize {\n        self.n + edits::count()\n    }\n}\n\npub fn total(all: &[Rename]) -> usize {\n    all.iter().map(|r| r.edit_count()).sum::<usize>()\n}\n"
    );
    let (_, bare) = run(
        "batch-method-bare",
        &files,
        &[("edits", "", None, "edit_count")],
        true,
        false,
    );
    assert_eq!(status(&bare), "BLOCKED", "{bare:?}");
    assert_eq!(
        bare.get("cause")
            .and_then(|cause| cause.get("ambiguous"))
            .and_then(Value::as_bool),
        Some(true),
        "{bare:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Positions and imports that the applied text has to get exactly right.
// ---------------------------------------------------------------------------------------------

#[test]
fn rust_crlf_multi_line_grouped_use_and_paths_apply_exactly() {
    let (root, answer) = run(
        "rust-crlf",
        &[
            ("src/lib.rs", "pub mod a;\r\npub mod c;\r\n"),
            (
                "src/a.rs",
                "/// Doc.\r\n#[must_use]\r\npub fn alpha() -> u8 {\r\n    1\r\n}\r\n\r\npub fn other() -> u8 {\r\n    alpha() + 1\r\n}\r\n",
            ),
            (
                "src/c.rs",
                "use crate::a::{\r\n    alpha,\r\n    other,\r\n};\r\n\r\npub fn x() -> u8 {\r\n    let s = \"h\u{e9}llo alpha\";\r\n    alpha() + other() + crate::a::alpha() + s.len() as u8\r\n}\r\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "gamma")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        "/// Doc.\r\n#[must_use]\r\npub fn gamma() -> u8 {\r\n    1\r\n}\r\n\r\npub fn other() -> u8 {\r\n    gamma() + 1\r\n}\r\n"
    );
    assert_eq!(
        read(&root, "src/c.rs"),
        "use crate::a::{\r\n    gamma,\r\n    other,\r\n};\r\n\r\npub fn x() -> u8 {\r\n    let s = \"h\u{e9}llo alpha\";\r\n    gamma() + other() + crate::a::gamma() + s.len() as u8\r\n}\r\n"
    );
}

#[test]
fn a_site_after_astral_characters_lands_on_the_name() {
    let (root, _) = run(
        "utf16",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            ("src/a.rs", "pub fn alpha() -> usize {\n    1\n}\n"),
            (
                "src/c.rs",
                "pub fn x() -> usize {\n    \"h\u{e9}\u{1F600}llo\".len() + crate::a::alpha()\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "gamma")],
        false,
        true,
    );
    assert_eq!(
        read(&root, "src/c.rs"),
        "pub fn x() -> usize {\n    \"h\u{e9}\u{1F600}llo\".len() + crate::a::gamma()\n}\n"
    );
}

#[test]
fn rust_nested_use_groups_with_self_apply_exactly() {
    let (root, answer) = run(
        "rust-nested-groups",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn alpha() -> u8 {\n    1\n}\n"),
            ("src/b.rs", "pub fn beta() -> u8 {\n    2\n}\n"),
            (
                "src/c.rs",
                "use crate::{\n    a::{self, alpha},\n    b,\n};\n\npub fn x() -> u8 {\n    alpha() + a::alpha() + b::beta()\n}\n",
            ),
        ],
        &[("alpha", "src/a.rs", None, "gamma")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/c.rs"),
        "use crate::{\n    a::{self, gamma},\n    b,\n};\n\npub fn x() -> u8 {\n    gamma() + a::gamma() + b::beta()\n}\n"
    );
}

#[test]
fn js_re_export_and_star_barrel_consumers_apply_consistently() {
    let (root, _) = run(
        "js-reexport",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/reexport.mjs",
                "export { packRecords } from './pack.mjs'\n",
            ),
            (
                "src/consumer.mjs",
                "import { packRecords } from './reexport.mjs'\n\nconsole.log(packRecords([1, 2]))\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collectRecords")],
        false,
        true,
    );
    assert_eq!(
        read(&root, "src/reexport.mjs"),
        "export { collectRecords } from './pack.mjs'\n"
    );
    assert_eq!(
        read(&root, "src/consumer.mjs"),
        "import { collectRecords } from './reexport.mjs'\n\nconsole.log(collectRecords([1, 2]))\n"
    );
    let (barrel, _) = run(
        "js-barrel",
        &[
            JS_PKG,
            JS_PACK,
            ("src/index.mjs", "export * from './pack.mjs'\n"),
            (
                "src/consumer.mjs",
                "import { packRecords } from './index.mjs'\n\nconsole.log(packRecords([1, 2]))\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collectRecords")],
        false,
        true,
    );
    assert_eq!(
        read(&barrel, "src/consumer.mjs"),
        "import { collectRecords } from './index.mjs'\n\nconsole.log(collectRecords([1, 2]))\n"
    );
}

#[test]
fn a_js_multi_line_import_and_an_alias_apply_consistently() {
    let (root, answer) = run(
        "js-multiline",
        &[
            JS_PKG,
            JS_PACK,
            (
                "src/consumer.mjs",
                "import {\n  other,\n  packRecords,\n} from './pack.mjs'\nimport { packRecords as pr } from './pack.mjs'\n\nconsole.log(packRecords([1]) + pr([2]) + other())\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", Some(1), "collectRecords")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/consumer.mjs"),
        "import {\n  other,\n  collectRecords,\n} from './pack.mjs'\nimport { collectRecords as pr } from './pack.mjs'\n\nconsole.log(collectRecords([1]) + pr([2]) + other())\n"
    );
}

#[test]
fn python_parent_relative_imports_and_an_alias_apply_consistently() {
    let (root, answer) = run(
        "py-parent",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/sub/__init__.py", ""),
            PY_CORE,
            (
                "pkg/sub/user.py",
                "from ..core import resolve_target\nfrom ..core import resolve_target as rt\n\n\ndef run():\n    return resolve_target(1) + rt(2)\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "pkg/sub/user.py"),
        "from ..core import locate\nfrom ..core import locate as rt\n\n\ndef run():\n    return locate(1) + rt(2)\n"
    );
}

#[test]
fn a_python_crlf_import_and_call_apply_consistently() {
    let (root, answer) = run(
        "py-crlf",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/core.py",
                "def resolve_target(x):\r\n    return x * 2\r\n",
            ),
            (
                "pkg/caller.py",
                "from .core import resolve_target\r\n\r\n\r\ndef run():\r\n    return resolve_target(1)\r\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "pkg/caller.py"),
        "from .core import locate\r\n\r\n\r\ndef run():\r\n    return locate(1)\r\n"
    );
}
