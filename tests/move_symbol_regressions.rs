//! `move_symbol` defects an adversarial check of the residual fixes (`move_symbol_residuals`)
//! found: each was a `COMPLETE` plan that applied cleanly and then broke the build or the
//! program, or a needless refusal the residual work introduced.
//!
//! - A `write!` into a `File` or `String` named like a `Formatter` parameter (`f`) was taken for
//!   the formatter's inherent `write_fmt`: the old file lost `io::Write`, or the destination
//!   never got `fmt::Write`.
//! - A trait needed only for an associated call through a type (`u32::make()`) was neither
//!   carried nor doubted; a re-exported trait the code left behind still called was dropped.
//! - A name a `macro_rules!` of the old file declares through another local macro, or through a
//!   `use` in its transcriber, was neither refused nor doubted.
//! - `(counter) = 0` was not seen as a write to an imported `let`; a named function or class
//!   expression hid the sibling of that name.
//! - Standard methods named like inherent ones (`take`, `lines`, `split`) carried `io::Read` /
//!   `io::BufRead` as unused imports under `COMPLETE`.
//! - A `NodeNext` repository (`./a.js` for `a.ts`) got `.ts` specifiers on new import lines.
//!
//! Each case either refuses, stays `PARTIAL` with the doubt named, or is `COMPLETE` and is
//! applied and built (`cargo check --all-targets`, with `-D warnings` where an unused import is
//! the risk) or run under `node` when node is installed.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";
const B_PLAIN: &str = "#[must_use]\npub fn other() -> u32 {\n    0\n}\n";
const JS_B: &str = "export function other() {\n  return 0;\n}\n";
const PACKAGE: &str = "{\"name\":\"fixture\",\"type\":\"module\"}\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-move-regress-{}-{name}", std::process::id()));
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
    if rust {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    } else if !files.iter().any(|(path, _)| *path == "package.json") {
        fs::write(root.join("package.json"), PACKAGE).expect("package");
    }
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn uncertain(answer: &Value) -> String {
    format!("{:?}", answer.get("uncertainReferences"))
}

fn details(answer: &Value) -> String {
    format!("{:?}", answer.get("details"))
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap_or_else(|_| panic!("{path} is readable"))
}

fn plan(root: &Path, file: &str, name: &str, to: &str) -> (Value, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind != weavatrix_rust::NodeKind::File
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
                && node.label.trim_end_matches("()") == name
        })
        .map_or_else(
            || panic!("{name} is indexed in {file}"),
            |node| node.id.as_str().to_owned(),
        );
    let answer = RefactorSession::read_only()
        .call(&state, "move_symbol", &json!({"symbol": id, "to_file": to}))
        .expect("declared tool");
    (answer, state)
}

