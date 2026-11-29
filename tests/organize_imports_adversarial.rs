//! Adversarial checks of `organize_imports` beyond the evaluation's own repros.
//!
//! Each case is a near variant of a fixed gap — CRLF, a byte-order mark, nested groups, newer
//! Rust syntax, format-spec captures, Python continuations, regex literals, truncated input —
//! written independently of the repair's tests. Every applied Rust result is parsed again.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const FIXTURE: &str = "pub mod inner {\n    pub fn alpha() -> u32 {\n        1\n    }\n\n    pub fn beta() -> u32 {\n        2\n    }\n}\n\npub fn gamma() -> u32 {\n    3\n}\n\npub const WIDTH: usize = 4;\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-oi-adv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
    )
    .expect("package");
    root
}

/// A crate with `src/fixture.rs` and one more module `name` holding `source`.
fn rust_repository(label: &str, name: &str, source: &str) -> (PathBuf, String) {
    let lib = format!("pub mod fixture;\npub mod {name};\n");
    let file = format!("src/{name}.rs");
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

fn uncertain(answer: &Value) -> Vec<String> {
    strings(answer, "uncertain", "binding")
}

fn skipped(answer: &Value) -> Vec<String> {
    strings(answer, "skipped", "reason")
}

fn no_lone_line_feed(text: &str) -> bool {
    text.match_indices('\n')
        .all(|(index, _)| index > 0 && text.as_bytes()[index - 1] == b'\r')
}

#[test]
fn a_crlf_rustfmt_group_is_cut_to_one_path_and_keeps_its_line_endings() {
    let (root, file) = rust_repository(
        "crlf-group",
        "b1",
        "use crate::fixture::{\r\n    gamma,\r\n    inner::{alpha, beta},\r\n};\r\n\r\npub fn f() -> u32 {\r\n    beta()\r\n}\r\n",
    );
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert_eq!(
        after,
        "use crate::fixture::inner::beta;\r\n\r\npub fn f() -> u32 {\r\n    beta()\r\n}\r\n"
    );
    assert!(no_lone_line_feed(&after), "{after:?}");
}

#[test]
fn a_byte_order_mark_and_non_ascii_text_keep_every_offset() {
    let source = "\u{feff}//! Модуль — проверка 🚀.\nuse crate::fixture::{gamma, inner::alpha};\n\n/// Ünïcödé 🚀 docs.\npub fn f() -> u32 {\n    let _s = \"🚀🚀\";\n    alpha()\n}\n\nmod t {\n    // 🚀 comment\n    use crate::fixture::inner::beta;\n    pub fn g() -> &'static str { \"ß\" }\n}\n";
    let (root, file) = rust_repository("bom", "b2", source);
    let after = apply(&root, &file);
    parses_as_rust(after.trim_start_matches('\u{feff}'));
    assert_eq!(
        after,
        "\u{feff}//! Модуль — проверка 🚀.\nuse crate::fixture::inner::alpha;\n\n/// Ünïcödé 🚀 docs.\npub fn f() -> u32 {\n    let _s = \"🚀🚀\";\n    alpha()\n}\n\nmod t {\n    // 🚀 comment\n    pub fn g() -> &'static str { \"ß\" }\n}\n"
    );
}

#[test]
fn a_nested_self_group_with_a_trailing_comma_stays_a_valid_tree() {
    let (root, file) = rust_repository(
        "nested-self",
        "b3",
        "use crate::fixture::{inner::{self, alpha}, gamma,};\n\npub fn f() -> u32 {\n    inner::beta()\n}\n",
    );
    let planned = organize(&root, &file);
    let mut gone = removed(&planned);
    gone.sort();
    assert_eq!(gone, vec!["alpha", "gamma"], "{planned:?}");
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert!(
        after.starts_with("use crate::fixture::inner::{self};\n"),
        "{after:?}"
    );
}

#[test]
fn attributes_stay_on_a_partial_rewrite_and_go_with_a_whole_item_on_its_line() {
    let (root, file) = rust_repository(
        "attr-partial",
        "b4",
        "/// Docs.\n#[cfg(not(test))]\n#[allow(unused_imports)]\nuse crate::fixture::{gamma, inner::alpha};\n\npub fn f() -> u32 {\n    gamma()\n}\n",
    );
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert!(
        after.starts_with(
            "/// Docs.\n#[cfg(not(test))]\n#[allow(unused_imports)]\nuse crate::fixture::gamma;\n"
        ),
        "{after:?}"
    );
    let (root, file) = rust_repository(
        "attr-same-line",
        "b5",
        "#[cfg(not(test))] use crate::fixture::gamma;\n\npub fn f() -> u32 {\n    1\n}\n",
    );
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert_eq!(after, "\npub fn f() -> u32 {\n    1\n}\n");
}

#[test]
fn rust_2024_syntax_is_read_promptly() {
    let source = "use crate::fixture::gamma;\n\npub trait T {\n    fn it(&self) -> impl Iterator<Item = u8> + use<Self>;\n}\n\npub fn caps<'a, T: Clone>(x: &'a T) -> impl Sized + use<'a, T> {\n    let y = x;\n    y\n}\n\npub fn none() -> impl Sized + use<> {\n    let z = 1;\n    z\n}\n\npub fn f(a: Option<u32>, b: Option<u32>) -> u32 {\n    if let Some(x) = a && let Some(y) = b {\n        return x + y;\n    }\n    let c = async || 1;\n    drop(c);\n    0\n}\n\nunsafe extern \"C\" {\n    pub safe fn abs(i: i32) -> i32;\n}\n\n#[unsafe(no_mangle)]\npub extern \"C\" fn exported() {}\n\npub fn raw(x: &u32) -> *const u32 {\n    &raw const *x\n}\n";
    let (root, file) = rust_repository("rust-2024", "b6", source);
    let started = Instant::now();
    let planned = organize(&root, &file);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(removed(&planned), vec!["gamma"]);
    let after = apply(&root, &file);
    parses_as_rust(&after);
    assert!(after.contains("+ use<'a, T> {"), "{after:?}");
}

#[test]
fn format_spec_captures_attribute_macros_and_macro_bodies_are_uses() {
    for (label, source) in [
        (
            "fmt-width",
            "use crate::fixture::WIDTH;\n\npub fn f() -> String {\n    format!(\"{:>WIDTH$}\", 1)\n}\n",
        ),
        (
            "fmt-precision",
            "use crate::fixture::WIDTH;\n\npub fn f() -> String {\n    format!(\"{:.WIDTH$}\", 1.5)\n}\n",
        ),
        (
            "fmt-named",
            "use crate::fixture::WIDTH;\n\npub fn f() -> String {\n    format!(\"{0:>1$}|{v:WIDTH$}\", 1, 2, v = 3)\n}\n",
        ),
        (
            "attribute-macro",
            "use crate::fixture::gamma;\n\n#[gamma]\npub fn f() -> u32 {\n    1\n}\n",
        ),
        (
            "macro-body",
            "use crate::fixture::gamma;\n\nmacro_rules! m {\n    () => {\n        gamma()\n    };\n}\n\npub fn f() -> u32 {\n    m!()\n}\n",
        ),
    ] {
        let (root, file) = rust_repository(label, "c1", source);
        let answer = organize(&root, &file);
        assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{label}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{label}: {answer:?}");
    }
}

#[test]
fn an_out_of_line_child_of_a_non_mod_rs_file_calling_through_super_holds_the_import() {
    let root = repository(
        "child-super-call",
        &[
            ("src/lib.rs", "pub mod fixture;\npub mod p;\n"),
            ("src/fixture.rs", FIXTURE),
            (
                "src/p.rs",
                "use crate::fixture::gamma;\nuse crate::fixture::inner::beta;\n\n#[cfg(test)]\nmod kid;\n\npub fn p() -> u32 {\n    1\n}\n",
            ),
            (
                "src/p/kid.rs",
                "#[test]\nfn k() {\n    assert_eq!(super::gamma(), 3);\n}\n",
            ),
        ],
    );
    let planned = organize(&root, "src/p.rs");
    assert_eq!(removed(&planned), vec!["beta"], "{planned:?}");
    assert_eq!(uncertain(&planned), vec!["gamma"], "{planned:?}");
    let after = apply(&root, "src/p.rs");
    parses_as_rust(&after);
    assert!(
        after.starts_with("use crate::fixture::gamma;\n\n#[cfg(test)]"),
        "{after:?}"
    );
}

#[test]
fn a_parenthesised_future_import_and_an_anonymous_trait_in_a_body_stay() {
    let root = repository(
        "future-anon",
        &[
            (
                "py/fut.py",
                "from __future__ import (annotations,\n    division)\nfrom os import sep\n\nX = 1\n",
            ),
            ("src/lib.rs", "pub mod fixture;\npub mod anon;\n"),
            ("src/fixture.rs", FIXTURE),
            (
                "src/anon.rs",
                "pub fn t() -> String {\n    use std::fmt::{Write as _, Debug as _};\n    use crate::fixture::gamma;\n    let mut out = String::new();\n    let _ = write!(out, \"x\");\n    out\n}\n",
            ),
        ],
    );
    assert_eq!(
        apply(&root, "py/fut.py"),
        "from __future__ import (annotations,\n    division)\n\nX = 1\n"
    );
    let planned = organize(&root, "src/anon.rs");
    assert_eq!(removed(&planned), vec!["gamma"], "{planned:?}");
    let after = apply(&root, "src/anon.rs");
    parses_as_rust(&after);
    assert!(
        after.contains("    use std::fmt::{Write as _, Debug as _};\n    let mut out"),
        "{after:?}"
    );
}

#[test]
fn python_crlf_continuations_and_groups_are_cut_exactly() {
    let root = repository(
        "py-crlf",
        &[
            (
                "pkg/c.py",
                "from os import sep, \\\r\n    getcwd\r\nfrom os.path import (join,\r\n    basename)\r\n\r\nprint(getcwd(), basename('x'))\r\n",
            ),
            (
                "pkg/vp3.py",
                "from os import sep, getcwd\r\n\r\nVALUE = 1\r\nprint(getcwd())\r\n",
            ),
        ],
    );
    let after = apply(&root, "pkg/c.py");
    assert_eq!(
        after,
        "from os import getcwd\r\nfrom os.path import (basename)\r\n\r\nprint(getcwd(), basename('x'))\r\n"
    );
    let after = apply(&root, "pkg/vp3.py");
    assert_eq!(
        after,
        "from os import getcwd\r\n\r\nVALUE = 1\r\nprint(getcwd())\r\n"
    );
}

#[test]
fn python_aliases_before_assignments_and_tab_indented_bodies_are_cut_exactly() {
    let root = repository(
        "py-alias-tabs",
        &[
            (
                "pkg/d.py",
                "from os import getcwd as gc\nCWD = gc()\nfrom os import sep\nSEP = 1\n",
            ),
            (
                "pkg/e.py",
                "def f():\n\tfrom os import sep, getcwd\n\treturn getcwd()\n",
            ),
        ],
    );
    assert_eq!(
        apply(&root, "pkg/d.py"),
        "from os import getcwd as gc\nCWD = gc()\nSEP = 1\n"
    );
    assert_eq!(
        apply(&root, "pkg/e.py"),
        "def f():\n\tfrom os import getcwd\n\treturn getcwd()\n"
    );
}

#[test]
fn a_python_import_that_is_a_block_s_only_statement_is_skipped() {
    let root = repository(
        "py-blocks",
        &[
            (
                "pkg/a.py",
                "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from os import PathLike\n\n\ndef f(x) -> None:\n    return None\n",
            ),
            ("pkg/b.py", "def f():\n    from os import sep\n\n\nX = 1\n"),
        ],
    );
    for file in ["pkg/a.py", "pkg/b.py"] {
        let answer = organize(&root, file);
        assert!(answer.get("plan").is_none(), "{file}: {answer:?}");
        assert!(!skipped(&answer).is_empty(), "{file}: {answer:?}");
    }
    let root = repository(
        "py-semicolon",
        &[("pkg/semi.py", "from os import sep;\nprint(1)\n")],
    );
    let answer = organize(&root, "pkg/semi.py");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert!(!skipped(&answer).is_empty(), "{answer:?}");
}

#[test]
fn python_format_specs_docstrings_and_string_text_are_read() {
    let root = repository(
        "py-strings",
        &[
            (
                "pkg/g.py",
                "from os import sep\nfrom cfg import width\n\nprint(f\"{1:{width}}\")\n",
            ),
            (
                "pkg/h.py",
                "from functools import lru_cache, wraps\n\n\n@lru_cache\ndef f():\n    \"\"\"Uses wraps.\"\"\"\n    return 1\n",
            ),
            (
                "pkg/i.py",
                "from os import sep\nDOC = \"\"\"\nfrom os import getcwd\n\"\"\"\nprint(sep)\n",
            ),
        ],
    );
    assert_eq!(
        apply(&root, "pkg/g.py"),
        "from cfg import width\n\nprint(f\"{1:{width}}\")\n"
    );
    let docstring = organize(&root, "pkg/h.py");
    assert!(docstring.get("plan").is_none(), "{docstring:?}");
    assert_eq!(uncertain(&docstring), vec!["wraps"], "{docstring:?}");
    let text = organize(&root, "pkg/i.py");
    assert_eq!(status(&text), "NO_UNUSED_IMPORTS", "{text:?}");
    assert!(skipped(&text).is_empty(), "{text:?}");
}

#[test]
fn javascript_regex_literals_and_object_keys_do_not_hide_or_invent_statements() {
    let root = repository(
        "js-regex",
        &[
            (
                "src/b.js",
                "import { join } from 'node:path';\n\nconst re = /[`]/;\nexport const p = join('a', 'b');\nexport const s = `x`;\nexport const ok = re.test('`');\n",
            ),
            (
                "src/c.js",
                "import { join } from 'node:path';\n\nconst re = /\"/g;\nexport const p = join('a', 'b');\nexport const q = \"y\";\nexport const ok = re;\n",
            ),
            (
                "src/d.js",
                "import { one } from './lib.js';\n\nexport const map = { import: one };\n",
            ),
            (
                "src/e.jsx",
                "import { Button, Card } from './ui.js';\n\nexport const v = <Button>Card</Button>;\n",
            ),
        ],
    );
    for file in ["src/b.js", "src/c.js", "src/d.js"] {
        let answer = organize(&root, file);
        assert_eq!(status(&answer), "NO_UNUSED_IMPORTS", "{file}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{file}: {answer:?}");
    }
    // `</Button>` hides no statement and invents none. `Card` between the tags is JSX text, a
    // literal string rather than a reference, so its import is the one unused binding.
    let answer = organize(&root, "src/e.jsx");
    assert_eq!(removed(&answer), vec!["Card"], "{answer:?}");
    assert_eq!(
        apply(&root, "src/e.jsx"),
        "import { Button } from './ui.js';\n\nexport const v = <Button>Card</Button>;\n"
    );
}

#[test]
fn javascript_decorators_trailing_commas_and_crlf_lists_are_cut_exactly() {
    let root = repository(
        "js-shapes",
        &[
            (
                "src/f.ts",
                "import { Component, Input } from '@angular/core';\n\n@Component({ selector: 'x' })\nexport class X {}\n",
            ),
            (
                "src/g.js",
                "import { a, b, } from './lib.js';\n\nexport const x = a;\n",
            ),
            (
                "src/h.js",
                "import {\r\n  one,\r\n  two,\r\n} from './lib.js';\r\n\r\nexport const x = two;\r\n",
            ),
        ],
    );
    assert_eq!(
        apply(&root, "src/f.ts"),
        "import { Component } from '@angular/core';\n\n@Component({ selector: 'x' })\nexport class X {}\n"
    );
    assert_eq!(
        apply(&root, "src/g.js"),
        "import { a, } from './lib.js';\n\nexport const x = a;\n"
    );
    let crlf = apply(&root, "src/h.js");
    assert_eq!(
        crlf,
        "import {\r\n  two,\r\n} from './lib.js';\r\n\r\nexport const x = two;\r\n"
    );
    assert!(no_lone_line_feed(&crlf), "{crlf:?}");
}

#[test]
fn a_csharp_using_declaration_with_an_explicit_type_is_not_a_directive() {
    let root = repository(
        "cs-decl",
        &[(
            "src/A.cs",
            "using System.IO;\nusing Sb = System.Text.StringBuilder;\n\nclass A {\n    void Run() {\n        using StreamReader reader = new StreamReader(\"x\");\n    }\n}\n",
        )],
    );
    let planned = organize(&root, "src/A.cs");
    assert_eq!(removed(&planned), vec!["Sb"], "{planned:?}");
    let after = apply(&root, "src/A.cs");
    assert!(
        after.contains("using StreamReader reader = new StreamReader(\"x\");"),
        "{after:?}"
    );
    assert!(
        after.starts_with("using System.IO;\n\nclass A {"),
        "{after:?}"
    );
}

#[test]
fn statements_truncated_at_the_end_of_the_file_end_promptly() {
    let cases = [
        ("e/a.py", "from os import sep\nfrom os import (getcwd,\n"),
        ("e/b.py", "from os import sep\nprint(1)\nfrom"),
        ("e/c.py", "from os import sep, \\"),
        ("e/d.js", "import { a } from './a.js';\nimport { b,"),
        ("e/e.js", "import { a } from './a.js' with {"),
        (
            "e/main.go",
            "package main\nimport \"fmt\"\nimport (\n\t\"os\"\n",
        ),
        ("e/A.cs", "using A = B.C;\nusing D = "),
        ("e/a.cpp", "using std::string;\nusing std::"),
        ("e/A.kt", "import a.b.C\nimport "),
        ("e/a.rs", "use crate::fixture::gamma;\nuse crate::{"),
    ];
    let root = repository("eof", &cases);
    for (file, _) in cases {
        let started = Instant::now();
        let answer = organize(&root, file);
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{file}: {:?}",
            started.elapsed()
        );
        assert!(!status(&answer).is_empty(), "{file}: {answer:?}");
        let unread = skipped(&answer)
            .iter()
            .any(|reason| reason.contains("not in a shape"));
        let script = Path::new(file)
            .extension()
            .is_some_and(|extension| extension == "py" || extension == "js");
        if script {
            assert!(unread, "the truncated statement is reported: {answer:?}");
        }
    }
    assert_eq!(status(&organize(&root, "e/a.rs")), "BLOCKED");
}
