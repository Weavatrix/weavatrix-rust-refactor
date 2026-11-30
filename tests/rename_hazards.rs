//! Renames that compile or load and still break the program: a method whose name a standard
//! library or a package also uses, a caller in another language, a module that shadows what it
//! re-exports, a new name the receiver already answers to, one side of a trait, a method the
//! runtime calls without naming it, a path written in an attribute's string, a shorthand property.
//!
//! Each case is either a plan that leaves the other code alone (checked by its edits, or by the
//! applied file whole) or an answer an agent cannot apply blindly: `BLOCKED`, `CONFLICT`, or a
//! `PARTIAL` plan that lists the site.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const PACKAGE: (&str, &str) = ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n");

/// One requested rename: the symbol's name, its file, optionally its line, and the new name.
type Request<'a> = (&'a str, &'a str, Option<u32>, &'a str);

/// A fixture name, its files, the rename, and the file of a caller the answer has to account for.
type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], Request<'a>, &'a str);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-hazards-{}-{name}", std::process::id()));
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

fn preview(name: &str, files: &[(&str, &str)], renames: &[Request<'_>], batch: bool) -> Value {
    run(name, files, renames, batch, false).1
}

fn rename(name: &str, files: &[(&str, &str)], request: Request<'_>) -> Value {
    preview(name, files, &[request], false)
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

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A plan an agent would apply without reviewing anything: planned and labelled complete.
fn clean(answer: &Value) -> bool {
    matches!(status(answer), "PLANNED" | "PREVIEW_OK") && completeness(answer) == "COMPLETE"
}

/// The lines the plan edits in `path`.
fn edited(answer: &Value, path: &str) -> Vec<u64> {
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
        .filter_map(|edit| edit.get("startLine").and_then(Value::as_u64))
        .collect()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("readable")
}

fn conflict_kinds(answer: &Value) -> Vec<String> {
    answer
        .get("conflicts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|conflict| conflict.get("kind").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

// ---------------------------------------------------------------------------------------------
// A method name the standard library or a package also uses
// ---------------------------------------------------------------------------------------------

/// `Peekable::peek`, `VecDeque::push_back` and `u32::saturating_sub` were missing from a
/// hand-written list: a user method of that name was judged unique and the std call renamed in a
/// COMPLETE plan that no longer compiled.
#[test]
fn rust_std_method_calls_are_never_renamed_with_a_user_method() {
    let cases: [(&str, &str, &str, &str, u64); 3] = [
        (
            "peek",
            "pub struct Cursor {\n    pos: usize,\n}\n\nimpl Cursor {\n    pub fn peek(&self) -> usize {\n        self.pos\n    }\n}\n",
            "use crate::a::Cursor;\n\npub fn first(c: &Cursor, v: &[u8]) -> usize {\n    let mut it = v.iter().peekable();\n    let _ = it.peek();\n    c.peek()\n}\n",
            "src/b.rs",
            5,
        ),
        (
            "push_back",
            "pub struct Queue {\n    items: std::collections::VecDeque<u8>,\n}\n\nimpl Queue {\n    pub fn push_back(&mut self, x: u8) {\n        self.items.push_back(x);\n    }\n}\n",
            "use crate::a::Queue;\n\npub fn fill(q: &mut Queue) {\n    q.push_back(1);\n}\n",
            "src/a.rs",
            7,
        ),
        (
            "saturating_sub",
            "pub struct Money(pub u32);\n\nimpl Money {\n    pub fn saturating_sub(&self, other: u32) -> u32 {\n        self.0.saturating_sub(other)\n    }\n}\n",
            "use crate::a::Money;\n\npub fn left(m: &Money) -> u32 {\n    m.saturating_sub(3)\n}\n",
            "src/a.rs",
            5,
        ),
    ];
    for (name, a, b, std_file, std_line) in cases {
        let answer = rename(
            &format!("std-{name}"),
            &[
                ("src/lib.rs", "pub mod a;\npub mod b;\n"),
                ("src/a.rs", a),
                ("src/b.rs", b),
            ],
            (name, "src/a.rs", None, "renamed_method"),
        );
        assert!(
            !edited(&answer, std_file).contains(&std_line),
            "`{name}`: the std call at {std_file}:{std_line} is renamed: {answer:?}"
        );
        assert_eq!(status(&answer), "BLOCKED", "`{name}`: {answer:?}");
        assert_eq!(text(&answer, "callProof"), "STANDARD_NAME", "{answer:?}");
    }
}

/// A derive the backend cannot read may give another type a method named after a field
/// (`#[derive(Builder)]` writes a `listen_port` setter), so the name is not unique.
#[test]
fn a_field_beside_an_unknown_derive_keeps_dot_calls_unattributed() {
    let answer = rename(
        "derived-accessor",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Server;\n\nimpl Server {\n    pub fn listen_port(&self) -> u16 {\n        1\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "#[derive(derive_builder::Builder)]\npub struct Config {\n    listen_port: u16,\n}\n\npub fn go(s: &crate::a::Server, b: &mut ConfigBuilder) -> u16 {\n    b.listen_port(8080);\n    s.listen_port()\n}\n",
            ),
        ],
        ("listen_port", "src/a.rs", None, "bound_port"),
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_eq!(text(&answer, "callProof"), "DERIVED_ACCESSOR", "{answer:?}");
}

/// `Math.abs`, `process.exit` and a `pg` pool's `query` were renamed with a class method of the
/// same name in a COMPLETE plan, which then threw at run time.
#[test]
fn script_builtin_and_dependency_calls_are_never_renamed_with_a_class_method() {
    let abs = rename(
        "js-math-abs",
        &[
            PACKAGE,
            (
                "src/vec.mjs",
                "export class Vec2 {\n  constructor(x) {\n    this.x = x\n  }\n\n  abs() {\n    return new Vec2(Math.abs(this.x))\n  }\n}\n",
            ),
            (
                "src/use.mjs",
                "import { Vec2 } from './vec.mjs'\n\nexport const v = new Vec2(-1).abs()\nexport const n = Math.abs(-2)\n",
            ),
        ],
        ("abs", "src/vec.mjs", None, "magnitude"),
    );
    assert!(!edited(&abs, "src/vec.mjs").contains(&7), "{abs:?}");
    assert!(!edited(&abs, "src/use.mjs").contains(&4), "{abs:?}");
    let exit = rename(
        "js-process-exit",
        &[
            PACKAGE,
            (
                "src/app.mjs",
                "export class App {\n  exit(code) {\n    return code\n  }\n}\n\nexport function quit(app) {\n  app.exit(1)\n  process.exit(0)\n}\n",
            ),
        ],
        ("exit", "src/app.mjs", None, "leave"),
    );
    assert!(!edited(&exit, "src/app.mjs").contains(&9), "{exit:?}");
    let query = rename(
        "js-pg-query",
        &[
            PACKAGE,
            (
                "src/repo.mjs",
                "export class Repo {\n  query(sql) {\n    return [sql]\n  }\n}\n",
            ),
            (
                "src/use.mjs",
                "import pg from 'pg'\nimport { Repo } from './repo.mjs'\n\nconst pool = new pg.Pool()\n\nexport async function run() {\n  await pool.query('select 1')\n  return new Repo().query('x')\n}\n",
            ),
        ],
        ("query", "src/repo.mjs", None, "select"),
    );
    assert!(!edited(&query, "src/use.mjs").contains(&7), "{query:?}");
}

/// A method name no list carries, called on a package's object and on the class's own: the
/// package's call is provably not the method, so it is neither renamed nor held against the plan.
/// The class's own call is renamed by the name, the one site that keeps the plan `PARTIAL`.
#[test]
fn a_package_s_member_of_a_unique_name_is_left_alone_and_held_against_nothing() {
    let use_file = "import lib from 'some-lib'\nimport { Thing } from './thing.mjs'\n\nconst client = lib.connectClient()\n\nexport function run() {\n  lib.frobnicateAll(1)\n  client.frobnicateAll(2)\n  return new Thing().frobnicateAll(3)\n}\n";
    let (root, answer) = run(
        "js-package-member",
        &[
            PACKAGE,
            (
                "src/thing.mjs",
                "export class Thing {\n  frobnicateAll(x) {\n    return x\n  }\n}\n",
            ),
            ("src/use.mjs", use_file),
        ],
        &[("frobnicateAll", "src/thing.mjs", None, "frobnicateEach")],
        false,
        true,
    );
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/use.mjs"),
        use_file.replace(
            "new Thing().frobnicateAll(3)",
            "new Thing().frobnicateEach(3)"
        )
    );
}

/// `os.path.exists` and `json.dumps` were planned as RESOLVED edits of a method of the same name:
/// the graph's edge was trusted although the receiver is a standard library module.
#[test]
fn python_module_function_calls_are_never_renamed_with_a_method() {
    let exists = rename(
        "py-exists",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/store.py",
                "import os\n\n\nclass Store:\n    def exists(self, key):\n        return os.path.exists(key)\n\n\ndef check(s):\n    return s.exists('a')\n",
            ),
        ],
        ("exists", "pkg/store.py", None, "has_key"),
    );
    assert!(!edited(&exists, "pkg/store.py").contains(&6), "{exists:?}");
    let dumps = rename(
        "py-dumps",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/model.py",
                "import json\n\n\nclass Model:\n    def dumps(self):\n        return json.dumps({})\n\n    def again(self):\n        return self.dumps()\n",
            ),
        ],
        ("dumps", "pkg/model.py", None, "serialize"),
    );
    assert!(!edited(&dumps, "pkg/model.py").contains(&6), "{dumps:?}");
}

