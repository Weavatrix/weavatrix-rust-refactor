//! `organize_imports` and the uses a name count alone does not see.
//!
//! Each case was found by the independent verifier of the `organize_imports` repair and fails on
//! 4e4dad7: a path through `self::`, `super::` or `crate::`; a child module of a crate root other
//! than lib.rs, main.rs or mod.rs; a path spelled in an attribute string; a Python submodule
//! imported for its side effects or kept by `# noqa`; Kotlin operator conventions; a JSX pragma
//! factory; C++ `using enum` and operator using-declarations; a Go package whose name its path
//! does not give. Removing any of them broke a real build (cargo check E0432 / E0425 / E0433,
//! g++ -std=c++20, go vet) or stopped a module from being imported. The last cases keep the
//! answer honest and fast: reasons that say what happened, a narrower test of which Python
//! modules import from this one, and one lex per file however many imports it has.
//!
//! Every case that removes something applies the plan; every applied Rust result is parsed.

use blazingly_json::{Value, json};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const FIXTURE: &str = "pub mod inner {\n    pub fn alpha() -> u32 {\n        1\n    }\n}\n\npub fn gamma() -> u32 {\n    3\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-oi-hidden-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

/// A crate whose `src/lib.rs` declares `fixture` and `module`, with `src/{module}.rs`.
fn rust_repository(label: &str, module: &str, source: &str) -> (PathBuf, String) {
    let lib = format!("pub mod fixture;\npub mod {module};\n");
    let file = format!("src/{module}.rs");
    let root = repository(
        label,
        &[
            ("src/lib.rs", lib.as_str()),
            ("src/fixture.rs", FIXTURE),
            (file.as_str(), source),
        ],
    );
    (root, file)
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn organize(root: &Path, file: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "organize_imports", &json!({"file": file}))
        .expect("declared tool")
}

