//! `delete_readiness` deletion spans and the comments above a declaration.
//!
//! A comment directly above a declaration usually describes it and goes with it. A Python
//! encoding declaration (`# -*- coding: utf-8 -*-`), which decides how the whole file is read,
//! never does. Two others may not be the declaration's own, and the text cannot tell: the plain
//! comment block that opens a file (a licence, a module note) and a section header that heads
//! the declarations below as well. Unless it names the declaration, the deletion leaves such a
//! comment in place and reports it as `commentAbove`. A comment a blank line separates from the
//! declaration was never attached, and documentation always goes with its declaration.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-ready-headers-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn readiness(root: &Path, symbol: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "delete_readiness",
            &json!({"symbol": symbol}),
        )
        .expect("declared tool")
}

/// `(startLine, endLine)` of the deletion, and the kept comment's lines when one is reported.
fn span(root: &Path, symbol: &str) -> ((u64, u64), Option<(u64, u64)>) {
    let answer = readiness(root, symbol);
    assert_eq!(
        answer.get("status").and_then(Value::as_str),
        Some("OK"),
        "{symbol}: {answer:?}"
    );
    let deletion = answer.get("deletion").cloned().unwrap_or(Value::Null);
    assert_eq!(
        deletion.get("endProven").and_then(Value::as_bool),
        Some(true),
        "{symbol}: {answer:?}"
    );
    let line = |value: Option<&Value>, key: &str| {
        value
            .and_then(|value| value.get(key))
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
    let kept = deletion
        .get("commentAbove")
        .map(|kept| (line(Some(kept), "startLine"), line(Some(kept), "endLine")));
    (
        (
            line(Some(&deletion), "startLine"),
            line(Some(&deletion), "endLine"),
        ),
        kept,
    )
}

#[test]
fn a_python_encoding_line_and_the_files_header_stay() {
    let root = repository(
        "python",
        &[
            (
                "pkg/shebang.py",
                "#!/usr/bin/env python3\n# -*- coding: utf-8 -*-\ndef _rq_dead_shebang():\n    return 1\n",
            ),
            (
                "pkg/coding.py",
                "# vim: set fileencoding=latin-1 :\ndef _rq_dead_coding():\n    return 1\n",
            ),
            (
                "pkg/header.py",
                "# Helpers for the importer.\n# Nothing here is public.\ndef _rq_dead_header():\n    return 1\n",
            ),
            (
                "pkg/crlf.py",
                "#!/usr/bin/env python3\r\n# coding=utf-8\r\n# Module note.\r\ndef _rq_dead_crlf():\r\n    return 1\r\n",
            ),
        ],
    );
    assert_eq!(
        span(&root, "pkg/shebang.py#_rq_dead_shebang"),
        ((3, 4), None)
    );
    assert_eq!(span(&root, "pkg/coding.py#_rq_dead_coding"), ((2, 3), None));
    assert_eq!(
        span(&root, "pkg/header.py#_rq_dead_header"),
        ((3, 4), Some((1, 2)))
    );
    assert_eq!(
        span(&root, "pkg/crlf.py#_rq_dead_crlf"),
        ((4, 5), Some((3, 3)))
    );
}

#[test]
fn a_comment_that_opens_the_file_is_the_files_own() {
    let root = repository(
        "header",
        &[
            MANIFEST,
            PACKAGE,
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\n"),
            (
                "src/a.rs",
                "// Copyright 2026 Fixture Authors.\n// SPDX-License-Identifier: MIT\n#[inline]\nfn rq_licensed_dead() -> u8 {\n    1\n}\n",
            ),
            (
                "src/b.rs",
                "#![allow(dead_code)]\n// The parser's helpers.\nfn rq_inner_dead() -> u8 {\n    1\n}\n",
            ),
            (
                "src/c.rs",
                "/// Its own documentation goes with it.\nfn rq_documented_dead() -> u8 {\n    1\n}\n",
            ),
            (
                "src/d.rs",
                "// rq_named_dead: kept for nothing.\nfn rq_named_dead() -> u8 {\n    1\n}\n",
            ),
            (
                "web/r2.mjs",
                "// R2: a top-level '<<' in a no-';' initializer\nconst zqMask = 1 << 4\nfunction zqN() {\n  return 1\n}\nexport { zqN }\n",
            ),
        ],
    );
    assert_eq!(
        span(&root, "src/a.rs#rq_licensed_dead"),
        ((3, 6), Some((1, 2)))
    );
    assert_eq!(
        span(&root, "src/b.rs#rq_inner_dead"),
        ((3, 5), Some((2, 2)))
    );
    assert_eq!(span(&root, "src/c.rs#rq_documented_dead"), ((1, 4), None));
    assert_eq!(
        span(&root, "src/d.rs#rq_named_dead"),
        ((1, 4), None),
        "a comment that names the declaration is its own"
    );
    assert_eq!(span(&root, "web/r2.mjs#zqMask"), ((2, 2), Some((1, 1))));
}

const RUST_SECTIONS: &str = "pub fn rq_keep() -> u8 {\n    0\n}\n\n// V6: attributes on dead fns\n#[must_use]\nfn rq_must_use_dead() -> u8 {\n    1\n}\n\n#[deprecated]\nfn rq_deprecated_dead() -> u8 {\n    1\n}\n\n// Adds one.\nfn rq_add_one() -> u8 {\n    1\n}\n\n// Adds two.\nfn rq_add_two() -> u8 {\n    2\n}\n\n// A comment a blank line separates.\n\nfn rq_separated() -> u8 {\n    3\n}\n\nimpl Rq {\n    // The last one in its block.\n    fn rq_last() -> u8 {\n        4\n    }\n}\n\npub struct Rq;\n";

#[test]
fn a_section_header_the_next_declaration_does_not_answer_is_kept_and_reported() {
    let root = repository(
        "rust-sections",
        &[
            MANIFEST,
            ("src/lib.rs", "mod s;\n"),
            ("src/s.rs", RUST_SECTIONS),
        ],
    );
    assert_eq!(
        span(&root, "src/s.rs#rq_must_use_dead"),
        ((6, 10), Some((5, 5))),
        "the header stays, above the next declaration; the attribute goes"
    );
    assert_eq!(
        span(&root, "src/s.rs#rq_add_one"),
        ((16, 20), None),
        "the next declaration has a comment of its own, so this one is the first's"
    );
    assert_eq!(span(&root, "src/s.rs#rq_add_two"), ((21, 25), None));
    assert_eq!(span(&root, "src/s.rs#rq_separated"), ((28, 31), None));
    assert_eq!(
        span(&root, "src/s.rs#rq_last"),
        ((33, 36), None),
        "the last declaration of its block takes its comment"
    );
}

#[test]
fn the_same_holds_in_a_crlf_file() {
    let crlf = RUST_SECTIONS.replace('\n', "\r\n");
    let root = repository(
        "rust-sections-crlf",
        &[MANIFEST, ("src/lib.rs", "mod s;\r\n"), ("src/s.rs", &crlf)],
    );
    assert_eq!(
        span(&root, "src/s.rs#rq_must_use_dead"),
        ((6, 10), Some((5, 5)))
    );
    assert_eq!(span(&root, "src/s.rs#rq_add_one"), ((16, 20), None));
}

#[test]
fn section_headers_in_other_languages() {
    let root = repository(
        "scripts",
        &[
            PACKAGE,
            (
                "web/g.mjs",
                "export function zqKeep() {\n  return 0\n}\n\n// G1: helpers nobody calls\nfunction zqFirst() {\n  return 1\n}\n\nfunction zqSecond() {\n  return 2\n}\n",
            ),
            (
                "pkg/g.py",
                "def keep():\n    return 0\n\n\n# G1: helpers nobody calls\ndef _rq_first():\n    return 1\n\n\ndef _rq_second():\n    return 2\n",
            ),
            (
                "pkg/h.py",
                "class Holder:\n    def keep(self):\n        return 0\n\n    # Only this method.\n    def _rq_only(self):\n        return 1\n\n\ndef after():\n    return 2\n",
            ),
        ],
    );
    assert_eq!(span(&root, "web/g.mjs#zqFirst"), ((6, 9), Some((5, 5))));
    assert_eq!(span(&root, "pkg/g.py#_rq_first"), ((6, 9), Some((5, 5))));
    assert_eq!(
        span(&root, "pkg/h.py#_rq_only").1,
        None,
        "a method followed by a dedent is the last of its class"
    );
}
