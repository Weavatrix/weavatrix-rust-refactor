//! A rewritten multi-line import list keeps each comment with its own member.
//!
//! Dropping the members that end a list cut from the end of the member before them, so that
//! member lost its own trailing comment and took the comment of the last member dropped:
//! `utf16_offset, // keep` above `slice_between, // unused` became `utf16_offset, // unused`, and
//! `(join,  # kept` above `basename)` became `(join)`. A run of dropped members on lines of its
//! own now takes those lines whole, and the member before it keeps its separator and comment.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const COORDINATES: &str = "pub fn utf16_offset() -> u32 {\n    1\n}\n\npub fn utf16_line_length() -> u32 {\n    2\n}\n\npub fn slice_between() -> u32 {\n    3\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-oi-comments-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    let rust = files.iter().any(|(path, _)| {
        Path::new(path)
            .extension()
            .is_some_and(|extension| extension == "rs")
    });
    if rust && !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    root
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Plans `file`, applies the plan and returns the file as written.
fn organized(root: &Path, file: &str) -> String {
    let state = Weavatrix::open(root)
        .expect("repository opens")
        .state()
        .clone();
    let session = RefactorSession::new(true);
    let planned = session
        .call(&state, "organize_imports", &json!({"file": file}))
        .expect("declared tool");
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").cloned().expect("plan");
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    let token = text(&preview, "confirmToken").to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
    fs::read_to_string(root.join(file)).expect("written file")
}

fn parses_as_rust(source: &str) {
    assert!(syn::parse_file(source).is_ok(), "{source}");
}

#[test]
fn a_rust_group_keeps_the_survivors_comment_and_drops_the_removed_ones() {
    let user = "use crate::coordinates::{\n    utf16_offset, // keep: used below\n    utf16_line_length,\n    slice_between, // unused\n};\n\npub fn run() -> u32 {\n    utf16_offset()\n}\n";
    for (label, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let root = repository(
            &format!("rust-{label}"),
            &[
                (
                    "src/lib.rs",
                    &"pub mod coordinates;\npub mod a;\n".replace('\n', newline),
                ),
                ("src/coordinates.rs", &COORDINATES.replace('\n', newline)),
                ("src/a.rs", &user.replace('\n', newline)),
            ],
        );
        let after = organized(&root, "src/a.rs");
        let _ = fs::remove_dir_all(&root);
        parses_as_rust(&after);
        assert!(
            after.starts_with(
                &"use crate::coordinates::{\n    utf16_offset, // keep: used below\n};\n"
                    .replace('\n', newline)
            ),
            "{label}: {after:?}"
        );
        assert!(!after.contains("unused"), "{label}: {after:?}");
    }
}

#[test]
fn a_nested_rust_group_in_a_function_keeps_its_comments() {
    let root = repository(
        "rust-nested",
        &[
            ("src/lib.rs", "pub mod coordinates;\npub mod a;\n"),
            ("src/coordinates.rs", COORDINATES),
            (
                "src/a.rs",
                "pub fn run() -> u32 {\n    use crate::coordinates::{\n        utf16_line_length, // the first\n        utf16_offset, // the second\n        slice_between, // unused\n    };\n    utf16_offset() + utf16_line_length()\n}\n",
            ),
        ],
    );
    let after = organized(&root, "src/a.rs");
    let _ = fs::remove_dir_all(&root);
    parses_as_rust(&after);
    assert!(
        after.contains(
            "    use crate::coordinates::{\n        utf16_line_length, // the first\n        utf16_offset, // the second\n    };\n"
        ),
        "{after:?}"
    );
}

#[test]
fn a_python_list_keeps_each_comment_with_its_member() {
    let root = repository(
        "python",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/a.py",
                "from os import (\r\n    sep,  # unused\r\n    getcwd,  # used\r\n    getpid,  # unused too\r\n)\r\nfrom os.path import (join,  # kept\r\n    basename)\r\n\r\n\r\ndef run():\r\n    return join(getcwd(), 'x')\r\n",
            ),
        ],
    );
    let after = organized(&root, "pkg/a.py");
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        after,
        "from os import (\r\n    getcwd,  # used\r\n)\r\nfrom os.path import (join,  # kept\r\n)\r\n\r\n\r\ndef run():\r\n    return join(getcwd(), 'x')\r\n"
    );
}

#[test]
fn a_javascript_list_keeps_each_comment_with_its_member() {
    let root = repository(
        "javascript",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/lib.js",
                "export function one() {\n  return 1\n}\nexport function two() {\n  return 2\n}\n",
            ),
            (
                "src/a.js",
                "import {\n  one, // kept\n  // two is not called\n  two, // unused\n} from './lib.js'\n\nexport function run() {\n  return one()\n}\n",
            ),
        ],
    );
    let after = organized(&root, "src/a.js");
    let _ = fs::remove_dir_all(&root);
    assert!(
        after.starts_with("import {\n  one, // kept\n} from './lib.js'\n"),
        "{after:?}"
    );
}

#[test]
fn a_one_line_list_and_a_continued_python_line_are_cut_as_before() {
    let root = repository(
        "one-line",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/a.py",
                "from os import getcwd, \\\n    getpid  # trailing\nfrom os.path import join, basename  # both\n\n\ndef run():\n    return join(getcwd(), 'x')\n",
            ),
        ],
    );
    let after = organized(&root, "pkg/a.py");
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        after,
        "from os import getcwd  # trailing\nfrom os.path import join  # both\n\n\ndef run():\n    return join(getcwd(), 'x')\n"
    );
}