/// Plans, previews and applies, returning the file as it ends up on disk.
fn apply(root: &Path, file: &str) -> String {
    let engine = Weavatrix::open(root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let planned = session
        .call(&state, "organize_imports", &json!({"file": file}))
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    fs::read_to_string(root.join(file)).expect("file")
}

fn parses_as_rust(text: &str) {
    if let Err(error) = syn::parse_file(text) {
        panic!("the rewritten file does not parse: {error}\n{text}");
    }
}

fn strings(answer: &Value, key: &str, field: &str) -> Vec<String> {
    answer
        .get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    entry
                        .as_str()
                        .or_else(|| entry.get(field).and_then(Value::as_str))
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn removed(answer: &Value) -> Vec<String> {
    strings(answer, "removed", "binding")
}

/// The reason `binding` is reported as uncertain, if it is.
fn uncertain_reason(answer: &Value, binding: &str) -> Option<String> {
    answer
        .get("uncertain")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("binding").and_then(Value::as_str) == Some(binding))
        .and_then(|entry| entry.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
}

/// Fails when `binding` is planned for removal; returns the answer.
fn kept(root: &Path, file: &str, binding: &str) -> Value {
    let answer = organize(root, file);
    assert!(
        !removed(&answer).iter().any(|name| name == binding),
        "{file}: `{binding}` is used, but the plan removes it: {answer:?}"
    );
    answer
}

// ---------------------------------------------------------------------------------------------
// Rust: paths through `self::`, `super::` and `crate::`
// ---------------------------------------------------------------------------------------------

// `self::inner` resolves `inner` through the module's own bindings, imports included. Removing
// the import gave E0432 (could not find `inner` in `self`). An unrelated unused import still
// goes, and the result parses.
#[test]
fn a_self_path_through_a_private_import_keeps_it() {
    let (root, file) = rust_repository(
        "self-path",
        "a1",
        "use crate::fixture::inner;\nuse crate::fixture::gamma;\nuse self::inner::alpha;\n\npub fn f() -> u32 {\n    alpha()\n}\n",
    );
    let answer = kept(&root, &file, "inner");
    assert_eq!(removed(&answer), vec!["gamma"], "{answer:?}");
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert_eq!(
        after,
        "use crate::fixture::inner;\nuse self::inner::alpha;\n\npub fn f() -> u32 {\n    alpha()\n}\n"
    );
}

// The same through an inline child's `use super::inner::alpha;` (E0432 in `super`).
#[test]
fn an_inline_child_use_super_path_keeps_the_parent_import() {
    let (root, file) = rust_repository(
        "super-path",
        "a2",
        "use crate::fixture::inner;\n\nmod sub {\n    use super::inner::alpha;\n\n    pub fn s() -> u32 {\n        alpha()\n    }\n}\n\npub fn f() -> u32 {\n    sub::s()\n}\n",
    );
    kept(&root, &file, "inner");
}

// The same through an inline child's rename `use super::gamma as g;` (E0432 no `gamma`).
#[test]
fn an_inline_child_rename_of_a_parent_import_keeps_it() {
    let (root, file) = rust_repository(
        "super-rename",
        "a3",
        "use crate::fixture::gamma;\n\nmod sub {\n    use super::gamma as g;\n\n    pub fn s() -> u32 {\n        g()\n    }\n}\n\npub fn f() -> u32 {\n    sub::s()\n}\n",
    );
    kept(&root, &file, "gamma");
}

// Near variants: `super::super::` from two inline modules down, and a `self::{...}` group.
#[test]
fn chained_super_and_grouped_self_paths_keep_their_imports() {
    let (root, file) = rust_repository(
        "super-chain",
        "a4",
        "use crate::fixture::gamma;\n\nmod a {\n    pub mod b {\n        use super::super::gamma as g;\n\n        pub fn s() -> u32 {\n            g()\n        }\n    }\n}\n\npub fn f() -> u32 {\n    a::b::s()\n}\n",
    );
    kept(&root, &file, "gamma");
    let (root, file) = rust_repository(
        "self-group",
        "a5",
        "use crate::fixture::inner;\nuse self::{inner::alpha};\n\npub fn f() -> u32 {\n    alpha()\n}\n",
    );
    kept(&root, &file, "inner");
}

// ---------------------------------------------------------------------------------------------
// Rust: child modules of crate roots
// ---------------------------------------------------------------------------------------------

// tests/it.rs is a crate root: `mod common;` is tests/common/mod.rs, not tests/it/common.rs.
// Removing gamma gave E0425 in tests/common/mod.rs. An import the child does not name still
// goes.
#[test]
fn a_test_crate_root_child_module_keeps_the_import_it_reaches() {
    let root = repository(
        "tests-common",
        &[
            ("src/lib.rs", "pub mod fixture;\n"),
            ("src/fixture.rs", FIXTURE),
            (
                "tests/it.rs",
                "use fixture::fixture::gamma;\nuse fixture::fixture::inner;\n\nmod common;\n\n#[test]\nfn t() {\n    assert_eq!(common::c(), 3);\n}\n",
            ),
            (
                "tests/common/mod.rs",
                "use super::*;\n\npub fn c() -> u32 {\n    gamma()\n}\n",
            ),
        ],
    );
    let answer = kept(&root, "tests/it.rs", "gamma");
    assert_eq!(removed(&answer), vec!["inner"], "{answer:?}");
    let reason = uncertain_reason(&answer, "gamma").expect("gamma is uncertain");
    assert!(reason.contains("child module"), "{reason}");
    let after = apply(&root, "tests/it.rs");
    parses_as_rust(&after);
    assert!(
        after.starts_with("use fixture::fixture::gamma;\n\nmod common;"),
        "{after:?}"
    );
}

// A binary under src/bin/ is a crate root too; its `mod util;` is src/bin/util.rs.
#[test]
fn a_binary_crate_root_child_module_keeps_the_import_it_reaches() {
    let root = repository(
        "bin-util",
        &[
            ("src/lib.rs", "pub mod fixture;\n"),
            ("src/fixture.rs", FIXTURE),
            (
                "src/bin/tool.rs",
                "use fixture::fixture::gamma;\n\nmod util;\n\nfn main() {\n    println!(\"{}\", util::u());\n}\n",
            ),
            (
                "src/bin/util.rs",
                "pub fn u() -> u32 {\n    super::gamma()\n}\n",
            ),
        ],
    );
    kept(&root, "src/bin/tool.rs", "gamma");
}

// A declared child whose file is nowhere in the graph cannot be read: the import is held.
#[test]
fn a_child_module_whose_file_is_not_in_the_graph_holds_the_import() {
    let (root, file) = rust_repository(
        "missing-child",
        "p",
        "use crate::fixture::gamma;\n\nmod missing;\n\npub fn p() -> u32 {\n    1\n}\n",
    );
    let answer = kept(&root, &file, "gamma");
    let reason = uncertain_reason(&answer, "gamma").expect("gamma is uncertain");
    assert!(reason.contains("not in the graph"), "{reason}");
}

// ---------------------------------------------------------------------------------------------
// Rust: paths spelled in strings
// ---------------------------------------------------------------------------------------------

// serde `with` and validator `custom(function = ...)` name a path a derive resolves through the
// import; removing it gave E0433 (failed to resolve `hex`). A `::` path in any string is held
// too. A prose string in an attribute is not a path and holds nothing.
#[test]
fn a_path_named_in_a_rust_attribute_string_keeps_its_import() {
    let (root, file) = rust_repository(
        "serde-with",
        "a7",
        "use crate::fixture::inner as hex;\n\n#[derive(serde::Serialize)]\npub struct S {\n    #[serde(with = \"hex\")]\n    pub v: u32,\n}\n",
    );
    kept(&root, &file, "hex");
    let (root, file) = rust_repository(
        "validator",
        "c1",
        "use crate::fixture::gamma;\n\n#[derive(Debug)]\npub struct Form {\n    #[validate(custom(function = \"gamma\"))]\n    pub name: String,\n}\n",
    );
    let answer = kept(&root, &file, "gamma");
    let reason = uncertain_reason(&answer, "gamma").expect("gamma is uncertain");
    assert!(reason.contains("string"), "{reason}");
    let (root, file) = rust_repository(
        "string-path",
        "c2",
        "use crate::fixture::inner;\n\npub const HANDLER: &str = \"inner::alpha\";\n",
    );
    kept(&root, &file, "inner");
    let (root, file) = rust_repository(
        "prose-attribute",
        "c3",
        "use crate::fixture::gamma;\n\n#[deprecated(note = \"use gamma instead\")]\npub fn old() -> u32 {\n    1\n}\n",
    );
    assert_eq!(removed(&organize(&root, &file)), vec!["gamma"]);
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert!(after.trim_start().starts_with("#[deprecated"), "{after:?}");
}

// ---------------------------------------------------------------------------------------------
// Python: imports kept for their side effects
// ---------------------------------------------------------------------------------------------

// `from . import signals` imports a submodule, which runs it. Removing it stopped the module
// from registering (CPython: REGISTERED True -> None).
#[test]
fn a_relative_submodule_import_kept_for_its_side_effects() {
    let root = repository(
        "py-side-effect",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/signals.py",
                "import builtins\n\nbuiltins.REGISTERED = True\n",
            ),
            (
                "pkg/apps.py",
                "def ready():\n    print(\"ready\")\n    from . import signals  # noqa: F401\n",
            ),
            ("pkg2/__init__.py", "from . import signals  # noqa: F401\n"),
            (
                "pkg2/signals.py",
                "import builtins\n\nbuiltins.REGISTERED2 = True\n",
            ),
        ],
    );
    kept(&root, "pkg/apps.py", "signals");
    kept(&root, "pkg2/__init__.py", "signals");
}