fn apply(state: &RepositoryState, answer: &Value) {
    let plan = answer.get("plan").cloned().expect("a plan");
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}\n{answer:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

/// `cargo check --all-targets` on the fixture (`deny_warnings`: under `-D warnings`).
fn cargo(root: &Path, deny_warnings: bool) -> Result<(), String> {
    let mut command = Command::new(env!("CARGO"));
    command
        .args(["check", "--offline", "--quiet", "--all-targets"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"));
    if deny_warnings {
        command.env("RUSTFLAGS", "-D warnings");
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn node(root: &Path, entry: &str) -> Option<Result<String, String>> {
    let output = Command::new("node")
        .arg(entry)
        .current_dir(root)
        .output()
        .ok()?;
    Some(if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    })
}

/// Plans the move with the expected completeness, applies it and checks the crate afterwards.
fn rust_move_builds(
    root: &Path,
    (file, name, to): (&str, &str, &str),
    expected: &str,
    deny_warnings: bool,
) -> Value {
    assert_eq!(
        cargo(root, deny_warnings),
        Ok(()),
        "the fixture builds first"
    );
    let (answer, state) = plan(root, file, name, to);
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), expected, "{answer:?}");
    apply(&state, &answer);
    if let Err(output) = cargo(root, deny_warnings) {
        panic!(
            "`cargo check` fails after the {expected} move:\n{output}\n--- {file}\n{}\n--- {to}\n{}",
            read(root, file),
            read(root, to)
        );
    }
    answer
}

/// Plans a `COMPLETE` script move, applies it, and checks `entry` prints what it printed before
/// (when node is installed).
fn script_move_runs(root: &Path, (file, name, to): (&str, &str, &str), entry: &str) -> Value {
    let before = node(root, entry);
    let (answer, state) = plan(root, file, name, to);
    assert_eq!(status(&answer), "EVALUATED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    if let Some(Ok(printed)) = before {
        assert_eq!(
            node(root, entry),
            Some(Ok(printed)),
            "{entry} breaks after the COMPLETE move\n--- {to}\n{}",
            read(root, to)
        );
    }
    answer
}

// ---------------------------------------------------------------------------------------------
// `write!` into a value named like a `Formatter` parameter: decided per call
// ---------------------------------------------------------------------------------------------

#[test]
fn the_old_file_keeps_io_write_for_a_file_named_like_the_formatter() {
    let root = repository(
        "f-left",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::fmt;\nuse std::io::Write;\n\n/// A point.\npub struct P(pub u32);\n\nimpl fmt::Display for P {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(f, \"{}\", self.0)\n    }\n}\n\n/// Saves.\n///\n/// # Errors\n/// I/O.\npub fn save(path: &std::path::Path) -> std::io::Result<()> {\n    let mut f = std::fs::File::create(path)?;\n    writeln!(f, \"saved\")\n}\n\n/// Dumps.\n///\n/// # Errors\n/// I/O.\npub fn dump(out: &mut Vec<u8>) -> std::io::Result<()> {\n    writeln!(out, \"dumped\")\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "dump", "src/b.rs"), "COMPLETE", true);
    assert!(read(&root, "src/a.rs").contains("use std::io::Write;"));
    assert!(read(&root, "src/b.rs").contains("use std::io::Write;"));
}

#[test]
fn a_moved_string_named_like_the_formatter_still_gets_fmt_write() {
    let root = repository(
        "f-moved",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::fmt::{self, Write};\n\n/// A point.\npub struct P(pub u32);\n\nimpl fmt::Display for P {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(f, \"{}\", self.0)\n    }\n}\n\nimpl P {\n    /// Renders.\n    #[must_use]\n    pub fn render(&self) -> String {\n        let mut f = String::new();\n        let _ = write!(f, \"<{}>\", self.0);\n        f\n    }\n}\n\n#[must_use]\npub fn keep() -> String {\n    let mut s = String::new();\n    let _ = write!(s, \"k\");\n    s\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "P", "src/b.rs"), "COMPLETE", true);
    assert!(read(&root, "src/b.rs").contains("use std::fmt::Write;"));
}

#[test]
fn a_formatters_inherent_write_str_does_not_carry_fmt_write() {
    let root = repository(
        "f-write-str",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::fmt::{self, Write};\n\n/// A point.\npub struct P(pub u32);\n\nimpl fmt::Display for P {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        f.write_str(\"p\")?;\n        write!(f, \"{}\", self.0)\n    }\n}\n\n#[must_use]\npub fn keep() -> String {\n    let mut s = String::new();\n    let _ = s.write_str(\"k\");\n    s\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "P", "src/b.rs"), "COMPLETE", true);
    assert!(!read(&root, "src/b.rs").contains("Write"));
    assert!(read(&root, "src/a.rs").contains("Write"));
}

// ---------------------------------------------------------------------------------------------
// Traits an associated call needs; traits the code left behind needs
// ---------------------------------------------------------------------------------------------

const MAKE_TRAIT: &str = "pub trait Make {\n    fn make() -> Self;\n    fn twice(&self) -> u32;\n}\n\nimpl Make for u32 {\n    fn make() -> Self {\n        7\n    }\n\n    fn twice(&self) -> u32 {\n        self * 2\n    }\n}\n";

#[test]
fn a_re_exported_trait_an_associated_call_needs_is_carried() {
    let root = repository(
        "assoc-reexport",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub mod prelude;\npub mod t;\n",
            ),
            ("src/t.rs", MAKE_TRAIT),
            ("src/prelude.rs", "pub use crate::t::Make;\n"),
            (
                "src/a.rs",
                "use crate::prelude::Make;\n\n#[must_use]\npub fn moved() -> u32 {\n    u32::make()\n}\n\n#[must_use]\npub fn keep() -> u32 {\n    u32::make() + 1\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "moved", "src/b.rs"), "COMPLETE", true);
    assert!(read(&root, "src/b.rs").contains("use crate::prelude::Make;"));
    assert!(read(&root, "src/a.rs").contains("use crate::prelude::Make;"));
}

#[test]
fn a_std_trait_an_associated_call_may_need_is_carried_with_a_doubt() {
    // `add` is also an inherent method (of pointers) and a common user method name: the trait
    // is carried, since a missing import breaks the build, and the plan says it may be unused.
    let root = repository(
        "assoc-add",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::ops::Add;\n\n#[must_use]\npub fn moved() -> u32 {\n    u32::add(1, 2)\n}\n\n#[must_use]\npub fn keep() -> u32 {\n    u32::add(3, 4)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let answer = rust_move_builds(&root, ("src/a.rs", "moved", "src/b.rs"), "PARTIAL", true);
    assert!(uncertain(&answer).contains("std::ops::Add"), "{answer:?}");
    assert!(read(&root, "src/b.rs").contains("use std::ops::Add;"));
    assert!(read(&root, "src/a.rs").contains("use std::ops::Add;"));
}

#[test]
fn the_old_file_keeps_a_re_exported_trait_its_method_calls_need() {
    let root = repository(
        "drop-reexport",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub mod prelude;\npub mod t;\n",
            ),
            ("src/t.rs", MAKE_TRAIT),
            ("src/prelude.rs", "pub use crate::t::Make;\n"),
            (
                "src/a.rs",
                "use crate::prelude::Make;\n\n#[must_use]\npub fn moved<T: Make>() -> T {\n    T::make()\n}\n\n#[must_use]\npub fn keep(x: u32) -> u32 {\n    x.twice()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "moved", "src/b.rs"), "COMPLETE", true);
    assert!(read(&root, "src/a.rs").contains("use crate::prelude::Make;"));
}

#[test]
fn the_old_file_keeps_a_std_trait_its_method_calls_may_need() {
    let root = repository(
        "drop-add",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::ops::Add;\n\n#[must_use]\npub fn moved<T: Add<Output = T>>(a: T, b: T) -> T {\n    a + b\n}\n\n#[must_use]\npub fn keep(x: u32) -> u32 {\n    x.add(1)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let answer = rust_move_builds(&root, ("src/a.rs", "moved", "src/b.rs"), "PARTIAL", true);
    assert!(uncertain(&answer).contains("std::ops::Add"), "{answer:?}");
    assert!(read(&root, "src/a.rs").contains("use std::ops::Add;"));
    assert!(read(&root, "src/b.rs").contains("use std::ops::Add;"));
}

// ---------------------------------------------------------------------------------------------
// Standard methods named like inherent ones: the trait is carried (a missing import breaks the
// build, an unused one only warns) and the plan is PARTIAL, saying the import may be unused
// ---------------------------------------------------------------------------------------------

#[test]
fn an_iterator_take_carries_io_read_only_with_a_doubt() {
    let root = repository(
        "unused-read",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::io::Read;\n\n#[must_use]\npub fn slurp(mut f: std::fs::File) -> String {\n    let mut s = String::new();\n    let _ = f.read_to_string(&mut s);\n    s\n}\n\n#[must_use]\npub fn firsts(v: &[u32]) -> Vec<u32> {\n    v.iter().take(2).copied().collect()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let answer = rust_move_builds(&root, ("src/a.rs", "firsts", "src/b.rs"), "PARTIAL", false);
    assert!(uncertain(&answer).contains("std::io::Read"), "{answer:?}");
    assert!(uncertain(&answer).contains("may be unused"), "{answer:?}");
}

#[test]
fn a_reader_take_gets_io_read_carried() {
    // The case the carried import exists for: `.take(..)` on a reader needs `io::Read`.
    let root = repository(
        "reader-take",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::io::Read;\n\n#[must_use]\npub fn head(f: std::fs::File) -> String {\n    let mut s = String::new();\n    let _ = f.take(4).read_to_string(&mut s);\n    s\n}\n\n#[must_use]\npub fn limited(f: std::fs::File) -> std::io::Take<std::fs::File> {\n    f.take(2)\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let answer = rust_move_builds(&root, ("src/a.rs", "limited", "src/b.rs"), "PARTIAL", true);
    assert!(uncertain(&answer).contains("std::io::Read"), "{answer:?}");
    assert!(read(&root, "src/b.rs").contains("use std::io::Read;"));
}

#[test]
fn str_lines_and_split_carry_buf_read_only_with_a_doubt() {
    let root = repository(
        "unused-bufread",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::io::BufRead;\n\n#[must_use]\npub fn count(r: std::io::BufReader<std::fs::File>) -> usize {\n    r.lines().count()\n}\n\n#[must_use]\npub fn words(s: &str) -> usize {\n    s.lines().count() + s.split(' ').count()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let answer = rust_move_builds(&root, ("src/a.rs", "words", "src/b.rs"), "PARTIAL", false);
    assert!(
        uncertain(&answer).contains("std::io::BufRead"),
        "{answer:?}"
    );
    assert!(uncertain(&answer).contains("may be unused"), "{answer:?}");
}

#[test]
fn a_trait_only_method_still_carries_its_trait() {
    let root = repository(
        "own-read",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::io::Read;\n\n#[must_use]\npub fn slurp(mut f: std::fs::File) -> String {\n    let mut s = String::new();\n    let _ = f.read_to_string(&mut s);\n    s\n}\n\n#[must_use]\npub fn first(v: &[u32]) -> Option<u32> {\n    v.first().copied()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "slurp", "src/b.rs"), "COMPLETE", true);
    assert!(read(&root, "src/b.rs").contains("use std::io::Read;"));
    assert!(!read(&root, "src/a.rs").contains("Read"));
}

#[test]
fn a_shared_method_left_behind_keeps_the_trait_in_the_old_file() {
    // `v.iter().take(2)` may or may not need `io::Read` without types: the import stays (at
    // worst unused), and the plan says so instead of claiming COMPLETE.
    let root = repository(
        "own-read-left",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "use std::io::Read;\n\n#[must_use]\npub fn slurp(mut f: std::fs::File) -> String {\n    let mut s = String::new();\n    let _ = f.read_to_string(&mut s);\n    s\n}\n\n#[must_use]\npub fn firsts(v: &[u32]) -> Vec<u32> {\n    v.iter().take(2).copied().collect()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let answer = rust_move_builds(&root, ("src/a.rs", "slurp", "src/b.rs"), "PARTIAL", false);
    assert!(uncertain(&answer).contains("std::io::Read"), "{answer:?}");
    assert!(read(&root, "src/b.rs").contains("use std::io::Read;"));
    assert!(read(&root, "src/a.rs").contains("use std::io::Read;"));
}

// ---------------------------------------------------------------------------------------------
// Names a local `macro_rules!` declares other than literally
// ---------------------------------------------------------------------------------------------

#[test]
fn a_name_declared_through_a_nested_local_macro_is_refused() {
    let root = repository(
        "macro-nested",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! inner {\n    () => {\n        pub const LIMIT: u32 = 5;\n    };\n}\n\nmacro_rules! outer {\n    () => {\n        inner!();\n    };\n}\n\nouter!();\n\n#[must_use]\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(details(&answer).contains("LIMIT"), "{answer:?}");
}

#[test]
fn a_name_a_local_macro_imports_is_refused() {
    let root = repository(
        "macro-use",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod consts;\n"),
            ("src/consts.rs", "pub const LIMIT: u32 = 5;\n"),
            (
                "src/a.rs",
                "macro_rules! bring {\n    () => {\n        use crate::consts::LIMIT;\n    };\n}\n\nbring!();\n\n#[must_use]\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(details(&answer).contains("LIMIT"), "{answer:?}");
}

#[test]
fn a_local_macro_invoking_a_foreign_macro_keeps_the_move_partial() {
    let root = repository(
        "macro-foreign-inside",
        &[
            (
                "src/lib.rs",
                "#[macro_use]\nmod m;\npub mod a;\npub mod b;\n",
            ),
            (
                "src/m.rs",
                "macro_rules! declare {\n    () => {\n        pub const LIMIT: u32 = 5;\n    };\n}\n",
            ),
            (
                "src/a.rs",
                "macro_rules! outer {\n    () => {\n        declare!();\n    };\n}\n\nouter!();\n\n#[must_use]\npub fn doubled() -> u32 {\n    LIMIT * 2\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "doubled", "src/b.rs");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(uncertain(&answer).contains("LIMIT"), "{answer:?}");
}

#[test]
fn prelude_traits_passed_to_an_item_macro_do_not_block() {
    let root = repository(
        "macro-prelude-args",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "macro_rules! check_traits {\n    ($t:ty: $($tr:ident),*) => {\n        const _: fn() = || {\n            fn assert<T: $($tr +)* ?Sized>() {}\n            assert::<$t>();\n        };\n    };\n}\n\n/// A point.\n#[derive(Clone, Debug)]\npub struct Point;\n\ncheck_traits!(Point: Clone, Send, Sync);\n\n/// Another.\n#[derive(Clone, Debug)]\npub struct Other;\n\nimpl Other {\n    /// Whether it can cross threads.\n    #[must_use]\n    pub fn sendable() -> bool {\n        fn check<T: Send + Sync>() {}\n        check::<Self>();\n        true\n    }\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "Other", "src/b.rs"), "COMPLETE", false);
}

// ---------------------------------------------------------------------------------------------
// A tuple index read on a value whose annotation names another type
// ---------------------------------------------------------------------------------------------

#[test]
fn a_plain_tuple_index_beside_a_tuple_struct_does_not_block() {
    let root = repository(
        "tuple-other",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "/// Wrapper.\npub struct W(u32);\n\nimpl W {\n    /// Reads.\n    #[must_use]\n    pub fn get(&self) -> u32 {\n        self.0\n    }\n}\n\n#[must_use]\npub fn sum(w: &W, pair: (u32, u32)) -> u32 {\n    pair.0 + w.get()\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    rust_move_builds(&root, ("src/a.rs", "sum", "src/b.rs"), "COMPLETE", false);
}

#[test]
fn a_tuple_index_on_a_value_annotated_with_the_tuple_struct_is_blocked() {
    let root = repository(
        "tuple-own",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "/// Wrapper.\npub struct W(u32);\n\n#[must_use]\npub fn sum(w: &W, pair: (u32, u32)) -> u32 {\n    pair.0 + w.0\n}\n",
            ),
            ("src/b.rs", B_PLAIN),
        ],
    );
    let (answer, _) = plan(&root, "src/a.rs", "sum", "src/b.rs");
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert!(details(&answer).contains("W::0"), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// JavaScript: writes to an imported binding, and locals of the moved function
// ---------------------------------------------------------------------------------------------

#[test]
fn a_parenthesized_write_to_an_imported_let_is_blocked() {
    for (index, write) in [
        "(counter) = 0;",
        "((counter)) += 1;",
        "(counter)++;",
        "[(counter)] = [1];",
        "for ((counter) of [1, 2]) {}",
    ]
    .iter()
    .enumerate()
    {
        let source = format!(
            "export let counter = 3;\n\nexport function bump() {{\n  return counter;\n}}\n\nexport function reset() {{\n  {write}\n  return counter;\n}}\n"
        );
        let root = repository(
            &format!("js-paren-{index}"),
            &[
                ("src/a.mjs", &source),
                ("src/b.mjs", JS_B),
                (
                    "src/main.mjs",
                    "import { bump, reset } from './a.mjs';\nconsole.log(bump(), reset());\n",
                ),
            ],
        );
        let (answer, _) = plan(&root, "src/a.mjs", "reset", "src/b.mjs");
        assert_eq!(status(&answer), "BLOCKED", "{write}: {answer:?}");
        assert!(details(&answer).contains("counter"), "{write}: {answer:?}");
    }
}

#[test]
fn a_class_field_or_parameter_default_named_like_the_let_is_no_write() {
    for (index, body) in [
        "  class K {\n    counter = 0;\n  }\n  console.log(new K().counter);",
        "  function inner(counter = 1) {\n    return counter;\n  }\n  console.log(inner());",
    ]
    .iter()
    .enumerate()
    {
        let source = format!(
            "export let counter = 3;\n\nexport function bump() {{\n  return counter;\n}}\n\nexport function reset() {{\n{body}\n  return counter;\n}}\n"
        );
        let root = repository(
            &format!("js-let-local-{index}"),
            &[
                ("src/a.mjs", &source),
                ("src/b.mjs", JS_B),
                (
                    "src/main.mjs",
                    "import { bump, reset } from './a.mjs';\nconsole.log(bump(), reset());\n",
                ),
            ],
        );
        script_move_runs(&root, ("src/a.mjs", "reset", "src/b.mjs"), "src/main.mjs");
    }
}

#[test]
fn a_named_function_expression_does_not_hide_the_sibling_of_that_name() {
    let root = repository(
        "js-fn-expr",
        &[
            (
                "src/a.mjs",
                "export function arm() {\n  return 1;\n}\n\nexport function moved(x) {\n  const f = function arm() {\n    return x;\n  };\n  return f() + arm();\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { moved } from './a.mjs';\nconsole.log(moved(5));\n",
            ),
        ],
    );
    script_move_runs(&root, ("src/a.mjs", "moved", "src/b.mjs"), "src/main.mjs");
    assert!(read(&root, "src/b.mjs").contains("import { arm } from './a.mjs';"));
}

#[test]
fn a_named_class_expression_does_not_hide_the_sibling_of_that_name() {
    let root = repository(
        "js-class-expr",
        &[
            (
                "src/a.mjs",
                "export class Helper {\n  value() {\n    return 1;\n  }\n}\n\nexport function moved() {\n  const Local = class Helper {\n    value() {\n      return 10;\n    }\n  };\n  return new Local().value() + new Helper().value();\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { moved } from './a.mjs';\nconsole.log(moved());\n",
            ),
        ],
    );
    script_move_runs(&root, ("src/a.mjs", "moved", "src/b.mjs"), "src/main.mjs");
    assert!(read(&root, "src/b.mjs").contains("import { Helper } from './a.mjs';"));
}

#[test]
fn a_binding_exported_under_an_alias_is_imported_by_that_alias() {
    let root = repository(
        "js-alias-export",
        &[
            (
                "src/a.mjs",
                "let counter = 3;\nexport { counter as count };\n\nexport function peek() {\n  return counter + 1;\n}\n",
            ),
            ("src/b.mjs", JS_B),
            (
                "src/main.mjs",
                "import { count, peek } from './a.mjs';\nconsole.log(count, peek());\n",
            ),
        ],
    );
    script_move_runs(&root, ("src/a.mjs", "peek", "src/b.mjs"), "src/main.mjs");
    assert!(read(&root, "src/b.mjs").contains("import { count as counter } from './a.mjs';"));
}

// ---------------------------------------------------------------------------------------------
// TypeScript NodeNext: `./a.js` names `a.ts` on new import lines too
// ---------------------------------------------------------------------------------------------

#[test]
fn new_imports_follow_the_node_next_js_specifier_convention() {
    let root = repository(
        "ts-nodenext",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export function g(): number {\n  return 2;\n}\n\nexport function f(): number {\n  return g() + 1;\n}\n\nexport function h(): number {\n  return f();\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
            (
                "src/main.ts",
                "import { f, h } from './a.js';\nconsole.log(f() + h());\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.ts", "f", "src/b.ts");
    // a.ts keeps calling `f` and b.ts now calls `g`: the move creates the import cycle
    // a.ts -> b.ts -> a.ts. Only functions cross it, used after loading, so it is planned, but
    // PARTIAL and named.
    assert_cycle_is_partial(&answer, "src/a.ts -> src/b.ts -> src/a.ts");
    apply(&state, &answer);
    let (a, b, main) = (
        read(&root, "src/a.ts"),
        read(&root, "src/b.ts"),
        read(&root, "src/main.ts"),
    );
    assert!(a.contains("from './b.js';"), "{a}");
    assert!(b.contains("from './a.js';"), "{b}");
    assert!(main.contains("'./b.js'"), "{main}");
    assert!(
        !format!("{a}{b}{main}").contains(".ts'"),
        "{a}\n{b}\n{main}"
    );
}

#[test]
fn the_old_files_own_node_next_imports_set_the_convention() {
    // Only the old file imports anything (`./c.js` for `c.ts`): the destination, which has no
    // import of its own, and the old file's new import line both follow it.
    let root = repository(
        "ts-nodenext-origin",
        &[
            ("package.json", PACKAGE),
            (
                "src/c.ts",
                "export function g(): number {\n  return 2;\n}\n",
            ),
            (
                "src/a.ts",
                "import { g } from './c.js';\n\nexport function f(): number {\n  return g() + 1;\n}\n\nexport function h(): number {\n  return f() + g();\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.ts", "f", "src/b.ts");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    apply(&state, &answer);
    let (a, b) = (read(&root, "src/a.ts"), read(&root, "src/b.ts"));
    assert!(a.contains("from './b.js';"), "{a}");
    assert!(b.contains("from './c.js';"), "{b}");
    assert!(!format!("{a}{b}").contains(".ts'"), "{a}\n{b}");
}

#[test]
fn a_repository_writing_ts_extensions_keeps_them_on_new_imports() {
    let root = repository(
        "ts-allow-ts",
        &[
            ("package.json", PACKAGE),
            (
                "src/a.ts",
                "export function g(): number {\n  return 2;\n}\n\nexport function f(): number {\n  return g() + 1;\n}\n\nexport function h(): number {\n  return f();\n}\n",
            ),
            (
                "src/b.ts",
                "export function other(): number {\n  return 0;\n}\n",
            ),
            (
                "src/main.ts",
                "import { f, h } from './a.ts';\nconsole.log(f() + h());\n",
            ),
        ],
    );
    let (answer, state) = plan(&root, "src/a.ts", "f", "src/b.ts");
    assert_cycle_is_partial(&answer, "src/a.ts -> src/b.ts -> src/a.ts");
    apply(&state, &answer);
    let (a, b) = (read(&root, "src/a.ts"), read(&root, "src/b.ts"));
    assert!(a.contains("from './b.ts';"), "{a}");
    assert!(b.contains("from './a.ts';"), "{b}");
}

/// A move whose import cycle carries only functions used after loading: `WOULD_VIOLATE`,
/// `PARTIAL`, the cycle listed, warned about and named by `next`.
fn assert_cycle_is_partial(answer: &Value, cycle: &str) {
    assert_eq!(
        answer.get("verdict").and_then(Value::as_str),
        Some("WOULD_VIOLATE"),
        "{answer:?}"
    );
    assert_eq!(completeness(answer), "PARTIAL", "{answer:?}");
    let next = answer
        .get("next")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(next.contains(cycle), "{next}");
    assert!(
        format!("{:?}", answer.get("uncertainReferences")).contains("IMPORT_CYCLE"),
        "{answer:?}"
    );
    assert!(
        format!("{:?}", answer.get("warnings")).contains(&format!("IMPORT_CYCLE: {cycle}")),
        "{answer:?}"
    );
}
