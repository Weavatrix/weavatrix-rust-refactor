//! `organize_imports` on real files.
//!
//! The round trip matters more than the statuses here. Every deletion carries the exact bytes it
//! claims to remove, and the applier re-checks them, so an apply that succeeds and leaves valid
//! source is the proof that the ranges were right — a plan that merely looks plausible would be
//! rejected at preview.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-imports-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(
        root.join("package.json"),
        "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
    )
    .expect("manifest");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn organize(root: &std::path::Path, file: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "organize_imports", &json!({"file": file}))
        .expect("declared tool")
}

/// Plans, previews and applies, returning the file as it ends up on disk.
fn apply(root: &std::path::Path, file: &str) -> String {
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
    assert_eq!(
        status(&preview),
        "PREVIEW_OK",
        "the removed bytes did not match the file: {preview:?}"
    );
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

#[test]
fn a_missing_file_argument_is_invalid_args() {
    let root = repository("args", &[("src/a.js", "export const a = 1;\n")]);
    let engine = Weavatrix::open(&root).expect("opens");
    let answer = RefactorSession::read_only()
        .call(engine.state(), "organize_imports", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&answer), "INVALID_ARGS");
}

#[test]
fn a_file_outside_the_repository_is_source_unavailable() {
    let root = repository("missing", &[("src/a.js", "export const a = 1;\n")]);
    assert_eq!(
        status(&organize(&root, "src/nope.js")),
        "SOURCE_UNAVAILABLE"
    );
}

#[test]
fn a_file_without_imports_has_nothing_to_organize() {
    let root = repository("none", &[("src/a.js", "export const a = 1;\n")]);
    assert_eq!(status(&organize(&root, "src/a.js")), "NO_UNUSED_IMPORTS");
}

#[test]
fn bindings_that_are_used_are_left_alone() {
    let root = repository(
        "used",
        &[(
            "src/a.js",
            "import { one, two } from './lib.js';\n\nexport const sum = one(1) + two(2);\n",
        )],
    );
    let answer = organize(&root, "src/a.js");
    assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{answer:?}");
}

#[test]
fn a_name_that_appears_only_in_a_comment_is_still_unused() {
    let root = repository(
        "comment",
        &[(
            "src/a.js",
            "import { one, two } from './lib.js';\n\n// two is mentioned here only\nexport const x = one(1);\n",
        )],
    );
    let answer = organize(&root, "src/a.js");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let removed = answer
        .get("removed")
        .and_then(Value::as_array)
        .expect("removed");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].as_str(), Some("two"));
}

#[test]
fn a_name_that_appears_only_inside_a_string_is_still_unused() {
    let root = repository(
        "string",
        &[(
            "src/a.js",
            "import { one, two } from './lib.js';\n\nexport const label = 'two';\nexport const x = one(1);\n",
        )],
    );
    assert_eq!(status(&organize(&root, "src/a.js")), "PLANNED");
}

#[test]
fn a_default_import_is_reported_and_never_removed() {
    let root = repository(
        "default",
        &[(
            "src/a.jsx",
            "import React from 'react';\n\nexport const view = <div />;\n",
        )],
    );
    let answer = organize(&root, "src/a.jsx");
    let uncertain = answer
        .get("uncertain")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("binding").and_then(Value::as_str))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        uncertain.contains(&"React".to_owned()),
        "a default import has to be reported rather than judged: {answer:?}"
    );
    assert!(
        answer
            .get("removed")
            .and_then(Value::as_array)
            .is_none_or(|removed| !removed.iter().any(|name| name.as_str() == Some("React"))),
        "{answer:?}"
    );
}