// An absolute import of a package's submodule is held the same way; `# noqa` (bare or with
// F401) keeps any import; `# noqa: E501` is about line length and keeps nothing.
#[test]
fn a_submodule_import_and_a_noqa_comment_hold_the_import() {
    let root = repository(
        "py-submodule",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/signals.py", "X = 1\n"),
            ("app/main.py", "from pkg import signals\n\nprint(1)\n"),
            (
                "app/noqa.py",
                "from os import sep  # noqa\nfrom os import getcwd  # noqa: F401, E501\nfrom os import linesep  # noqa: E501\n\nprint(1)\n",
            ),
        ],
    );
    let answer = kept(&root, "app/main.py", "signals");
    let reason = uncertain_reason(&answer, "signals").expect("signals is uncertain");
    assert!(reason.contains("submodule"), "{reason}");
    let answer = organize(&root, "app/noqa.py");
    assert_eq!(removed(&answer), vec!["linesep"], "{answer:?}");
    for name in ["sep", "getcwd"] {
        let reason = uncertain_reason(&answer, name).expect("held by noqa");
        assert!(reason.contains("noqa"), "{reason}");
    }
}

// A function in another file that merely shares this module's name does not make that file an
// importer of it, so `sep` goes.
#[test]
fn an_unrelated_word_matching_the_module_stem_does_not_hold_a_python_import() {
    let root = repository(
        "py-stem",
        &[
            (
                "pkg/f.py",
                "from os import sep, getcwd\n\nprint(getcwd())\n",
            ),
            (
                "pkg/b.py",
                "from os import sep\n\n\ndef f():\n    return sep\n",
            ),
            (
                "pkg/c.py",
                "from pkg import (\n    f as g,\n)\n\nprint(g)\n",
            ),
        ],
    );
    assert_eq!(removed(&organize(&root, "pkg/f.py")), vec!["sep"]);
    // An aliased import of the module in a parenthesised list does make an importer.
    fs::write(
        root.join("pkg/c.py"),
        "from pkg import (\n    f as g,\n)\n\nprint(g.sep)\n",
    )
    .expect("rewrite c.py");
    let answer = kept(&root, "pkg/f.py", "sep");
    let reason = uncertain_reason(&answer, "sep").expect("sep is uncertain");
    assert!(reason.contains("another module"), "{reason}");
}

