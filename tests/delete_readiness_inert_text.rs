//! `delete_readiness` on a private Rust item whose name appears elsewhere only as text.
//!
//! No runtime looks a private Rust item up by name: a comment that mentions it, or a string
//! that spells it, cannot reach it, so neither can turn a dead private function into
//! `UNPROVEN`. The exceptions are text the compiler does read as a path — a string inside an
//! attribute (`#[serde(default = "default_port")]`) and a build script's strings, which may be
//! the code it generates — and every other language's strings, which a reflective lookup can
//! reach (`getattr(module, "name")`).

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-ready-inert-{}-{name}", std::process::id()));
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

fn text<'value>(value: &'value Value, key: &str) -> &'value str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The verdict as a string: `"true"`, `"false"` or `"UNPROVEN"`.
fn safe(answer: &Value) -> String {
    match answer.get("safe") {
        Some(value) if value.as_bool() == Some(true) => "true".to_owned(),
        Some(value) if value.as_bool() == Some(false) => "false".to_owned(),
        Some(value) => value.as_str().unwrap_or("?").to_owned(),
        None => "missing".to_owned(),
    }
}

fn uncertain_text(answer: &Value) -> u64 {
    answer
        .get("unexplainedOccurrences")
        .and_then(|net| net.get("uncertainTextCount"))
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

/// Safe, with the text still listed for the reviewer and named in the reason.
fn assert_safe_despite_text(root: &Path, symbol: &str) {
    let answer = readiness(root, symbol);
    assert_eq!(text(&answer, "status"), "OK", "{symbol}: {answer:?}");
    assert_eq!(safe(&answer), "true", "{symbol}: {answer:?}");
    assert_eq!(text(&answer, "confidence"), "high", "{symbol}: {answer:?}");
    assert!(uncertain_text(&answer) > 0, "{symbol}: {answer:?}");
    assert!(
        text(&answer, "reason").contains("cannot reach a private Rust item"),
        "{symbol}: {answer:?}"
    );
}

fn assert_unproven(root: &Path, symbol: &str) {
    let answer = readiness(root, symbol);
    assert_eq!(text(&answer, "status"), "OK", "{symbol}: {answer:?}");
    assert_eq!(safe(&answer), "UNPROVEN", "{symbol}: {answer:?}");
}

#[test]
fn a_comment_or_string_elsewhere_cannot_reach_a_dead_private_rust_fn() {
    let root = repository(
        "rust",
        &[
            MANIFEST,
            ("src/lib.rs", "mod p;\nmod p2;\n"),
            (
                "src/p.rs",
                "//! Dead private fns named elsewhere only in a comment or a string.\n\nfn rq_commented_dead() -> u8 {\n    1\n}\n\nfn rq_string_dead() -> u8 {\n    2\n}\n\n/* rq_block_dead is mentioned here too */\nfn rq_block_dead() -> u8 {\n    3\n}\n\nfn rq_doc_dead() -> u8 {\n    4\n}\n",
            ),
            (
                "src/p2.rs",
                "// rq_commented_dead used to be called from here.\n/// Replaces [`rq_doc_dead`].\npub fn rq_p2_msg() -> &'static str {\n    \"rq_string_dead was removed\"\n}\n\npub fn rq_p2_raw() -> &'static str {\n    r#\"rq_block_dead\"#\n}\n",
            ),
            ("README.md", "`rq_commented_dead` is gone.\n"),
            ("scripts/tool.py", "NAME = \"rq_string_dead\"\n"),
        ],
    );
    for symbol in [
        "rq_commented_dead",
        "rq_string_dead",
        "rq_block_dead",
        "rq_doc_dead",
    ] {
        assert_safe_despite_text(&root, &format!("src/p.rs#{symbol}"));
    }
}

#[test]
fn the_same_holds_in_crlf_files() {
    let root = repository(
        "rust-crlf",
        &[
            MANIFEST,
            ("src/lib.rs", "mod p;\r\nmod p2;\r\n"),
            ("src/p.rs", "fn rq_crlf_dead() -> u8 {\r\n    1\r\n}\r\n"),
            (
                "src/p2.rs",
                "// rq_crlf_dead was here\r\npub fn rq_crlf_msg() -> &'static str {\r\n    \"rq_crlf_dead\"\r\n}\r\n",
            ),
        ],
    );
    assert_safe_despite_text(&root, "src/p.rs#rq_crlf_dead");
}

#[test]
fn attribute_strings_and_build_scripts_still_reach_a_private_rust_fn() {
    let root = repository(
        "rust-reach",
        &[
            MANIFEST,
            ("src/lib.rs", "mod config;\nmod gen;\nmod other;\n"),
            (
                "src/config.rs",
                "fn rq_default_port() -> u16 {\n    8080\n}\n\npub struct Config {\n    #[serde(default = \"rq_default_port\")]\n    pub port: u16,\n}\n\nfn rq_crate_attr_dead() -> u8 {\n    1\n}\n",
            ),
            ("src/gen.rs", "fn rq_generated_target() -> u8 {\n    1\n}\n"),
            (
                "build.rs",
                "fn main() {\n    let code = \"pub fn call() -> u8 { rq_generated_target() }\";\n    println!(\"{code}\");\n}\n",
            ),
            (
                "src/other.rs",
                "pub struct Other {\n    #[cfg_attr(\n        feature = \"serde\",\n        serde(default = \"crate::config::rq_crate_attr_dead\")\n    )]\n    pub level: u8,\n}\n",
            ),
        ],
    );
    assert_unproven(&root, "src/config.rs#rq_default_port");
    assert_unproven(&root, "src/gen.rs#rq_generated_target");
    assert_unproven(&root, "src/config.rs#rq_crate_attr_dead");
}

#[test]
fn other_languages_keep_text_as_a_possible_use() {
    let root = repository(
        "python",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", "def _rq_reflected():\n    return 1\n"),
            (
                "pkg/caller.py",
                "from pkg import core\n\nNAME = \"_rq_reflected\"\n\n\ndef run():\n    return getattr(core, NAME)()\n",
            ),
        ],
    );
    assert_unproven(&root, "pkg/core.py#_rq_reflected");
}

#[test]
fn an_exported_rust_fn_named_in_text_keeps_its_answer() {
    let root = repository(
        "rust-pub",
        &[
            MANIFEST,
            ("src/lib.rs", "pub mod api;\nmod notes;\n"),
            ("src/api.rs", "pub fn rq_public_dead() -> u8 {\n    1\n}\n"),
            ("src/notes.rs", "// rq_public_dead is public\n"),
        ],
    );
    assert_unproven(&root, "src/api.rs#rq_public_dead");
}
