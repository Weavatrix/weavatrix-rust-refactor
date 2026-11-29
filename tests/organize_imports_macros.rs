//! `organize_imports` and `macro_rules!` macros defined in another file.
//!
//! Hygiene does not cover items: a `macro_rules!` expansion that names `gamma()` unqualified
//! resolves it where the macro is invoked. A file that imports `gamma` only for such a macro
//! has no `gamma` occurrence of its own, and on 99d2770 the import was removed behind
//! `PREVIEW_OK`; cargo check then failed with E0425 in the macro's file. The macro can be
//! invoked by path (`crate::m!()`), by a bare name brought in by `use`, under an alias, or
//! through another macro. In each case the import is kept and the macro is named.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const FIXTURE: &str = "pub fn gamma() -> u32 {\n    3\n}\n\npub fn beta() -> u32 {\n    2\n}\n\npub mod inner {\n    pub fn delta() -> u32 {\n        4\n    }\n}\n";

const MACROS: &str = "#[macro_export]\n\
macro_rules! m_call_gamma {\n    () => {\n        gamma()\n    };\n}\n\n\
#[macro_export]\n\
macro_rules! m_outer {\n    () => {\n        $crate::m_call_gamma!()\n    };\n}\n\n\
#[macro_export]\n\
macro_rules! m_qualified {\n    () => {\n        $crate::fixture::beta() + crate::fixture::inner::delta()\n    };\n}\n\n\
#[macro_export]\n\
macro_rules! m_matcher {\n    (beta) => {\n        1\n    };\n    () => {\n        2\n    };\n}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-oi-macros-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

/// A crate with the fixture functions, the macros in `src/macros.rs`, and `src/user.rs`.
fn crate_with(label: &str, user: &str) -> PathBuf {
    repository(
        label,
        &[
            (
                "src/lib.rs",
                "pub mod fixture;\npub mod macros;\npub mod alias;\npub mod user;\n",
            ),
            ("src/fixture.rs", FIXTURE),
            ("src/macros.rs", MACROS),
            ("src/alias.rs", "pub use crate::m_call_gamma as call_g;\n"),
            ("src/user.rs", user),
        ],
    )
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

fn removed(answer: &Value) -> Vec<String> {
    answer
        .get("removed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect()
}

fn uncertain(answer: &Value, binding: &str) -> Option<Value> {
    answer
        .get("uncertain")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("binding").and_then(Value::as_str) == Some(binding))
        .cloned()
}

/// `gamma` is kept and reported with the macro that needs it; `beta` is removed.
fn keeps_gamma_for(label: &str, user: &str, macro_name: &str) {
    let root = crate_with(label, user);
    let answer = organize(&root, "src/user.rs");
    assert_eq!(status(&answer), "PLANNED", "{label}: {answer:?}");
    assert_eq!(removed(&answer), vec!["beta"], "{label}: {answer:?}");
    let entry = uncertain(&answer, "gamma").unwrap_or_else(|| panic!("{label}: {answer:?}"));
    let reason = entry
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        reason.contains(macro_name) && reason.contains("src/macros.rs"),
        "{label}: the reason names the macro and its file: {reason}"
    );
    assert_eq!(
        entry.get("macro").and_then(Value::as_str),
        Some(macro_name),
        "{label}: {entry:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_foreign_macro_invoked_by_path_keeps_the_import_it_expands_to() {
    keeps_gamma_for(
        "path",
        "use crate::fixture::gamma;\nuse crate::fixture::beta;\n\npub fn f() -> u32 {\n    crate::m_call_gamma!()\n}\n",
        "m_call_gamma",
    );
}

#[test]
fn a_foreign_macro_brought_in_by_use_keeps_the_import_it_expands_to() {
    keeps_gamma_for(
        "use",
        "use crate::m_call_gamma;\nuse crate::fixture::gamma;\nuse crate::fixture::beta;\n\npub fn f() -> u32 {\n    m_call_gamma!()\n}\n",
        "m_call_gamma",
    );
}

#[test]
fn a_foreign_macro_under_an_alias_keeps_the_import_it_expands_to() {
    keeps_gamma_for(
        "alias",
        "use crate::alias::call_g;\nuse crate::fixture::gamma;\nuse crate::fixture::beta;\n\npub fn f() -> u32 {\n    call_g!()\n}\n",
        "m_call_gamma",
    );
}

#[test]
fn a_macro_that_invokes_the_expanding_macro_keeps_the_import() {
    keeps_gamma_for(
        "outer",
        "use crate::fixture::gamma;\nuse crate::fixture::beta;\n\npub fn f() -> u32 {\n    crate::m_outer!()\n}\n",
        "m_outer",
    );
}

#[test]
fn macros_that_do_not_need_the_name_unqualified_keep_removing_it() {
    // `$crate::fixture::beta()` and a `beta` the matcher only matches are no unqualified use:
    // the `beta` import still goes. A crate macro the file never invokes holds nothing either.
    let root = crate_with(
        "controls",
        "use crate::fixture::gamma;\nuse crate::fixture::beta;\nuse crate::fixture::inner;\n\npub fn f() -> u32 {\n    crate::m_qualified!() + crate::m_matcher!() + gamma()\n}\n",
    );
    let answer = organize(&root, "src/user.rs");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let mut gone = removed(&answer);
    gone.sort();
    assert_eq!(gone, vec!["beta", "inner"], "{answer:?}");
    let _ = fs::remove_dir_all(&root);

    let root = crate_with(
        "no-invocation",
        "use crate::fixture::gamma;\nuse crate::fixture::beta;\n\npub fn f() -> u32 {\n    println!(\"x\");\n    1\n}\n",
    );
    let answer = organize(&root, "src/user.rs");
    let mut gone = removed(&answer);
    gone.sort();
    assert_eq!(gone, vec!["beta", "gamma"], "{answer:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_same_file_macro_still_counts_as_a_use() {
    let root = crate_with(
        "same-file",
        "use crate::fixture::gamma;\nuse crate::fixture::beta;\n\nmacro_rules! local_g {\n    () => {\n        gamma()\n    };\n}\n\npub fn f() -> u32 {\n    local_g!()\n}\n",
    );
    let answer = organize(&root, "src/user.rs");
    assert_eq!(removed(&answer), vec!["beta"], "{answer:?}");
    assert!(uncertain(&answer, "gamma").is_none(), "{answer:?}");
    let _ = fs::remove_dir_all(&root);
}