// ---------------------------------------------------------------------------------------------
// Kotlin, JSX, C++ and Go: uses by syntax rather than by name
// ---------------------------------------------------------------------------------------------

// Kotlin calls operator conventions by syntax: `by` needs getValue / setValue in scope.
#[test]
fn kotlin_delegate_operator_imports_are_kept() {
    let root = repository(
        "kt-delegate",
        &[(
            "src/A.kt",
            "import androidx.compose.runtime.getValue\nimport androidx.compose.runtime.setValue\nimport androidx.compose.runtime.mutableStateOf\nimport a.b.component1\nimport a.b.Unused\n\nclass A {\n    var x by mutableStateOf(1)\n}\n",
        )],
    );
    let answer = organize(&root, "src/A.kt");
    assert_eq!(removed(&answer), vec!["Unused"], "{answer:?}");
    for name in ["getValue", "setValue", "component1"] {
        let reason = uncertain_reason(&answer, name).expect("operator is uncertain");
        assert!(reason.contains("operator"), "{reason}");
    }
}

// A classic JSX pragma compiles every element to a call of the factory it names.
#[test]
fn a_jsx_pragma_factory_import_is_kept() {
    let root = repository(
        "jsx-pragma",
        &[
            (
                "src/a.jsx",
                "/** @jsx jsx */\nimport { jsx } from '@emotion/react';\n\nexport const view = <div css={{ color: 'red' }} />;\n",
            ),
            (
                "src/b.jsx",
                "/** @jsx h */\n/** @jsxFrag Fragment */\nimport { h, Fragment, unused } from 'preact';\n\nexport const view = <><p /></>;\n",
            ),
        ],
    );
    kept(&root, "src/a.jsx", "jsx");
    let answer = organize(&root, "src/b.jsx");
    assert_eq!(removed(&answer), vec!["unused"], "{answer:?}");
}

// C++20 `using enum` brings the enumerators in; an operator using-declaration is used by
// operator syntax. Removing either fails g++ -std=c++20.
#[test]
fn cpp_using_enum_and_operator_declarations_are_kept() {
    let root = repository(
        "cpp-using",
        &[(
            "src/b.cpp",
            "#include \"color.h\"\n#include <iostream>\n#include <string>\nusing enum Color;\nusing std::operator<<;\nusing std::operator\"\"s;\nusing std::vector;\n\nint f() { auto t = \"a\"s; std::cout << t; return static_cast<int>(Red); }\n",
        )],
    );
    let answer = organize(&root, "src/b.cpp");
    assert_eq!(removed(&answer), vec!["vector"], "{answer:?}");
    assert!(uncertain_reason(&answer, "Color").is_some(), "{answer:?}");
    let operator = answer
        .get("uncertain")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry
                    .get("reason")
                    .and_then(Value::as_str)
                    .is_some_and(|reason| reason.contains("operator syntax"))
            })
        });
    assert!(operator, "{answer:?}");
}

