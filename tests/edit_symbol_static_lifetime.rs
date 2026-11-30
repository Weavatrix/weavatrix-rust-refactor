//! A `'static` lifetime declares nothing.
//!
//! The parser reports the `'static str` of `-> &'static str` as a `static` named `str`, so any
//! insertion or replacement whose content returned `&'static str`, in a file that already did,
//! was labelled `PARTIAL` with `NAME_ALREADY_DECLARED` and `alreadyDeclared: ["str"]`, although
//! the result builds. A real second declaration is still caught.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const BANNERS: &str = "pub struct Banner;\n\nimpl Banner {\n    pub fn assess(&self) -> &'static str {\n        \"top\"\n    }\n}\n\npub fn motto() -> &'static str {\n    \"keep going\"\n}\n\npub static NAME: &str = \"banner\";\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-es-static-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn edit(root: &Path, symbol: &str, operation: &str, content: &str) -> Value {
    RefactorSession::read_only()
        .call(
            Weavatrix::open(root).expect("opens").state(),
            "edit_symbol",
            &json!({"symbol": symbol, "operation": operation, "content": content}),
        )
        .expect("declared tool")
}

fn banners(name: &str, newline: &str) -> PathBuf {
    repository(
        name,
        &[
            ("src/lib.rs", &"pub mod a;\n".replace('\n', newline)),
            ("src/a.rs", &BANNERS.replace('\n', newline)),
        ],
    )
}

#[test]
fn a_method_returning_a_static_str_beside_another_is_complete() {
    for (label, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let root = banners(&format!("method-{label}"), newline);
        let answer = edit(
            &root,
            "assess",
            "insert_after_symbol",
            "\n\npub fn banner_one(&self) -> &'static str {\n    \"top bottom\"\n}",
        );
        let _ = fs::remove_dir_all(&root);
        assert_eq!(text(&answer, "status"), "PLANNED", "{label}: {answer:?}");
        assert_eq!(
            text(&answer, "completeness"),
            "COMPLETE",
            "{label}: {answer:?}"
        );
        assert!(
            answer.get("alreadyDeclared").is_none(),
            "{label}: {answer:?}"
        );
    }
}

#[test]
fn a_free_function_and_a_replacement_returning_static_strs_are_complete() {
    let root = banners("free", "\n");
    let inserted = edit(
        &root,
        "motto",
        "insert_after_symbol",
        "\n\npub fn slogan() -> &'static str {\n    \"one\nline two\"\n}",
    );
    let replaced = edit(
        &root,
        "motto",
        "replace_symbol_body",
        "pub fn motto() -> &'static str {\n    \"keep calm\"\n}",
    );
    let _ = fs::remove_dir_all(&root);
    for answer in [&inserted, &replaced] {
        assert_eq!(text(answer, "completeness"), "COMPLETE", "{answer:?}");
        assert!(answer.get("alreadyDeclared").is_none(), "{answer:?}");
    }
}

#[test]
fn a_real_second_declaration_is_still_named() {
    let root = banners("clash", "\n");
    let method = edit(
        &root,
        "assess",
        "insert_after_symbol",
        "\n\npub fn assess(&self) -> &'static str {\n    \"again\"\n}",
    );
    let free = edit(
        &root,
        "motto",
        "insert_after_symbol",
        "\n\npub static NAME: &'static str = \"twice\";",
    );
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        method.get("alreadyDeclared"),
        Some(&json!(["assess"])),
        "{method:?}"
    );
    assert_eq!(
        free.get("alreadyDeclared"),
        Some(&json!(["NAME"])),
        "{free:?}"
    );
}