/// A third-party module's function of a name no list carries: not the method, whatever edge the
/// graph drew, and not held against the plan.
#[test]
fn a_python_package_s_function_of_a_unique_name_is_left_alone() {
    let module = "import fancylib\n\n\nclass Store:\n    def frobnicate_all(self, key):\n        return fancylib.frobnicate_all(key)\n\n\ndef check(s):\n    return s.frobnicate_all('a')\n";
    let (root, answer) = run(
        "py-package-function",
        &[("pkg/__init__.py", ""), ("pkg/store.py", module)],
        &[("frobnicate_all", "pkg/store.py", None, "frobnicate_each")],
        false,
        true,
    );
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "pkg/store.py"),
        "import fancylib\n\n\nclass Store:\n    def frobnicate_each(self, key):\n        return fancylib.frobnicate_all(key)\n\n\ndef check(s):\n    return s.frobnicate_each('a')\n"
    );
}

// ---------------------------------------------------------------------------------------------
// Callers in another language
// ---------------------------------------------------------------------------------------------

/// C calling a `#[no_mangle] extern "C"` function, JavaScript calling a Solidity function and
/// Python importing a `#[pyfunction]` call across languages; hiding them made the plans COMPLETE.
#[test]
fn cross_language_callers_keep_the_rename_partial_and_listed() {
    let cases: [Case<'_>; 3] = [
        (
            "ffi-c",
            &[
                (
                    "src/lib.rs",
                    "#[unsafe(no_mangle)]\npub extern \"C\" fn wvx_compute(x: i32) -> i32 {\n    x + 1\n}\n",
                ),
                (
                    "c/main.c",
                    "int wvx_compute(int x);\n\nint main(void) {\n    return wvx_compute(1);\n}\n",
                ),
            ],
            ("wvx_compute", "src/lib.rs", None, "wvx_calc"),
            "c/main.c",
        ),
        (
            "sol-js",
            &[
                PACKAGE,
                (
                    "contracts/Token.sol",
                    "pragma solidity ^0.8.0;\n\ncontract Token {\n    function transferAll(address to) public {\n    }\n}\n",
                ),
                (
                    "app/client.mjs",
                    "export async function send(token, to) {\n  await token.transferAll(to)\n}\n",
                ),
            ],
            ("transferAll", "contracts/Token.sol", None, "moveAll"),
            "app/client.mjs",
        ),
        (
            "pyo3",
            &[
                (
                    "src/lib.rs",
                    "#[pyfunction]\npub fn compute_sum(a: i64, b: i64) -> i64 {\n    a + b\n}\n",
                ),
                (
                    "py/app.py",
                    "from fastlib import compute_sum\n\n\ndef run():\n    return compute_sum(1, 2)\n",
                ),
            ],
            ("compute_sum", "src/lib.rs", None, "add_up"),
            "py/app.py",
        ),
    ];
    for (name, files, request, caller) in cases {
        let answer = rename(name, files, request);
        assert!(
            !clean(&answer) && format!("{answer:?}").contains(caller),
            "{name}: the caller in {caller} is neither edited nor listed: {answer:?}"
        );
    }
}

