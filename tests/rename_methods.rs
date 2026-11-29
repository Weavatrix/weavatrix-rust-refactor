//! Methods, associated functions and modules under `rename_symbol` and `rename_related_symbols`.
//!
//! The reported gap: a method or an associated function previewed as an applicable `PARTIAL` plan
//! that renamed only its declaration, and a module rename that rewrote `mod x;` without moving its
//! file. Applying either broke the build. Each case here is a plan that renames every caller —
//! checked by comparing the applied files whole — or a refusal that plans nothing.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

/// One requested rename: the symbol's name, its file, optionally its line, and the new name.
type Request<'a> = (&'a str, &'a str, Option<u32>, &'a str);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-methods-{}-{name}", std::process::id()));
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

/// Previews the renames (one through `rename_symbol`, or a batch) and, when `apply` is set,
/// applies the preview's token. Returns the fixture root and the preview answer.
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
            json!({"symbol": id_of(&state, symbol, file, *line), "new_name": *new_name})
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

fn uncertain(answer: &Value) -> Vec<Value> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Every planned edit as (file, line, provenance).
fn provenances(answer: &Value) -> Vec<(String, u64, String)> {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|file| {
            let path = file
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |edit| {
                    (
                        path.clone(),
                        edit.get("startLine").and_then(Value::as_u64).unwrap_or(0),
                        edit.get("provenance")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    )
                })
        })
        .collect()
}

/// A refusal plans nothing an agent could apply.
fn assert_refused_without_a_plan(answer: &Value) {
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert!(answer.get("confirmToken").is_none(), "{answer:?}");
}

const SESSION: (&str, &str) = (
    "src/a.rs",
    "pub struct Session;\n\nimpl Session {\n    pub fn read_only() -> Self {\n        Session\n    }\n\n    pub fn again() -> Self {\n        Self::read_only()\n    }\n}\n",
);

const OTHER: (&str, &str) = (
    "src/b.rs",
    "pub struct Other;\n\nimpl Other {\n    pub fn read_only() -> u8 {\n        2\n    }\n}\n",
);

const PATHS: (&str, &str) = (
    "src/c.rs",
    "use crate::a::Session;\nuse crate::a::Session as Alias;\nuse crate::b::Other;\n\npub fn go() -> u8 {\n    let _s = Session::read_only();\n    let _t = crate::a::Session::read_only();\n    let _u = <Session>::read_only();\n    let _v = crate::Session::read_only();\n    let _w = Alias::read_only();\n    Other::read_only()\n}\n",
);

const LIBRARY: (&str, &str) = (
    "src/lib.rs",
    "pub mod a;\npub mod b;\npub mod c;\n\npub use a::Session;\n",
);

const TEST_TARGET: (&str, &str) = (
    "tests/it.rs",
    "use fixture::Session;\n\n#[test]\nfn opens() {\n    let _ = Session::read_only();\n}\n",
);

// ---------------------------------------------------------------------------------------------
// Associated functions: `Type::name` paths.
// ---------------------------------------------------------------------------------------------

/// The regression: `Type::name()` call paths were left behind and the build broke. Every path
/// through the owning type — imported, written in full, `Self`, `<Type>`, a re-export, an alias,
/// a test target naming the library — is renamed; `Other::read_only` names another type and is
/// left alone without keeping the plan partial.
#[test]
fn an_associated_function_is_renamed_through_every_path_to_its_type() {
    let (root, answer) = run(
        "assoc-paths",
        &[LIBRARY, SESSION, OTHER, PATHS, TEST_TARGET],
        &[("read_only", "src/a.rs", None, "planning_only")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        "pub struct Session;\n\nimpl Session {\n    pub fn planning_only() -> Self {\n        Session\n    }\n\n    pub fn again() -> Self {\n        Self::planning_only()\n    }\n}\n"
    );
    assert_eq!(read(&root, "src/b.rs"), OTHER.1, "another type's function");
    assert_eq!(
        read(&root, "src/c.rs"),
        "use crate::a::Session;\nuse crate::a::Session as Alias;\nuse crate::b::Other;\n\npub fn go() -> u8 {\n    let _s = Session::planning_only();\n    let _t = crate::a::Session::planning_only();\n    let _u = <Session>::planning_only();\n    let _v = crate::Session::planning_only();\n    let _w = Alias::planning_only();\n    Other::read_only()\n}\n"
    );
    assert_eq!(
        read(&root, "tests/it.rs"),
        "use fixture::Session;\n\n#[test]\nfn opens() {\n    let _ = Session::planning_only();\n}\n"
    );
}

/// A path whose type segment cannot be resolved to the owning type — here through a type alias —
/// may call the function. Renaming the rest would leave it calling a name that no longer exists,
/// so nothing is planned and the site is listed.
#[test]
fn an_unresolved_type_path_blocks_an_associated_function_rename() {
    let (_, answer) = run(
        "assoc-alias",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            SESSION,
            (
                "src/c.rs",
                "use crate::a::Session;\n\ntype Handle = Session;\n\npub fn go() -> Session {\n    let _ = Session::read_only();\n    Handle::read_only()\n}\n",
            ),
        ],
        &[("read_only", "src/a.rs", None, "planning_only")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
    assert_eq!(
        answer.get("callSites").and_then(Value::as_u64),
        Some(1),
        "{answer:?}"
    );
    let listed = uncertain(&answer);
    assert!(
        listed.iter().any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some("src/c.rs")
                && entry.get("line").and_then(Value::as_u64) == Some(7)
                && entry.get("form").and_then(Value::as_str) == Some("PATH")
        }),
        "{answer:?}"
    );
    let reason = answer
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        reason.contains("renaming only the declaration would leave 1 call site"),
        "{reason}"
    );
}