// A Go package names itself in its package clause. `goutil` is `package util`, so `util.X`
// uses it (go vet: undefined: util after the removal). An external package whose clause cannot
// be read is held; a local package whose clause matches its path and is unused still goes.
#[test]
fn go_imports_are_judged_by_their_package_clause() {
    let root = repository(
        "go-package",
        &[
            (
                "main.go",
                "package main\n\nimport (\n\t\"fmt\"\n\t\"example.com/x/goutil\"\n\t\"example.com/x/mathx\"\n\t\"github.com/acme/strutil\"\n)\n\nfunc main() { fmt.Println(util.X) }\n",
            ),
            ("goutil/util.go", "package util\n\nconst X = 1\n"),
            (
                "mathx/m.go",
                "// Package mathx.\npackage mathx\n\nconst Y = 2\n",
            ),
        ],
    );
    let answer = kept(&root, "main.go", "goutil");
    assert_eq!(removed(&answer), vec!["mathx"], "{answer:?}");
    let reason = uncertain_reason(&answer, "strutil").expect("strutil is uncertain");
    assert!(reason.contains("package name"), "{reason}");
}

// ---------------------------------------------------------------------------------------------
// Honest reasons and a single lex
// ---------------------------------------------------------------------------------------------

// The summary must not contradict the entries: a use item kept only because it shares its line
// is provably unused, and a Python import refused by the syntax gate reads back fine.
#[test]
fn the_reasons_name_what_actually_happened() {
    let (root, file) = rust_repository(
        "shared-line",
        "l1",
        "use crate::fixture::gamma; use crate::fixture::inner::alpha;\n\npub fn l() -> u32 {\n    alpha()\n}\n",
    );
    let answer = organize(&root, &file);
    let reason = answer
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        !reason.contains("no binding is provably unused") && reason.contains("see skipped"),
        "gamma is provably unused and only its line kept it: {answer:?}"
    );
    let root = repository(
        "py-gate",
        &[(
            "pkg/a.py",
            "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from os import PathLike\n\n\ndef f(x) -> None:\n    return None\n",
        )],
    );
    let answer = organize(&root, "pkg/a.py");
    let reasons = strings(&answer, "skipped", "reason");
    assert!(
        !reasons.is_empty()
            && reasons
                .iter()
                .all(|reason| !reason.contains("did not read back") && reason.contains("syntax")),
        "the import reads back; the syntax gate refused the emptied block: {answer:?}"
    );
}

// Every binding used to re-lex the whole file: 374 KB with 150 imports took 170 s in debug.
// ~150 KB with 100 imports is lexed once now and takes a few seconds.
#[test]
fn the_scan_is_not_quadratic_in_imports_and_file_size() {
    let mut source = String::new();
    for index in 0..100 {
        writeln!(source, "use crate::fixture::inner::alpha as a{index};").expect("write");
    }
    for index in 0..1600 {
        let used = index % 50;
        write!(
            source,
            "pub fn f{index}(x: u32) -> u32 {{\n    let y = x + {index};\n    // comment {index}\n    y * 2 + a{used}()\n}}\n\n"
        )
        .expect("write");
    }
    let (root, file) = rust_repository("big", "c3", &source);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let started = Instant::now();
    let answer = RefactorSession::read_only()
        .call(engine.state(), "organize_imports", &json!({"file": file}))
        .expect("declared tool");
    let elapsed = started.elapsed();
    assert_eq!(removed(&answer).len(), 50, "{answer:?}");
    assert!(
        elapsed < Duration::from_secs(20),
        "{} bytes and 100 imports took {elapsed:?}",
        source.len()
    );
}