/// A plain Rust function, which nothing exports, is not held against a JavaScript call of the
/// same name; the call is still listed, as another language's code.
#[test]
fn another_language_s_call_of_a_plain_function_is_listed_but_not_held_against_it() {
    let answer = rename(
        "plain-cross",
        &[
            PACKAGE,
            (
                "src/lib.rs",
                "pub fn compute_total(x: u32) -> u32 {\n    x\n}\n",
            ),
            ("web/app.mjs", "export const r = compute_total(1)\n"),
        ],
        ("compute_total", "src/lib.rs", None, "sum_total"),
    );
    assert!(clean(&answer), "{answer:?}");
    assert!(
        format!("{answer:?}").contains("OTHER_LANGUAGE_OCCURRENCE"),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Module shadowing, inherited names, traits and implicit protocols
// ---------------------------------------------------------------------------------------------

/// A barrel that `export *`s the module but declares its own export of the name: ESM resolves
/// the importer to the barrel's own function, so neither importer may be renamed.
#[test]
fn a_barrel_that_shadows_a_star_export_keeps_its_importers() {
    let barrel = (
        "src/barrel.mjs",
        "export * from './pack.mjs'\n\nexport function packRecords(x) {\n  return 'local'\n}\n",
    );
    let pack = (
        "src/pack.mjs",
        "export function packRecords(x) {\n  return [x]\n}\n",
    );
    let consumers = [
        "import * as barrel from './barrel.mjs'\n\nexport const viaBarrel = barrel.packRecords(2)\n",
        "import { packRecords } from './barrel.mjs'\n\nexport const viaBarrel = packRecords(2)\n",
    ];
    for (index, consumer) in consumers.iter().enumerate() {
        let answer = rename(
            &format!("barrel-shadow-{index}"),
            &[PACKAGE, pack, barrel, ("src/b.mjs", *consumer)],
            ("packRecords", "src/pack.mjs", None, "bundleRecords"),
        );
        assert!(
            edited(&answer, "src/b.mjs").is_empty(),
            "consumer {index} of the barrel's own function is renamed: {answer:?}"
        );
    }
}

/// A new name the receiver already answers to through a subclass, a base class or a trait's
/// default method: the rename would silently change which method a call runs.
#[test]
fn a_new_name_the_receiver_already_inherits_is_a_conflict() {
    let js = rename(
        "js-subclass-name",
        &[
            PACKAGE,
            (
                "src/base.mjs",
                "export class Base {\n  bumpUp() {\n    return 1\n  }\n}\n\nexport class Child extends Base {\n  bumpDown() {\n    return 2\n  }\n}\n\nexport const r = new Child().bumpUp()\n",
            ),
        ],
        ("bumpUp", "src/base.mjs", None, "bumpDown"),
    );
    assert_eq!(status(&js), "CONFLICT", "{js:?}");
    let py = rename(
        "py-subclass-name",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/base.py",
                "class Base:\n    def bump_up(self):\n        return 1\n\n\nclass Child(Base):\n    def bump_down(self):\n        return 2\n\n\ndef go():\n    return Child().bump_up()\n",
            ),
        ],
        ("bump_up", "pkg/base.py", None, "bump_down"),
    );
    assert_eq!(status(&py), "CONFLICT", "{py:?}");
    let rust = rename(
        "rust-trait-default-name",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub trait Gate {\n    fn beta_go(&self) -> u8 {\n        2\n    }\n}\n\npub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn alpha_go(&self) -> u8 {\n        1\n    }\n}\n\nimpl Gate for Risk {}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::{Gate, Risk};\n\npub fn go(r: &Risk) -> u8 {\n    r.alpha_go() * 10 + r.beta_go()\n}\n",
            ),
        ],
        ("alpha_go", "src/a.rs", None, "beta_go"),
    );
    assert_eq!(status(&rust), "CONFLICT", "{rust:?}");
    assert!(conflict_kinds(&rust).contains(&"NAME_INHERITED".to_owned()));
}