#[test]
fn one_unused_binding_leaves_the_rest_of_the_import_intact() {
    let root = repository(
        "one",
        &[(
            "src/a.js",
            "import { one, two } from './lib.js';\n\nexport const x = one(1);\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert_eq!(
        after, "import { one } from './lib.js';\n\nexport const x = one(1);\n",
        "got {after:?}"
    );
}

#[test]
fn an_unused_first_binding_takes_its_own_comma() {
    let root = repository(
        "first",
        &[(
            "src/a.js",
            "import { one, two } from './lib.js';\n\nexport const x = two(1);\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert_eq!(
        after, "import { two } from './lib.js';\n\nexport const x = two(1);\n",
        "got {after:?}"
    );
}

#[test]
fn an_import_whose_every_binding_is_unused_is_removed_whole() {
    let root = repository(
        "whole",
        &[(
            "src/a.js",
            "import { one } from './lib.js';\nimport { keep } from './other.js';\n\nexport const x = keep(1);\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert_eq!(
        after, "import { keep } from './other.js';\n\nexport const x = keep(1);\n",
        "the whole statement and its line should be gone, got {after:?}"
    );
}

#[test]
fn a_statement_without_a_semicolon_still_takes_its_module_specifier() {
    let root = repository(
        "nosemi",
        &[(
            "src/a.js",
            "import { one } from './lib.js'\nimport { keep } from './other.js'\n\nexport const x = keep(1)\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert!(
        !after.contains("./lib.js"),
        "the specifier must go with the statement, got {after:?}"
    );
    assert!(
        after.starts_with("import { keep } from './other.js'"),
        "got {after:?}"
    );
}

#[test]
fn the_braces_go_but_the_default_beside_them_stays() {
    let root = repository(
        "beside",
        &[(
            "src/a.js",
            "import base, { unused } from './lib.js';\n\nexport const x = base(1);\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert_eq!(
        after, "import base from './lib.js';\n\nexport const x = base(1);\n",
        "got {after:?}"
    );
}

#[test]
fn an_alias_is_judged_by_the_local_name() {
    let root = repository(
        "alias",
        &[(
            "src/a.js",
            "import { original as local, other } from './lib.js';\n\nexport const x = local(1);\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert_eq!(
        after, "import { original as local } from './lib.js';\n\nexport const x = local(1);\n",
        "got {after:?}"
    );
}

#[test]
fn a_multi_line_import_keeps_the_bindings_it_still_needs() {
    let root = repository(
        "multiline",
        &[(
            "src/a.js",
            "import {\n  one,\n  two,\n  three,\n} from './lib.js';\n\nexport const x = one(1) + three(3);\n",
        )],
    );
    let after = apply(&root, "src/a.js");
    assert!(
        after.contains("one") && after.contains("three") && !after.contains("two"),
        "got {after:?}"
    );
}

#[test]
fn a_dynamic_import_expression_is_not_treated_as_a_statement() {
    let root = repository(
        "dynamic",
        &[(
            "src/a.js",
            "export async function load() {\n  return import('./lib.js');\n}\n",
        )],
    );
    assert_eq!(status(&organize(&root, "src/a.js")), "NO_UNUSED_IMPORTS");
}

#[test]
fn a_rust_trait_import_stays_and_is_not_a_plan() {
    let root = repository(
        "rust",
        &[(
            "src/main.rs",
            "use std::io::Write;\n\nfn main() {\n    let mut out = std::io::stdout();\n    out.write_all(b\"x\").unwrap();\n}\n",
        )],
    );
    let answer = organize(&root, "src/main.rs");
    assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let uncertain = answer
        .get("uncertain")
        .and_then(Value::as_array)
        .expect("uncertain");
    assert!(
        uncertain
            .iter()
            .any(|entry| entry.get("binding").and_then(Value::as_str) == Some("Write")),
        "{answer:?}"
    );
}

#[test]
fn an_unused_rust_snake_case_import_is_removed() {
    let root = repository(
        "rust-snake",
        &[(
            "src/main.rs",
            "use crate::util::helper;\nuse std::io::Write;\n\nfn main() {}\n",
        )],
    );
    let after = apply(&root, "src/main.rs");
    assert!(
        !after.contains("helper"),
        "the unused snake_case import should be gone, got {after:?}"
    );
    assert!(
        after.contains("use std::io::Write;"),
        "the trait import has to stay, got {after:?}"
    );
}

#[test]
fn a_public_rust_reexport_is_not_removed() {
    let root = repository(
        "rust-pub",
        &[(
            "src/lib.rs",
            "pub use crate::util::helper;\nfn unused() {}\n",
        )],
    );
    let answer = organize(&root, "src/lib.rs");
    assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn an_unused_python_from_import_is_removed_and_a_bare_import_stays() {
    let root = repository(
        "python",
        &[(
            "src/app.py",
            "from x import A\nimport os\nimport sys as path\n\ndef run():\n    return os\n",
        )],
    );
    let after = apply(&root, "src/app.py");
    assert!(
        !after.contains("import A") && !after.contains("from x"),
        "{after:?}"
    );
    assert!(after.contains("import os"), "{after:?}");
    assert!(!after.contains("path"), "{after:?}");
}

#[test]
fn a_bare_python_import_is_uncertain() {
    let root = repository("py-bare", &[("src/app.py", "import os\n")]);
    let answer = organize(&root, "src/app.py");
    assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn an_unused_go_import_is_removed_and_a_blank_import_stays_in_a_group() {
    let root = repository(
        "go-group",
        &[(
            "main.go",
            "package main\n\nimport (\n\t\"fmt\"\n\tx \"os\"\n\t_ \"embed\"\n\t\"strings\"\n)\n\nfunc main() { fmt.Println(strings.ToUpper(\"a\")) }\n",
        )],
    );
    let after = apply(&root, "main.go");
    assert_eq!(
        after,
        "package main\n\nimport (\n\t\"fmt\"\n\t_ \"embed\"\n\t\"strings\"\n)\n\nfunc main() { fmt.Println(strings.ToUpper(\"a\")) }\n",
        "an aliased spec goes with its alias, got {after:?}"
    );
}

#[test]
fn an_unused_go_import_is_removed_and_a_blank_import_stays() {
    let root = repository(
        "go",
        &[(
            "main.go",
            "package main\nimport \"fmt\"\nimport _ \"embed\"\nimport \"os\"\nfunc main() { fmt.Println(1) }\n",
        )],
    );
    let after = apply(&root, "main.go");
    assert!(after.contains("\"fmt\""), "{after:?}");
    assert!(after.contains("_ \"embed\""), "{after:?}");
    assert!(!after.contains("\"os\""), "{after:?}");
}

// -------------------------------------------------------------------------------------------
// Regression tests for the evaluation's organize_imports gaps.
// -------------------------------------------------------------------------------------------

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

/// The items the Rust fixtures import, as in the evaluation's `oi_fixture.rs`.
const FIXTURE: &str = "pub mod inner {\n    pub fn alpha() -> u32 {\n        1\n    }\n\n    pub fn beta() -> u32 {\n        2\n    }\n\n    pub fn delta() -> u32 {\n        4\n    }\n}\n\npub fn gamma() -> u32 {\n    3\n}\n";

const COORDINATES: &str = "#[derive(Debug)]\npub struct PositionError;\n\npub fn utf16_offset() -> u32 {\n    0\n}\n\npub fn utf16_line_length() -> u32 {\n    0\n}\n\npub fn slice_between() -> u32 {\n    0\n}\n\npub const VERSION: &str = \"1\";\n";

/// A Rust crate holding the fixture modules plus `files`; `lib` lists the extra modules.
fn rust_repository(name: &str, lib: &str, files: &[(&str, &str)]) -> PathBuf {
    let lib = format!("pub mod coordinates;\npub mod fixture;\n{lib}");
    let mut all: Vec<(&str, &str)> = vec![
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", lib.as_str()),
        ("src/fixture.rs", FIXTURE),
        ("src/coordinates.rs", COORDINATES),
    ];
    all.extend_from_slice(files);
    repository(name, &all)
}

/// Panics unless `text` parses as a Rust file.
fn parses_as_rust(text: &str) {
    if let Err(error) = syn::parse_file(text) {
        panic!("the rewritten file does not parse: {error}\n{text}");
    }
}

fn names(answer: &Value, key: &str) -> Vec<String> {
    answer
        .get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    entry
                        .as_str()
                        .or_else(|| entry.get("binding").and_then(Value::as_str))
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn uncertain_reason(answer: &Value, binding: &str) -> Option<String> {
    answer
        .get("uncertain")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("binding").and_then(Value::as_str) == Some(binding))
        .and_then(|entry| entry.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
}

#[test]
fn gap_an_unused_alias_first_in_a_rust_group_leaves_the_other_binding_intact() {
    let root = rust_repository(
        "gap-oi-b",
        "pub mod oi_b;\n",
        &[(
            "src/oi_b.rs",
            "//! R2b.\nuse crate::fixture::inner::{alpha as first, beta};\n\npub fn b_value() -> u32 {\n    beta()\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_b.rs");
    parses_as_rust(&after);
    assert_eq!(
        after,
        "//! R2b.\nuse crate::fixture::inner::beta;\n\npub fn b_value() -> u32 {\n    beta()\n}\n",
        "beta must keep calling beta, got {after:?}"
    );
}

#[test]
fn gap_an_unused_rust_group_member_with_its_own_path_prefix_is_removed_cleanly() {
    let root = rust_repository(
        "gap-oi-a",
        "pub mod oi_a;\n",
        &[(
            "src/oi_a.rs",
            "use crate::{coordinates::utf16_line_length, fixture::gamma};\n\npub fn a_value() -> u32 {\n    gamma()\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_a.rs");
    parses_as_rust(&after);
    assert_eq!(
        after, "use crate::fixture::gamma;\n\npub fn a_value() -> u32 {\n    gamma()\n}\n",
        "got {after:?}"
    );
}

#[test]
fn gap_an_unused_nested_group_is_removed_with_its_path() {
    let root = rust_repository(
        "gap-oi-e",
        "pub mod oi_e;\n",
        &[(
            "src/oi_e.rs",
            "use crate::fixture::{gamma as g3, inner::{delta}};\n\npub fn e_value() -> u32 {\n    g3()\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_e.rs");
    parses_as_rust(&after);
    assert_eq!(
        after, "use crate::fixture::gamma as g3;\n\npub fn e_value() -> u32 {\n    g3()\n}\n",
        "got {after:?}"
    );
}

#[test]
fn gap_a_rustfmt_multi_line_group_keeps_a_valid_tree() {
    let root = rust_repository(
        "gap-oi-m",
        "pub mod oi_m;\n",
        &[(
            "src/oi_m.rs",
            "use crate::fixture::{\n    gamma,\n    inner::{alpha, beta},\n};\n\npub fn m_value() -> u32 {\n    alpha()\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_m.rs");
    parses_as_rust(&after);
    assert_eq!(
        after, "use crate::fixture::inner::alpha;\n\npub fn m_value() -> u32 {\n    alpha()\n}\n",
        "got {after:?}"
    );
}

#[test]
fn gap_a_multi_line_group_with_a_comment_keeps_its_braces_and_comment() {
    let root = rust_repository(
        "gap-oi-comment",
        "pub mod oi_k;\n",
        &[(
            "src/oi_k.rs",
            "use crate::fixture::{\n    // the one we call\n    gamma,\n    inner::alpha,\n};\n\npub fn k_value() -> u32 {\n    gamma()\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_k.rs");
    parses_as_rust(&after);
    assert!(
        after.contains("// the one we call") && !after.contains("alpha"),
        "got {after:?}"
    );
}

#[test]
fn gap_self_glob_and_pub_use_keep_a_valid_tree() {
    let root = rust_repository(
        "gap-oi-self",
        "pub mod oi_s;\n",
        &[(
            "src/oi_s.rs",
            "use std::io::{self, Read};\nuse crate::fixture::{inner::*, gamma};\npub use crate::coordinates::slice_between;\npub(crate) use crate::coordinates::utf16_offset;\nuse crate::coordinates::VERSION;\n\npub fn s_value() -> u32 {\n    alpha()\n}\n",
        )],
    );
    let planned = organize(&root, "src/oi_s.rs");
    let removed = names(&planned, "removed");
    for expected in ["io", "gamma", "VERSION"] {
        assert!(
            removed.contains(&expected.to_owned()),
            "{expected} is unused and provable: {planned:?}"
        );
    }
    for kept in ["slice_between", "utf16_offset", "Read"] {
        assert!(
            !removed.contains(&kept.to_owned()),
            "{kept} cannot be proven unused: {planned:?}"
        );
    }
    let after = apply(&root, "src/oi_s.rs");
    parses_as_rust(&after);
    assert_eq!(
        after,
        "use std::io::Read;\nuse crate::fixture::inner::*;\npub use crate::coordinates::slice_between;\npub(crate) use crate::coordinates::utf16_offset;\n\npub fn s_value() -> u32 {\n    alpha()\n}\n",
        "got {after:?}"
    );
}

#[test]
fn gap_a_private_import_a_child_module_reaches_through_super_is_not_removed() {
    let root = rust_repository(
        "gap-oi-p",
        "pub mod oi_p;\n",
        &[
            (
                "src/oi_p/mod.rs",
                "//! R4p.\nuse crate::fixture::gamma;\n\nmod kid;\n\npub fn p_value() -> u32 {\n    kid::k()\n}\n",
            ),
            (
                "src/oi_p/kid.rs",
                "use super::*;\n\npub fn k() -> u32 {\n    gamma()\n}\n",
            ),
        ],
    );
    let answer = organize(&root, "src/oi_p/mod.rs");
    assert!(
        !names(&answer, "removed").contains(&"gamma".to_owned()),
        "kid.rs uses gamma through `use super::*`: {answer:?}"
    );
    let reason = uncertain_reason(&answer, "gamma").expect("gamma is reported as uncertain");
    assert!(reason.contains("child module"), "{reason}");
}

#[test]
fn gap_imports_used_only_inside_interpolations_are_kept() {
    let root = repository(
        "gap-interp",
        &[
            (
                "scripts/oi_js2.mjs",
                "import { join, basename } from 'node:path'\nimport { sep } from 'node:path'\n\nexport const a = `${join('x', 'y')}`\nexport const b = `prefix-${`nested-${basename('/a/b')}`}`\n// sep appears only in this comment\n",
            ),
            (
                "scripts/oi_py2.py",
                "\"\"\"R5.\"\"\"\nfrom os import getcwd, sep\nfrom os.path import join\n\nMSG = f\"cwd={getcwd()}\"\nprint(MSG)\n# join appears only in this comment\n",
            ),
            (
                "scripts/oi_all.py",
                "from os import getpid, getppid\n\n__all__ = [\"getpid\"]\n",
            ),
        ],
    );
    let js = apply(&root, "scripts/oi_js2.mjs");
    assert_eq!(
        js,
        "import { join, basename } from 'node:path'\n\nexport const a = `${join('x', 'y')}`\nexport const b = `prefix-${`nested-${basename('/a/b')}`}`\n// sep appears only in this comment\n",
        "got {js:?}"
    );
    let py = apply(&root, "scripts/oi_py2.py");
    assert_eq!(
        py,
        "\"\"\"R5.\"\"\"\nfrom os import getcwd\n\nMSG = f\"cwd={getcwd()}\"\nprint(MSG)\n# join appears only in this comment\n",
        "got {py:?}"
    );
    let exported = organize(&root, "scripts/oi_all.py");
    let removed = names(&exported, "removed");
    assert!(
        !removed.contains(&"getpid".to_owned()),
        "getpid is exported through __all__: {exported:?}"
    );
    assert!(removed.contains(&"getppid".to_owned()), "{exported:?}");
}

#[test]
fn gap_rust_imports_used_in_a_format_capture_a_macro_or_a_doc_link_are_kept() {
    let root = rust_repository(
        "gap-oi-macro",
        "pub mod oi_x;\n",
        &[(
            "src/oi_x.rs",
            "use crate::coordinates::VERSION;\nuse crate::fixture::gamma;\nuse crate::coordinates::slice_between;\nuse crate::coordinates::utf16_offset;\n\n/// Same result as [`slice_between`].\npub fn x_value() -> String {\n    assert!(gamma() > 0);\n    format!(\"{VERSION}\")\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_x.rs");
    parses_as_rust(&after);
    for kept in [
        "use crate::coordinates::VERSION;",
        "use crate::fixture::gamma;",
        "use crate::coordinates::slice_between;",
    ] {
        assert!(after.contains(kept), "{kept} is used: {after:?}");
    }
    assert!(!after.contains("utf16_offset"), "{after:?}");
}

#[test]
fn gap_a_python_from_import_never_swallows_the_next_statement() {
    for (name, source) in [
        ("lf", "from os import getcwd\n\n\nCWD = getcwd()\n"),
        (
            "crlf",
            "from os import getcwd\r\n\r\n\r\nCWD = getcwd()\r\n",
        ),
        (
            "vp4",
            "import os\nfrom os import getcwd\n\nlogger = None\n\n\ndef main():\n    return getcwd()\n",
        ),
    ] {
        let root = repository(&format!("gap-py-top-{name}"), &[("scripts/top.py", source)]);
        let answer = organize(&root, "scripts/top.py");
        assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{name}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{name}: {answer:?}");
    }
    let root = repository(
        "gap-py-vp3",
        &[(
            "scripts/vp3.py",
            "from os import sep, getcwd\n\nVALUE = 1\nprint(getcwd())\n",
        )],
    );
    let after = apply(&root, "scripts/vp3.py");
    assert_eq!(
        after, "from os import getcwd\n\nVALUE = 1\nprint(getcwd())\n",
        "got {after:?}"
    );
}

#[test]
fn gap_a_rust_precise_capturing_bound_does_not_hang_the_scan() {
    let root = rust_repository(
        "gap-oi-hang",
        "pub mod oi_hang;\n",
        &[(
            "src/oi_hang.rs",
            "use crate::coordinates::utf16_line_length;\n\npub fn captures<'a>(text: &'a str) -> impl Iterator<Item = char> + use<'a> {\n    let chars = text.chars();\n    chars\n}\n",
        )],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let answer = RefactorSession::read_only()
            .call(
                &state,
                "organize_imports",
                &json!({"file": "src/oi_hang.rs"}),
            )
            .expect("declared tool");
        let _ = sender.send((answer, started.elapsed()));
    });
    let (answer, elapsed) = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("organize_imports must terminate on `use<'a>`");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "took {elapsed:?}"
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(names(&answer, "removed"), vec!["utf16_line_length"]);
}

#[test]
fn gap_a_cfg_gated_use_is_removed_with_its_attribute() {
    let root = rust_repository(
        "gap-oi-c",
        "pub mod oi_c;\n",
        &[(
            "src/oi_c.rs",
            "//! R2c.\n#[cfg(test)]\nuse crate::coordinates::slice_between;\n\npub fn c_value() -> u32 {\n    7\n}\n\npub fn c_twice() -> u32 {\n    c_value() * 2\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_c.rs");
    parses_as_rust(&after);
    assert!(
        !after.contains("#[cfg(test)]"),
        "the attribute must go with its item, got {after:?}"
    );
    assert!(after.contains("pub fn c_value"), "{after:?}");
}

#[test]
fn gap_a_snake_case_binding_beside_a_camel_case_one_is_still_judged() {
    let root = rust_repository(
        "gap-oi-h",
        "pub mod oi_h;\n",
        &[(
            "src/oi_h.rs",
            "use crate::coordinates::{utf16_offset, PositionError};\n\npub fn h_value() -> u32 {\n    10\n}\n",
        )],
    );
    let planned = organize(&root, "src/oi_h.rs");
    assert_eq!(
        names(&planned, "removed"),
        vec!["utf16_offset"],
        "{planned:?}"
    );
    assert!(
        uncertain_reason(&planned, "PositionError").is_some(),
        "{planned:?}"
    );
    let after = apply(&root, "src/oi_h.rs");
    parses_as_rust(&after);
    assert_eq!(
        after, "use crate::coordinates::PositionError;\n\npub fn h_value() -> u32 {\n    10\n}\n",
        "got {after:?}"
    );
}

#[test]
fn gap_a_test_module_import_of_a_parent_item_is_judged_in_its_own_scope() {
    let root = rust_repository(
        "gap-oi-tests",
        "pub mod oi_t;\n",
        &[(
            "src/oi_t.rs",
            "fn byte_offset() -> u32 {\n    1\n}\n\npub fn caller() -> u32 {\n    byte_offset()\n}\n\n#[cfg(test)]\nmod tests {\n    use super::caller;\n    use super::byte_offset;\n\n    #[test]\n    fn calls() {\n        assert_eq!(caller(), 1);\n    }\n}\n",
        )],
    );
    let planned = organize(&root, "src/oi_t.rs");
    assert_eq!(
        names(&planned, "removed"),
        vec!["byte_offset"],
        "{planned:?}"
    );
    let after = apply(&root, "src/oi_t.rs");
    parses_as_rust(&after);
    assert!(after.contains("    use super::caller;\n\n"), "{after:?}");
    assert!(!after.contains("use super::byte_offset"), "{after:?}");
}

#[test]
fn gap_reasons_are_accurate_and_used_camel_case_imports_are_not_reported() {
    let root = rust_repository(
        "gap-oi-reasons",
        "pub mod oi_r;\n",
        &[(
            "src/oi_r.rs",
            "use std::collections::BTreeMap;\n\npub fn r_value() -> usize {\n    use crate::coordinates::slice_between;\n    let map: BTreeMap<u32, u32> = BTreeMap::new();\n    map.len()\n}\n",
        )],
    );
    let planned = organize(&root, "src/oi_r.rs");
    assert_eq!(
        names(&planned, "removed"),
        vec!["slice_between"],
        "{planned:?}"
    );
    assert!(
        names(&planned, "uncertain").is_empty(),
        "a used import is not uncertain: {planned:?}"
    );
    let after = apply(&root, "src/oi_r.rs");
    parses_as_rust(&after);
}

#[test]
fn gap_one_unprovable_python_statement_does_not_block_the_correct_removals() {
    let root = repository(
        "gap-py-mixed",
        &[(
            "scripts/oi_py.py",
            "\"\"\"R4 Python fixture: from-imports, aliases, bare imports, parenthesised lists.\"\"\"\nfrom os import path, sep as separator, getcwd\nimport json\nimport sys as system\nfrom typing import (\n    Any,\n    Optional,\n)\nfrom collections import OrderedDict  # trailing comment\nfrom os import getpid\n\n__all__ = [\"getpid\", \"main\"]\n\n\ndef main():\n    return getcwd(), Optional\n",
        )],
    );
    let after = apply(&root, "scripts/oi_py.py");
    assert_eq!(
        after,
        "\"\"\"R4 Python fixture: from-imports, aliases, bare imports, parenthesised lists.\"\"\"\nfrom os import getcwd\nimport json\nfrom typing import (\n    Optional,\n)\nfrom os import getpid\n\n__all__ = [\"getpid\", \"main\"]\n\n\ndef main():\n    return getcwd(), Optional\n",
        "got {after:?}"
    );
}

#[test]
fn gap_an_anonymous_trait_import_is_never_removed() {
    let root = rust_repository(
        "gap-oi-anon",
        "pub mod vf_t;\n",
        &[(
            "src/vf_t.rs",
            "use std::fmt::Write as _;\nuse crate::coordinates::utf16_line_length;\n\npub fn t_value() -> String {\n    let mut out = String::new();\n    write!(out, \"{}\", 1).ok();\n    out\n}\n",
        )],
    );
    let planned = organize(&root, "src/vf_t.rs");
    assert_eq!(
        names(&planned, "removed"),
        vec!["utf16_line_length"],
        "{planned:?}"
    );
    let after = apply(&root, "src/vf_t.rs");
    parses_as_rust(&after);
    assert!(
        after.starts_with("use std::fmt::Write as _;\n"),
        "{after:?}"
    );
}

#[test]
fn gap_a_python_future_import_is_never_removed() {
    let root = repository(
        "gap-py-future",
        &[(
            "scripts/vf_future.py",
            "from __future__ import annotations\n\nfrom os import sep\n\n\nclass Node:\n    def child(self) -> Node:\n        return self\n",
        )],
    );
    let after = apply(&root, "scripts/vf_future.py");
    assert_eq!(
        after,
        "from __future__ import annotations\n\n\n\nclass Node:\n    def child(self) -> Node:\n        return self\n",
        "got {after:?}"
    );
}

#[test]
fn a_python_import_inside_a_raise_from_or_yield_from_is_not_misread() {
    let root = repository(
        "py-raise-from",
        &[(
            "scripts/raise.py",
            "from os import getcwd\n\n\ndef f(err):\n    raise ValueError(getcwd()) from err\nimport json\n",
        )],
    );
    let answer = organize(&root, "scripts/raise.py");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_csharp_using_statement_is_not_an_import() {
    let root = repository(
        "cs-using",
        &[(
            "src/App.cs",
            "using System.Text;\nusing Alias = System.Text.StringBuilder;\n\nclass App {\n    void Run() {\n        using (var stream = Open()) { stream.Read(); }\n    }\n}\n",
        )],
    );
    let answer = organize(&root, "src/App.cs");
    let removed = names(&answer, "removed");
    assert_eq!(removed, vec!["Alias"], "{answer:?}");
    let after = apply(&root, "src/App.cs");
    assert!(
        after.contains("using (var stream = Open()) { stream.Read(); }"),
        "{after:?}"
    );
    assert!(
        after.starts_with("using System.Text;\n\nclass App"),
        "{after:?}"
    );
}

fn skipped(answer: &Value) -> Vec<String> {
    answer
        .get("skipped")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("reason").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn an_empty_rust_item_goes_with_its_doc_comment_and_a_relative_root_keeps_its_import() {
    let root = rust_repository(
        "rust-docs-roots",
        "pub mod oi_d;\n",
        &[(
            "src/oi_d.rs",
            "//! Module.\n/// Why these are imported.\nuse crate::fixture::{gamma, inner::alpha};\nuse std::fmt;\nuse std::fmt::Display;\nuse std::io;\nuse io::Read;\n\npub fn d(value: &dyn Display, input: &mut dyn Read) -> usize {\n    let _ = input;\n    value.to_string().len()\n}\n",
        )],
    );
    let planned = organize(&root, "src/oi_d.rs");
    let mut removed = names(&planned, "removed");
    removed.sort();
    assert_eq!(
        removed,
        vec!["alpha", "fmt", "gamma"],
        "`io` roots `use io::Read`; `fmt` in `std::fmt::Display` does not: {planned:?}"
    );
    let after = apply(&root, "src/oi_d.rs");
    parses_as_rust(&after);
    assert!(
        after.starts_with("//! Module.\nuse std::fmt::Display;\nuse std::io;\nuse io::Read;\n"),
        "{after:?}"
    );
}

#[test]
fn rust_self_aliases_and_anonymous_members_keep_a_valid_group() {
    let root = rust_repository(
        "rust-self-alias",
        "pub mod oi_v;\n",
        &[(
            "src/oi_v.rs",
            "use std::io::{self as stdio, Write as _};\nuse std::{fmt, fmt::Write};\n\npub fn v(out: &mut String) {\n    let _ = write!(out, \"x\");\n}\n",
        )],
    );
    let after = apply(&root, "src/oi_v.rs");
    parses_as_rust(&after);
    assert!(
        after.starts_with("use std::io::Write as _;\nuse std::fmt::Write;\n"),
        "{after:?}"
    );
}

#[test]
fn a_rust_use_that_shares_its_line_is_skipped_not_cut() {
    let root = rust_repository(
        "rust-shared-line",
        "pub mod oi_l;\n",
        &[(
            "src/oi_l.rs",
            "use crate::fixture::gamma; use crate::fixture::inner::beta;\n\npub fn l() -> u32 {\n    beta()\n}\n",
        )],
    );
    let answer = organize(&root, "src/oi_l.rs");
    assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert!(
        skipped(&answer)
            .iter()
            .any(|reason| reason.contains("shares its line")),
        "{answer:?}"
    );
}

#[test]
fn a_rust_file_that_does_not_parse_is_blocked() {
    let root = rust_repository(
        "rust-broken",
        "pub mod oi_z;\n",
        &[("src/oi_z.rs", "use crate::fixture::gamma;\n\nfn f( {\n")],
    );
    let answer = organize(&root, "src/oi_z.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_test_module_import_a_file_macro_can_need_stays_uncertain() {
    let root = rust_repository(
        "rust-macro-scope",
        "pub mod oi_mc;\n",
        &[(
            "src/oi_mc.rs",
            "macro_rules! call {\n    () => {\n        helper()\n    };\n}\n\nfn helper() -> u32 {\n    1\n}\n\npub fn top() -> u32 {\n    helper()\n}\n\n#[cfg(test)]\nmod tests {\n    use super::helper;\n\n    #[test]\n    fn t() {\n        assert_eq!(call!(), 1);\n    }\n}\n",
        )],
    );
    let answer = organize(&root, "src/oi_mc.rs");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let reason = uncertain_reason(&answer, "helper").expect("helper is uncertain");
    assert!(reason.contains("macro_rules"), "{reason}");
}

#[test]
fn a_child_module_placed_with_a_path_attribute_is_read() {
    let root = rust_repository(
        "rust-path-child",
        "pub mod oi_q;\n",
        &[
            (
                "src/oi_q.rs",
                "use crate::fixture::gamma;\n\n#[path = \"elsewhere/kid.rs\"]\nmod kid;\n\npub fn q() -> u32 {\n    kid::k()\n}\n",
            ),
            (
                "src/oi_q/elsewhere/kid.rs",
                "pub fn k() -> u32 {\n    super::gamma()\n}\n",
            ),
        ],
    );
    let answer = organize(&root, "src/oi_q.rs");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert!(uncertain_reason(&answer, "gamma").is_some(), "{answer:?}");
}

#[test]
fn python_statements_that_share_a_line_or_fill_a_block_are_left_in_place() {
    let root = repository(
        "py-shapes",
        &[
            ("scripts/semi.py", "from os import sep; X = 1\n"),
            (
                "scripts/block.py",
                "try:\n    from os import sep\nexcept ImportError:\n    pass\n",
            ),
        ],
    );
    for file in ["scripts/semi.py", "scripts/block.py"] {
        let answer = organize(&root, file);
        assert!(answer.get("plan").is_none(), "{file}: {answer:?}");
        assert!(!skipped(&answer).is_empty(), "{file}: {answer:?}");
    }
}

#[test]
fn python_continuations_relative_imports_and_other_modules_are_read() {
    let root = repository(
        "py-more",
        &[
            (
                "pkg/cont.py",
                "from os import sep, \\\n    getcwd\nfrom . import sibling, other\n\nprint(getcwd(), other)\n",
            ),
            (
                "pkg/lib_mod.py",
                "from os import sep, getcwd\n\nprint(getcwd())\n",
            ),
            ("pkg/user.py", "from lib_mod import sep\n\nprint(sep)\n"),
        ],
    );
    // `from . import sibling` can import a submodule, which runs it: it is held, not removed.
    let planned = organize(&root, "pkg/cont.py");
    let reason = uncertain_reason(&planned, "sibling").expect("sibling is uncertain");
    assert!(reason.contains("submodule"), "{reason}");
    let after = apply(&root, "pkg/cont.py");
    assert_eq!(
        after, "from os import getcwd\nfrom . import sibling, other\n\nprint(getcwd(), other)\n",
        "got {after:?}"
    );
    let answer = organize(&root, "pkg/lib_mod.py");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let reason = uncertain_reason(&answer, "sep").expect("sep is uncertain");
    assert!(reason.contains("another module"), "{reason}");
}

#[test]
fn javascript_string_names_type_imports_and_jsdoc_links_are_read() {
    let root = repository(
        "js-more",
        &[
            (
                "src/a.js",
                "import { \"a-b\" as ab, cd } from './x.js';\nimport { Linked, unused } from './y.js';\n\n/** Uses {@link Linked}. */\nexport const y = cd;\n",
            ),
            (
                "src/t.ts",
                "import type { A, B } from './t2';\nimport fs = require('fs');\n\nexport let a: A;\n",
            ),
        ],
    );
    let after = apply(&root, "src/a.js");
    assert_eq!(
        after,
        "import { cd } from './x.js';\nimport { Linked } from './y.js';\n\n/** Uses {@link Linked}. */\nexport const y = cd;\n",
        "got {after:?}"
    );
    let planned = organize(&root, "src/t.ts");
    assert_eq!(names(&planned, "removed"), vec!["B"], "{planned:?}");
    assert!(
        skipped(&planned)
            .iter()
            .any(|reason| reason.contains("not in a shape")),
        "import-equals is reported as unread: {planned:?}"
    );
    let after = apply(&root, "src/t.ts");
    assert!(
        after.starts_with("import type { A } from './t2';\n"),
        "{after:?}"
    );
}

#[test]
fn java_kotlin_and_cpp_imports_are_judged_by_their_names() {
    let root = repository(
        "jvm-cpp",
        &[
            (
                "src/A.java",
                "import java.util.List;\nimport java.util.Map;\n\nclass A { List<String> x; }\n",
            ),
            (
                "src/B.kt",
                "import a.b.C\nimport a.b.D\n\nfun f(): C = TODO()\n",
            ),
            (
                "src/c.hpp",
                "#include <string>\nusing std::string;\nusing std::vector;\n\nstring name();\n",
            ),
        ],
    );
    assert_eq!(
        apply(&root, "src/A.java"),
        "import java.util.List;\n\nclass A { List<String> x; }\n"
    );
    assert_eq!(
        apply(&root, "src/B.kt"),
        "import a.b.C\n\nfun f(): C = TODO()\n"
    );
    let header = organize(&root, "src/c.hpp");
    assert!(header.get("plan").is_none(), "{header:?}");
    assert!(
        uncertain_reason(&header, "vector").is_some_and(|reason| reason.contains("header")),
        "{header:?}"
    );
}