// ---------------------------------------------------------------------------------------------
// Methods: `.name(..)` calls.
// ---------------------------------------------------------------------------------------------

const RISK: (&str, &str) = (
    "src/a.rs",
    "pub struct Risk {\n    pub level: u8,\n}\n\nimpl Risk {\n    pub fn blocking(&self) -> bool {\n        self.level > 2\n    }\n\n    pub fn twice(&self) -> bool {\n        self.blocking() && Self::blocking(self)\n    }\n}\n",
);

const RISK_USER: (&str, &str) = (
    "src/b.rs",
    "use crate::a::Risk;\n\npub fn check(risk: &Risk, all: &[Risk]) -> bool {\n    risk.blocking() || all.iter().any(|r| r.blocking()) || all.iter().any(Risk::blocking)\n}\n",
);

/// No other function, method or field anywhere is named `blocking`, and no standard type has a
/// method of that name, so every `.blocking()` call is this method: each is renamed and marked as
/// proven by the name, which keeps the plan `PARTIAL` with those calls, and only those, listed.
#[test]
fn a_method_whose_name_nothing_else_carries_renames_its_calls() {
    let (root, answer) = run(
        "method-unique",
        &[("src/lib.rs", "pub mod a;\npub mod b;\n"), RISK, RISK_USER],
        &[("blocking", "src/a.rs", None, "blocking_signals")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    let edits = provenances(&answer);
    let in_b = edits
        .iter()
        .filter(|(path, ..)| path == "src/b.rs")
        .map(|(_, _, provenance)| provenance.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        in_b,
        ["LEXICAL_EXACT", "LEXICAL_EXACT", "EXTRACTED"],
        "two calls proven by the name, `Risk::blocking` a path read through the type: {edits:?}"
    );
    assert!(
        answer
            .get("warnings")
            .and_then(Value::as_array)
            .is_some_and(|warnings| warnings
                .iter()
                .any(|warning| warning.as_str() == Some("METHOD_CALLS_MATCHED_BY_UNIQUE_NAME"))),
        "{answer:?}"
    );
    assert_eq!(
        read(&root, "src/a.rs"),
        RISK.1.replace("blocking", "blocking_signals")
    );
    assert_eq!(
        read(&root, "src/b.rs"),
        RISK_USER.1.replace("blocking", "blocking_signals")
    );
}

/// The reported shape: the type has a field of the method's name, and another module a free
/// function of it. Neither can answer to `.blocking()` in Rust, so the calls are still the
/// method's; the field, its reads and initialisers, and the free function are left alone.
#[test]
fn a_field_or_free_function_of_the_same_name_does_not_block_a_rust_method() {
    let risk = "pub struct Risk {\n    blocking: bool,\n}\n\nimpl Risk {\n    pub fn new() -> Self {\n        Risk { blocking: true }\n    }\n\n    pub fn blocking(&self) -> bool {\n        self.blocking\n    }\n}\n";
    let other =
        "pub fn blocking() -> u8 {\n    1\n}\n\npub fn twice() -> u8 {\n    blocking() * 2\n}\n";
    let user = "use crate::a::Risk;\n\npub fn check() -> bool {\n    let blocking = Risk::new().blocking();\n    blocking && crate::b::blocking() == 1\n}\n";
    let (root, answer) = run(
        "method-field",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", risk),
            ("src/b.rs", other),
            ("src/c.rs", user),
        ],
        &[("blocking", "src/a.rs", Some(10), "blocking_signals")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        risk.replace("fn blocking(", "fn blocking_signals(")
    );
    assert_eq!(read(&root, "src/b.rs"), other);
    assert_eq!(
        read(&root, "src/c.rs"),
        user.replace(".blocking()", ".blocking_signals()")
    );
}

/// `len` is a method of half the standard library: `self.items.len()` is `Vec::len`, not this
/// one. Nothing can be planned without leaving callers behind, so the rename is refused.
#[test]
fn a_method_with_a_standard_name_is_blocked() {
    let (_, answer) = run(
        "method-standard",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Bag {\n    items: Vec<u8>,\n}\n\nimpl Bag {\n    pub fn len(&self) -> usize {\n        self.items.len()\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::Bag;\n\npub fn size(bag: &Bag) -> usize {\n    bag.len()\n}\n",
            ),
        ],
        &[("len", "src/a.rs", None, "count_items")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
    assert_eq!(
        answer.get("callProof").and_then(Value::as_str),
        Some("STANDARD_NAME"),
        "{answer:?}"
    );
    assert_eq!(
        answer.get("callSites").and_then(Value::as_u64),
        Some(2),
        "{answer:?}"
    );
}

/// The reported JavaScript case: `open` is a method of built-in objects too, so
/// `new Box().open(1)` is not provably this method; the rename is refused with the call listed.
#[test]
fn a_js_class_method_with_a_builtin_name_is_blocked() {
    let (_, answer) = run(
        "js-open",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "scripts/cls.mjs",
                "export class Box {\n  open(x) {\n    return x + 1\n  }\n}\n\nexport const r = new Box().open(1)\n",
            ),
        ],
        &[("open", "scripts/cls.mjs", None, "unwrap")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
    let first = uncertain(&answer).first().cloned().unwrap_or(Value::Null);
    assert_eq!(
        (
            first.get("line").and_then(Value::as_u64),
            first.get("form").and_then(Value::as_str)
        ),
        (Some(7), Some("METHOD_CALL")),
        "{answer:?}"
    );
}

/// A JavaScript method nothing else names: its calls, `this.` ones and another module's, are
/// renamed with it and the module still loads the same way.
#[test]
fn a_js_class_method_with_a_unique_name_renames_its_calls() {
    let cls = "export class Box {\n  unwrapBox(x) {\n    return x + 1\n  }\n\n  twice(x) {\n    return this.unwrapBox(this.unwrapBox(x))\n  }\n}\n\nexport const r = new Box().unwrapBox(1)\n";
    let user = "import { Box } from './cls.mjs'\n\nexport const s = new Box().unwrapBox(2)\n";
    let (root, answer) = run(
        "js-unique",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            ("scripts/cls.mjs", cls),
            ("scripts/use.mjs", user),
        ],
        &[("unwrapBox", "scripts/cls.mjs", None, "openBox")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "scripts/cls.mjs"),
        cls.replace("unwrapBox", "openBox")
    );
    assert_eq!(
        read(&root, "scripts/use.mjs"),
        user.replace("unwrapBox", "openBox")
    );
}

/// The control case that already worked: a Python method and its calls.
#[test]
fn a_python_method_is_renamed_with_its_calls() {
    let counter = "class Counter:\n    def __init__(self):\n        self.n = 0\n\n    def bump(self):\n        self.n += 1\n        return self.n\n\n\ndef use_counter():\n    c = Counter()\n    c.bump()\n    return c.bump()\n";
    let (root, answer) = run(
        "py-method",
        &[("pkg/__init__.py", ""), ("pkg/counter.py", counter)],
        &[("bump", "pkg/counter.py", None, "increment")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "pkg/counter.py"),
        counter.replace("bump", "increment")
    );
}

// ---------------------------------------------------------------------------------------------
// Modules.
// ---------------------------------------------------------------------------------------------

const MODULE_FILES: [(&str, &str); 3] = [
    ("src/lib.rs", "pub mod edits;\npub mod user;\n"),
    ("src/edits.rs", "pub fn shift() -> u8 {\n    1\n}\n"),
    (
        "src/user.rs",
        "use crate::edits;\n\npub fn go() -> u8 {\n    edits::shift()\n}\n",
    ),
];

/// Renaming `mod edits;` without moving `edits.rs` and rewriting every `edits::` path cannot
/// compile, and this backend does neither: the rename is not supported, alone or in a batch.
#[test]
fn a_rust_module_rename_is_not_supported() {
    let (_, alone) = run(
        "module-alone",
        &MODULE_FILES,
        &[("edits", "src/lib.rs", None, "byte_edits")],
        false,
        false,
    );
    assert_eq!(status(&alone), "NOT_SUPPORTED", "{alone:?}");
    assert_refused_without_a_plan(&alone);
    let (_, batch) = run(
        "module-batch",
        &MODULE_FILES,
        &[("edits", "src/lib.rs", None, "byte_edits")],
        true,
        false,
    );
    assert_eq!(status(&batch), "BLOCKED", "{batch:?}");
    assert_eq!(
        batch
            .get("cause")
            .and_then(|cause| cause.get("status"))
            .and_then(Value::as_str),
        Some("NOT_SUPPORTED"),
        "{batch:?}"
    );
    assert_refused_without_a_plan(&batch);
}

// ---------------------------------------------------------------------------------------------
// Batches.
// ---------------------------------------------------------------------------------------------

/// A batch plans exactly what the single rename plans: the associated function through every
/// path, applied as one transaction.
#[test]
fn a_batch_renames_an_associated_function_through_every_path() {
    let (root, answer) = run(
        "batch-assoc",
        &[LIBRARY, SESSION, OTHER, PATHS, TEST_TARGET],
        &[("read_only", "src/a.rs", None, "planning_only")],
        true,
        true,
    );
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert!(read(&root, "src/c.rs").contains("Alias::planning_only()"));
    assert!(read(&root, "src/c.rs").contains("Other::read_only()"));
    assert!(read(&root, "tests/it.rs").contains("Session::planning_only()"));
}

/// One method whose calls stay unproven blocks the whole batch, with its own refusal as the
/// cause; nothing of the other renames is planned either.
#[test]
fn a_batch_holding_a_blocked_method_rename_is_blocked() {
    let (_, answer) = run(
        "batch-blocked",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            RISK,
            (
                "src/b.rs",
                "pub struct Gate;\n\nimpl Gate {\n    pub fn blocking(&self) -> bool {\n        false\n    }\n}\n\npub fn helper() -> u8 {\n    1\n}\n",
            ),
            (
                "src/c.rs",
                "use crate::a::Risk;\n\npub fn check(risk: &Risk) -> bool {\n    risk.blocking() && crate::b::helper() == 1\n}\n",
            ),
        ],
        &[
            ("helper", "src/b.rs", None, "assist"),
            ("blocking", "src/a.rs", None, "blocking_signals"),
        ],
        true,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
    let cause = answer.get("cause").cloned().unwrap_or(Value::Null);
    assert_eq!(
        cause.get("status").and_then(Value::as_str),
        Some("BLOCKED"),
        "{answer:?}"
    );
    assert_eq!(
        cause.get("callProof").and_then(Value::as_str),
        Some("DECLARED_ELSEWHERE"),
        "`Gate::blocking` makes `.blocking()` ambiguous: {answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Other languages are not this symbol's callers.
// ---------------------------------------------------------------------------------------------

/// A Rust function that shares a Python function's name cannot call it: its occurrences do not
/// keep the Python rename partial, and it is not edited.
#[test]
fn a_same_named_symbol_in_another_language_does_not_keep_a_rename_partial() {
    let rust = "pub fn resolve_target() -> u8 {\n    1\n}\n\npub fn go() -> u8 {\n    resolve_target()\n}\n";
    let (root, answer) = run(
        "cross-language",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", "def resolve_target(x):\n    return x * 2\n"),
            (
                "pkg/caller.py",
                "from .core import resolve_target\n\n\ndef run():\n    return resolve_target(1)\n",
            ),
            ("src/lib.rs", "pub mod caller;\npub mod core;\n"),
            ("src/core.rs", rust),
            (
                "src/caller.rs",
                "use crate::core::resolve_target;\n\npub fn run() -> u8 {\n    resolve_target()\n}\n",
            ),
        ],
        &[("resolve_target", "pkg/core.py", None, "locate_target")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(read(&root, "src/core.rs"), rust);
    assert!(read(&root, "src/caller.rs").starts_with("use crate::core::resolve_target;"));
    assert!(read(&root, "pkg/caller.py").contains("return locate_target(1)"));
}