/// The same from the other side: a base class's method, a derived trait's method, and a method
/// a class gets from a base outside the repository.
#[test]
fn a_new_name_from_a_base_a_derive_or_an_outside_base_is_a_conflict() {
    let js = rename(
        "js-base-name",
        &[
            PACKAGE,
            (
                "src/base.mjs",
                "export class Base {\n  bumpDown() {\n    return 2\n  }\n}\n\nexport class Child extends Base {\n  bumpUp() {\n    return 1\n  }\n}\n\nexport const r = new Child().bumpDown()\n",
            ),
        ],
        ("bumpUp", "src/base.mjs", None, "bumpDown"),
    );
    assert_eq!(status(&js), "CONFLICT", "{js:?}");
    let derived = rename(
        "rust-derive-name",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "#[derive(Clone)]\npub struct Shape(pub u8);\n\nimpl Shape {\n    pub fn duplicate_shape(&self) -> Self {\n        Shape(self.0)\n    }\n}\n\npub fn go(s: &Shape) -> Shape {\n    s.clone()\n}\n",
            ),
        ],
        ("duplicate_shape", "src/a.rs", None, "clone"),
    );
    assert_eq!(status(&derived), "CONFLICT", "{derived:?}");
    let outside = rename(
        "py-dict-base",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/store.py",
                "class Store(dict):\n    def fetch_item(self, key):\n        return self[key]\n",
            ),
        ],
        ("fetch_item", "pkg/store.py", None, "get"),
    );
    assert_eq!(status(&outside), "CONFLICT", "{outside:?}");
}

