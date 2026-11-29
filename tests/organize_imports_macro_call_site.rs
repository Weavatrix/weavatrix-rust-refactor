//! `organize_imports` and the names a foreign `macro_rules!` expansion resolves at its call site.
//!
//! Beyond an unqualified `gamma()`, an expansion resolves at the call site a `self::gamma()` or
//! `super::gamma()` path and an implicit format capture (`format!("{LIMIT}")`); it can be invoked
//! from an out-of-line child module that reaches the import through `use super::*`; and a path
//! invocation (`crate::macros::m_two!()`) is that foreign macro even where the file defines a
//! `macro_rules!` of the same name in another module. On 4f34d42 each of these removed the
//! import behind `PREVIEW_OK`, and cargo check failed with E0425. A keyword before a negation
//! (`if !(a)`) invokes no macro and holds nothing.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const FIXTURE: &str = "pub fn gamma() -> u32 {\n    3\n}\n\npub const LIMIT: u32 = 7;\n";

const PLAIN: &str =
    "#[macro_export]\nmacro_rules! m_plain {\n    () => {\n        gamma()\n    };\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-oi-callsite-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

fn organize(root: &Path, file: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "organize_imports", &json!({"file": file}))
        .expect("declared tool")
}

/// `organize_imports` on `src/user.rs` of a crate with `src/fixture.rs`, the given macros in
/// `src/macros.rs` and the given user files.
fn organize_user(label: &str, macros: &str, users: &[(&str, &str)]) -> Value {
    let mut files = vec![
        (
            "src/lib.rs",
            "pub mod fixture;\npub mod macros;\npub mod user;\n",
        ),
        ("src/fixture.rs", FIXTURE),
        ("src/macros.rs", macros),
    ];
    files.extend_from_slice(users);
    let root = repository(label, &files);
    let answer = organize(&root, "src/user.rs");
    let _ = fs::remove_dir_all(&root);
    answer
}

fn removed(answer: &Value) -> Vec<String> {
    let mut gone = answer
        .get("removed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    gone.sort();
    gone
}

fn uncertain(answer: &Value, binding: &str) -> Option<Value> {
    answer
        .get("uncertain")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("binding").and_then(Value::as_str) == Some(binding))
        .cloned()
}

/// The binding is kept, reported uncertain with the macro that needs it.
fn kept_for(answer: &Value, binding: &str, macro_name: &str) -> String {
    assert!(removed(answer).is_empty(), "{answer:?}");
    let entry = uncertain(answer, binding).unwrap_or_else(|| panic!("{answer:?}"));
    assert_eq!(
        entry.get("macro").and_then(Value::as_str),
        Some(macro_name),
        "{entry:?}"
    );
    assert_eq!(
        entry.get("macroFile").and_then(Value::as_str),
        Some("src/macros.rs"),
        "{entry:?}"
    );
    entry
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn a_self_or_super_path_in_a_foreign_transcriber_keeps_the_import() {
    let macros = "#[macro_export]\nmacro_rules! m_self {\n    () => {\n        self::gamma()\n    };\n}\n\n#[macro_export]\nmacro_rules! m_super {\n    () => {\n        super::gamma()\n    };\n}\n";
    let through_self = organize_user(
        "self",
        macros,
        &[(
            "src/user.rs",
            "use crate::fixture::gamma;\n\npub fn f() -> u32 {\n    crate::m_self!()\n}\n",
        )],
    );
    kept_for(&through_self, "gamma", "m_self");
    let through_super = organize_user(
        "super",
        macros,
        &[(
            "src/user.rs",
            "use crate::fixture::gamma;\n\npub mod child {\n    pub fn g() -> u32 {\n        crate::m_super!()\n    }\n}\n",
        )],
    );
    kept_for(&through_super, "gamma", "m_super");
}

#[test]
fn a_crate_rooted_path_in_a_foreign_transcriber_still_removes_the_import() {
    // `crate::fixture::gamma()` and `$crate::fixture::gamma()` name the item, not the import.
    let answer = organize_user(
        "rooted",
        "#[macro_export]\nmacro_rules! m_rooted {\n    () => {\n        crate::fixture::gamma() + $crate::fixture::gamma()\n    };\n}\n",
        &[(
            "src/user.rs",
            "use crate::fixture::gamma;\n\npub fn f() -> u32 {\n    crate::m_rooted!()\n}\n",
        )],
    );
    assert_eq!(removed(&answer), vec!["gamma"], "{answer:?}");
}

#[test]
fn a_format_capture_in_a_foreign_transcriber_keeps_the_import() {
    let answer = organize_user(
        "fmt",
        "#[macro_export]\nmacro_rules! m_fmt {\n    () => {\n        format!(\"{LIMIT}\")\n    };\n}\n",
        &[(
            "src/user.rs",
            "use crate::fixture::LIMIT;\n\npub fn f() -> String {\n    crate::m_fmt!()\n}\n",
        )],
    );
    kept_for(&answer, "LIMIT", "m_fmt");
}

#[test]
fn a_foreign_macro_invoked_in_a_child_module_file_keeps_the_import() {
    let answer = organize_user(
        "child",
        PLAIN,
        &[
            ("src/user.rs", "use crate::fixture::gamma;\n\nmod child;\n"),
            (
                "src/user/child.rs",
                "use super::*;\n\npub fn g() -> u32 {\n    crate::m_plain!()\n}\n",
            ),
        ],
    );
    let reason = kept_for(&answer, "gamma", "m_plain");
    assert!(reason.contains("src/user/child.rs"), "{reason}");
}

#[test]
fn a_local_macro_of_the_same_name_does_not_hide_a_foreign_invocation() {
    let answer = organize_user(
        "two",
        "macro_rules! m_two {\n    () => {\n        gamma()\n    };\n}\npub(crate) use m_two;\n",
        &[(
            "src/user.rs",
            "use crate::fixture::gamma;\n\nmod inner {\n    macro_rules! m_two {\n        () => {\n            1\n        };\n    }\n    pub fn one() -> u32 {\n        m_two!()\n    }\n}\n\npub fn f() -> u32 {\n    crate::macros::m_two!() + inner::one()\n}\n",
        )],
    );
    kept_for(&answer, "gamma", "m_two");
}

#[test]
fn a_local_macro_in_its_textual_scope_holds_nothing() {
    // The bare `m_two!()` inside `inner` is the local macro, which spells no `gamma`.
    let answer = organize_user(
        "two-local",
        "macro_rules! m_two {\n    () => {\n        gamma()\n    };\n}\npub(crate) use m_two;\n",
        &[(
            "src/user.rs",
            "use crate::fixture::gamma;\n\nmod inner {\n    macro_rules! m_two {\n        () => {\n            1\n        };\n    }\n    pub fn one() -> u32 {\n        m_two!()\n    }\n}\n\npub fn f() -> u32 {\n    inner::one()\n}\n",
        )],
    );
    assert_eq!(removed(&answer), vec!["gamma"], "{answer:?}");
}

#[test]
fn negation_after_a_keyword_is_no_macro_invocation() {
    let answer = organize_user(
        "if",
        PLAIN,
        &[(
            "src/user.rs",
            "use crate::fixture::gamma;\n\npub fn f(a: bool) -> bool {\n    if !(a) {\n        return !(a);\n    }\n    while !{ a } {}\n    match !(a) {\n        _ => true,\n    }\n}\n",
        )],
    );
    assert_eq!(removed(&answer), vec!["gamma"], "{answer:?}");
    assert!(uncertain(&answer, "gamma").is_none(), "{answer:?}");
}