/// A trait method renamed on its own: the trait and its implementations would disagree. Both
/// sides are refused even with no call site; renamed together in one batch, they are planned.
#[test]
fn a_trait_method_is_never_renamed_on_one_side() {
    let files = [
        ("src/lib.rs", "pub mod a;\n"),
        (
            "src/a.rs",
            "pub trait Shape {\n    fn area(&self) -> f64;\n}\n\npub struct Circle;\n\nimpl Shape for Circle {\n    fn area(&self) -> f64 {\n        1.0\n    }\n}\n",
        ),
    ];
    for line in [8, 2] {
        let answer = rename(
            &format!("trait-side-{line}"),
            &files,
            ("area", "src/a.rs", Some(line), "surface"),
        );
        assert!(
            answer.get("confirmToken").is_none(),
            "line {line}: a one-sided trait rename is applicable: {answer:?}"
        );
        assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    }
    let (root, both) = run(
        "trait-both-sides",
        &files,
        &[
            ("area", "src/a.rs", Some(2), "surface"),
            ("area", "src/a.rs", Some(8), "surface"),
        ],
        true,
        true,
    );
    assert_eq!(status(&both), "PREVIEW_OK", "{both:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        files[1].1.replace("fn area", "fn surface")
    );
}

/// A trait method renamed whole — the trait's declaration and every implementation in one batch,
/// as the one-sided refusal recommends — takes its `.area()` calls with it: every `fn area` such
/// a call could reach is renamed in the batch. Each call is matched by the name (`LEXICAL_EXACT`).
/// A call through a path the backend does not resolve, a standard method's name, or a batch
/// that leaves one implementation out stays refused.
#[test]
fn a_trait_method_renamed_whole_takes_its_calls_with_it() {
    let source = "pub trait Shape {\n    fn area(&self) -> f64;\n}\n\npub struct Circle;\n\nimpl Shape for Circle {\n    fn area(&self) -> f64 {\n        1.0\n    }\n}\n\npub struct Square;\n\nimpl Shape for Square {\n    fn area(&self) -> f64 {\n        4.0\n    }\n}\n";
    let caller = "use crate::a::{Circle, Shape};\n\npub fn total(c: &Circle) -> f64 {\n    c.area() + crate::a::Square.area()\n}\n";
    let files = [
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/a.rs", source),
        ("src/b.rs", caller),
    ];
    let whole = [
        ("area", "src/a.rs", Some(2), "surface"),
        ("area", "src/a.rs", Some(8), "surface"),
        ("area", "src/a.rs", Some(16), "surface"),
    ];
    for batch in [&whole[..], &[whole[2], whole[0], whole[1]][..]] {
        let (root, answer) = run("trait-whole-calls", &files, batch, true, true);
        assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
        assert_eq!(edited(&answer, "src/b.rs"), [4, 4], "{answer:?}");
        assert_eq!(
            read(&root, "src/a.rs"),
            source.replace("fn area", "fn surface")
        );
        assert_eq!(
            read(&root, "src/b.rs"),
            caller.replace(".area()", ".surface()")
        );
    }
    let partial = preview("trait-part-calls", &files, &whole[..2], true);
    assert_eq!(status(&partial), "BLOCKED", "{partial:?}");
    let pathed = preview(
        "trait-path-calls",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", source),
            (
                "src/b.rs",
                "use crate::a::{Circle, Shape};\n\npub fn total(c: &Circle) -> f64 {\n    c.area() + Shape::area(c)\n}\n",
            ),
        ],
        &whole,
        true,
    );
    assert_eq!(status(&pathed), "BLOCKED", "{pathed:?}");
    let standard = preview(
        "trait-standard-calls",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub trait Sized2 {\n    fn len(&self) -> usize;\n}\n\npub struct Bag;\n\nimpl Sized2 for Bag {\n    fn len(&self) -> usize {\n        0\n    }\n}\n\npub fn count(b: &Bag) -> usize {\n    b.len()\n}\n",
            ),
        ],
        &[
            ("len", "src/a.rs", Some(2), "size"),
            ("len", "src/a.rs", Some(8), "size"),
        ],
        true,
    );
    assert_eq!(status(&standard), "BLOCKED", "{standard:?}");
}

/// An implementation of a trait from outside the repository can never be renamed: there is no
/// declaration to rename with it.
#[test]
fn a_method_of_an_outside_trait_is_refused() {
    let answer = preview(
        "outside-trait",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub struct Label;\n\nimpl std::fmt::Display for Label {\n    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n        f.write_str(\"label\")\n    }\n}\n",
            ),
        ],
        &[("fmt", "src/a.rs", None, "render_label")],
        true,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("confirmToken").is_none(), "{answer:?}");
}

/// Python dunders and JavaScript `toString` are called by the runtime with no call site in the
/// code; renaming one alone was a COMPLETE plan that silently changed behaviour.
#[test]
fn an_implicitly_called_protocol_method_is_not_a_complete_rename() {
    let money = [
        ("pkg/__init__.py", ""),
        (
            "pkg/m.py",
            "class Money:\n    def __init__(self, v):\n        self.v = v\n\n    def __str__(self):\n        return str(self.v)\n\n\ndef show():\n    return str(Money(1))\n",
        ),
    ];
    let py = rename(
        "py-dunder",
        &money,
        ("__str__", "pkg/m.py", None, "__text__"),
    );
    assert!(!clean(&py), "{py:?}");
    let plain = rename(
        "py-dunder-plain",
        &money,
        ("__str__", "pkg/m.py", None, "as_text"),
    );
    assert_eq!(status(&plain), "BLOCKED", "{plain:?}");
    assert_eq!(text(&plain, "callProof"), "IMPLICIT_PROTOCOL", "{plain:?}");
    let js = rename(
        "js-tostring",
        &[
            PACKAGE,
            (
                "src/money.mjs",
                "export class Money {\n  constructor(v) {\n    this.v = v\n  }\n\n  toString() {\n    return `$${this.v}`\n  }\n}\n\nexport const shown = `${new Money(1)}`\n",
            ),
        ],
        ("toString", "src/money.mjs", None, "format"),
    );
    assert!(!clean(&js), "{js:?}");
    let to_protocol = rename(
        "js-to-tostring",
        &[
            PACKAGE,
            (
                "src/money.mjs",
                "export class Money {\n  describeMoney() {\n    return 'm'\n  }\n}\n\nexport const shown = `${new Money()}`\n",
            ),
        ],
        ("describeMoney", "src/money.mjs", None, "toString"),
    );
    assert_eq!(status(&to_protocol), "CONFLICT", "{to_protocol:?}");
}

// ---------------------------------------------------------------------------------------------
// Paths and names the plan cannot see as code
// ---------------------------------------------------------------------------------------------

/// `#[serde(default = "crate::a::Config::default_port")]`: serde's derive expands the string
/// into a call, so the plan cannot be COMPLETE without it.
#[test]
fn an_attribute_string_path_keeps_the_rename_partial() {
    let answer = rename(
        "serde-path",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Config {\n    pub port: u16,\n}\n\nimpl Config {\n    pub fn default_port() -> u16 {\n        8080\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "#[derive(serde::Deserialize)]\npub struct Raw {\n    #[serde(default = \"crate::a::Config::default_port\")]\n    pub port: u16,\n}\n\npub fn fallback() -> u16 {\n    crate::a::Config::default_port()\n}\n",
            ),
        ],
        ("default_port", "src/a.rs", None, "fallback_port"),
    );
    assert!(
        !clean(&answer) || edited(&answer, "src/b.rs").contains(&3),
        "{answer:?}"
    );
}

/// The same for a free function named by a key that takes a function, while a `rename = ".."`
/// string of the same text is a field's wire name and stays text.
#[test]
fn a_function_key_s_string_is_code_and_a_wire_name_is_text() {
    let manifest = (
        "src/lib.rs",
        "pub mod a;\n\npub fn default_port() -> u16 {\n    8080\n}\n",
    );
    let keyed = rename(
        "serde-default-fn",
        &[
            manifest,
            (
                "src/a.rs",
                "#[derive(serde::Deserialize)]\npub struct Raw {\n    #[serde(default = \"default_port\")]\n    pub port: u16,\n}\n",
            ),
        ],
        ("default_port", "src/lib.rs", None, "fallback_port"),
    );
    assert_eq!(completeness(&keyed), "PARTIAL", "{keyed:?}");
    let wire = rename(
        "serde-wire-name",
        &[
            manifest,
            (
                "src/a.rs",
                "#[derive(serde::Deserialize)]\npub struct Raw {\n    #[serde(rename = \"default_port\")]\n    pub port: u16,\n}\n",
            ),
        ],
        ("default_port", "src/lib.rs", None, "fallback_port"),
    );
    assert!(clean(&wire), "{wire:?}");
}

/// `module.exports = { name }` and `export default { name }` are both a reference to the binding
/// and the key importers read. The plan renames the reference and keeps the key
/// (`name: newName`); a shorthand in an object no module exports is refused, since nothing
/// proves whether its key is read by name.
#[test]
fn a_shorthand_property_keeps_its_key_in_a_public_shape_and_is_refused_elsewhere() {
    let (root, commonjs) = run(
        "cjs-shorthand",
        &[
            ("package.json", "{\"name\":\"x\"}\n"),
            (
                "src/core.cjs",
                "function cjsCompute(x) {\n  return x + 1\n}\n\nmodule.exports = { cjsCompute }\n",
            ),
            (
                "src/use.cjs",
                "const { cjsCompute } = require('./core.cjs')\n\nmodule.exports.r = cjsCompute(1)\n",
            ),
        ],
        &[("cjsCompute", "src/core.cjs", None, "cjsCompute2")],
        false,
        true,
    );
    assert_eq!(status(&commonjs), "PLANNED", "{commonjs:?}");
    assert!(
        read(&root, "src/core.cjs").contains("module.exports = { cjsCompute: cjsCompute2 }"),
        "{commonjs:?}"
    );
    assert_eq!(
        read(&root, "src/use.cjs"),
        "const { cjsCompute } = require('./core.cjs')\n\nmodule.exports.r = cjsCompute(1)\n",
        "the consumer reads the kept key and is not edited"
    );
    let module = rename(
        "esm-default-shorthand",
        &[
            PACKAGE,
            (
                "src/core.mjs",
                "function esmCompute(x) {\n  return x + 1\n}\n\nexport default { esmCompute }\nexport const table = {\n  esmCompute,\n}\n",
            ),
        ],
        ("esmCompute", "src/core.mjs", None, "esmCompute2"),
    );
    assert!(clean(&module), "{module:?}");
    assert_eq!(edited(&module, "src/core.mjs"), [1, 5, 7], "{module:?}");
    let local = rename(
        "local-shorthand",
        &[
            PACKAGE,
            (
                "src/core.mjs",
                "export function localCompute(x) {\n  return x + 1\n}\n\nconst table = { localCompute }\nexport const run = () => table.localCompute(1)\n",
            ),
        ],
        ("localCompute", "src/core.mjs", None, "localCompute2"),
    );
    assert_eq!(status(&local), "BLOCKED", "{local:?}");
    assert!(local.get("plan").is_none(), "{local:?}");
    assert!(
        local
            .get("shorthandProperties")
            .and_then(Value::as_array)
            .is_some_and(|found| found
                .iter()
                .any(|entry| entry.get("line").and_then(Value::as_u64) == Some(5))),
        "{local:?}"
    );
}

/// A `NAME_COLLISION` conflict names its line, as `NAME_TAKEN` does.
#[test]
fn a_name_collision_conflict_carries_a_line() {
    let answer = preview(
        "collision-line",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn first_one() -> u8 {\n    1\n}\n\npub fn second_one() -> u8 {\n    2\n}\n",
            ),
        ],
        &[
            ("first_one", "src/a.rs", None, "same_one"),
            ("second_one", "src/a.rs", None, "same_one"),
        ],
        true,
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    let conflict = answer
        .get("conflicts")
        .and_then(Value::as_array)
        .and_then(|all| all.first().cloned())
        .unwrap_or(Value::Null);
    assert_eq!(
        conflict.get("line").and_then(Value::as_u64),
        Some(5),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Needless refusals
// ---------------------------------------------------------------------------------------------

/// `Maker::<u8>::make_one()` names the owning type with a turbofish.
#[test]
fn a_turbofish_path_to_the_owning_type_is_renamed() {
    let (root, answer) = run(
        "turbofish",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Maker<T>(pub T);\n\nimpl<T: Default> Maker<T> {\n    pub fn make_one() -> Self {\n        Maker(T::default())\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::Maker;\n\npub fn go() -> Maker<u8> {\n    Maker::<u8>::make_one()\n}\n\npub fn again() -> Maker<u8> {\n    <Maker<u8>>::make_one()\n}\n",
            ),
        ],
        &[("make_one", "src/a.rs", None, "build_one")],
        false,
        true,
    );
    assert!(clean(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/b.rs"),
        "use crate::a::Maker;\n\npub fn go() -> Maker<u8> {\n    Maker::<u8>::build_one()\n}\n\npub fn again() -> Maker<u8> {\n    <Maker<u8>>::build_one()\n}\n"
    );
}

/// `this.onClickWidget.bind(this)`: a member of a method whose name nothing else carries is the
/// method, read rather than called.
#[test]
fn a_bound_member_of_a_unique_method_is_renamed() {
    let (root, answer) = run(
        "js-bind",
        &[
            PACKAGE,
            (
                "src/w.mjs",
                "export class Widget {\n  constructor() {\n    this.handler = this.onClickWidget.bind(this)\n  }\n\n  onClickWidget() {\n    return 1\n  }\n}\n\nexport const r = new Widget().onClickWidget()\n",
            ),
        ],
        &[("onClickWidget", "src/w.mjs", None, "handleClick")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        read(&root, "src/w.mjs"),
        "export class Widget {\n  constructor() {\n    this.handler = this.handleClick.bind(this)\n  }\n\n  handleClick() {\n    return 1\n  }\n}\n\nexport const r = new Widget().handleClick()\n"
    );
}
