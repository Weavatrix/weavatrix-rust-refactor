//! Adversarial checks of method, associated-function and module renames.
//!
//! Each case is a near variant of the reported gaps that the rename has to get right: a path the
//! repair resolves (another file's `impl`, a block-level `use`, `super::`, a function pointer, a
//! macro argument, `Self` inside a trait impl or a nested module), a site it must leave alone
//! (`<Type as Trait>::name`, a same-named type elsewhere), or a refusal it must keep (a trait
//! default method or an interface of the same name, an opaque macro argument, a rebound
//! namespace). Applied plans are checked by comparing whole files.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

const PACKAGE: (&str, &str) = ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n");

/// One requested rename: the symbol's name, its file, optionally its line, and the new name.
type Request<'a> = (&'a str, &'a str, Option<u32>, &'a str);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-p0brn-{}-{name}", std::process::id()));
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
    if rust && !files.iter().any(|(path, _)| *path == "Cargo.toml") {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    root
}

fn id_of(state: &RepositoryState, name: &str, file: &str, line: Option<u32>) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node.span.as_ref().is_some_and(|span| {
                    span.file.replace('\\', "/") == file
                        && line.is_none_or(|wanted| span.start.line == wanted)
                })
        })
        .map_or_else(
            || panic!("{name} in {file} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

/// Previews the renames (one through `rename_symbol`, or a batch) and, when `apply` is set,
/// applies the preview's token. Returns the fixture root and the preview answer.
fn run(
    name: &str,
    files: &[(&str, &str)],
    renames: &[Request<'_>],
    batch: bool,
    apply: bool,
) -> (PathBuf, Value) {
    let root = fixture(name, files);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let entries = renames
        .iter()
        .map(|(symbol, file, line, new_name)| {
            json!({"symbol": id_of(&state, symbol, file, *line), "new_name": *new_name})
        })
        .collect::<Vec<_>>();
    let (tool, mut arguments) = if batch {
        ("rename_related_symbols", json!({"renames": entries}))
    } else {
        (
            "rename_symbol",
            entries.first().cloned().expect("one rename"),
        )
    };
    let answer = session.call(&state, tool, &arguments).expect("tool");
    if apply {
        let token = answer
            .get("confirmToken")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no token to apply: {answer:?}"))
            .to_owned();
        if let Some(object) = arguments.as_object_mut() {
            object.insert("mode".to_owned(), json!("apply"));
            object.insert("confirm_token".to_owned(), json!(token));
        }
        let applied = session.call(&state, tool, &arguments).expect("tool");
        assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    }
    (root, answer)
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A plan whose only open sites are method calls renamed by the method's name alone. Such a call
/// is `LEXICAL_EXACT`, so the evidence labels keep the plan `PARTIAL`, warn
/// `METHOD_CALLS_MATCHED_BY_UNIQUE_NAME` and list each of those calls; nothing else is open.
fn open_only_for_calls_by_name(answer: &Value) -> bool {
    let listed = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let open = listed("uncertainReferences");
    answer.get("completeness").and_then(Value::as_str) == Some("PARTIAL")
        && listed("warnings")
            .iter()
            .any(|warning| warning.as_str() == Some("METHOD_CALLS_MATCHED_BY_UNIQUE_NAME"))
        && !open.is_empty()
        && open.iter().all(|entry| {
            entry.get("kind").and_then(Value::as_str) == Some("METHOD_CALL_MATCHED_BY_NAME")
        })
}
fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("readable")
}

/// The (file, line, form) of every uncertain reference.
fn listed(answer: &Value) -> Vec<(String, u64, String)> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            (
                entry
                    .get("file")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                entry.get("line").and_then(Value::as_u64).unwrap_or(0),
                entry
                    .get("form")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect()
}

/// A refusal plans nothing an agent could apply.
fn assert_refused_without_a_plan(answer: &Value) {
    assert!(answer.get("plan").is_none(), "{answer:?}");
    assert!(answer.get("confirmToken").is_none(), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// Associated functions: path shapes the repair resolves.
// ---------------------------------------------------------------------------------------------

/// The `impl` lives in another file than its type (`impl crate::a::Maker`), and the callers name
/// the type through a `use` inside a function body, once plainly and once under an alias. Every
/// call is renamed and the plan is complete.
#[test]
fn an_impl_in_another_file_is_reached_through_block_level_uses() {
    let c = "pub fn go() -> u8 {\n    use crate::a::Maker;\n    Maker::make_one().0\n}\n\npub fn again() -> u8 {\n    use crate::a::Maker as M;\n    M::make_one().0\n}\n";
    let b = "impl crate::a::Maker {\n    pub fn make_one() -> Self {\n        crate::a::Maker(1)\n    }\n}\n";
    let (root, answer) = run(
        "block-use",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub struct Maker(pub u8);\n"),
            ("src/b.rs", b),
            ("src/c.rs", c),
        ],
        &[("make_one", "src/b.rs", None, "build_one")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(read(&root, "src/b.rs"), b.replace("make_one", "build_one"));
    assert_eq!(read(&root, "src/c.rs"), c.replace("make_one", "build_one"));
}

/// Two types are both called `Maker` and both have `make_one`. Only the paths through the renamed
/// one change: `crate::a::Maker::make_one` does, the imported `b::Maker::make_one` does not.
#[test]
fn a_same_named_type_elsewhere_keeps_its_function() {
    let a = "pub struct Maker(pub u8);\n\nimpl Maker {\n    pub fn make_one() -> Self {\n        Maker(1)\n    }\n}\n";
    let b = a.replace("Maker(1)", "Maker(2)");
    let c = "use crate::b::Maker;\n\npub fn go() -> u8 {\n    Maker::make_one().0 + crate::a::Maker::make_one().0\n}\n";
    let (root, answer) = run(
        "two-makers",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", a),
            ("src/b.rs", b.as_str()),
            ("src/c.rs", c),
        ],
        &[("make_one", "src/a.rs", None, "build_one")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(read(&root, "src/a.rs"), a.replace("make_one", "build_one"));
    assert_eq!(read(&root, "src/b.rs"), b);
    assert_eq!(
        read(&root, "src/c.rs"),
        "use crate::b::Maker;\n\npub fn go() -> u8 {\n    Maker::make_one().0 + crate::a::Maker::build_one().0\n}\n"
    );
}

/// `super::Maker::make_one()` from a nested module, a function pointer `Maker::make_one`, a call in
/// a closure, in `println!` and in `vec!` are all paths through the owning type.
#[test]
fn super_paths_function_pointers_and_macro_arguments_are_renamed() {
    let a = "pub struct Maker(pub u8);\n\nimpl Maker {\n    pub fn make_one() -> Self {\n        Maker(1)\n    }\n}\n\npub mod inner {\n    pub fn go() -> super::Maker {\n        super::Maker::make_one()\n    }\n}\n";
    let b = "use crate::a::Maker;\n\npub fn go() -> Vec<Maker> {\n    let f: fn() -> Maker = Maker::make_one;\n    let v: Vec<Maker> = (0..2).map(|_| Maker::make_one()).collect();\n    println!(\"{:?}\", Maker::make_one().0);\n    let _ = v;\n    vec![f(), Maker::make_one()]\n}\n";
    let (root, answer) = run(
        "super-fnptr",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", a),
            ("src/b.rs", b),
        ],
        &[("make_one", "src/a.rs", None, "build_one")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(read(&root, "src/a.rs"), a.replace("make_one", "build_one"));
    assert_eq!(read(&root, "src/b.rs"), b.replace("make_one", "build_one"));
}

/// `<Maker as Build>::make_one()` names the trait's function, so it is left alone while the
/// inherent `Maker::make_one()` beside it is renamed.
#[test]
fn a_trait_qualified_path_keeps_the_trait_function() {
    let a = "pub trait Build {\n    fn make_one() -> Self;\n}\n\npub struct Maker(pub u8);\n\nimpl Maker {\n    pub fn make_one() -> Self {\n        Maker(1)\n    }\n}\n\nimpl Build for Maker {\n    fn make_one() -> Self {\n        Maker(2)\n    }\n}\n";
    let b = "use crate::a::{Build, Maker};\n\npub fn go() -> u8 {\n    Maker::make_one().0 + <Maker as Build>::make_one().0\n}\n";
    let (root, answer) = run(
        "as-trait",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", a),
            ("src/b.rs", b),
        ],
        &[("make_one", "src/a.rs", Some(8), "build_one")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        a.replacen("pub fn make_one", "pub fn build_one", 1)
    );
    assert_eq!(
        read(&root, "src/b.rs"),
        "use crate::a::{Build, Maker};\n\npub fn go() -> u8 {\n    Maker::build_one().0 + <Maker as Build>::make_one().0\n}\n"
    );
}

/// CRLF line endings and a last item with no trailing newline, for an associated function and for
/// a method whose call is split across lines and sits in a `format!` argument.
#[test]
fn crlf_files_without_a_final_newline_are_renamed_exactly() {
    let a = "pub struct Risk(pub u8);\r\n\r\nimpl Risk {\r\n    pub fn blocking_now(&self) -> bool {\r\n        self.0 > 2\r\n    }\r\n\r\n    pub fn make_risk() -> Self {\r\n        Risk(1)\r\n    }\r\n}";
    let b = "use crate::a::Risk;\r\n\r\npub fn go() -> bool {\r\n    let r = Risk::make_risk();\r\n    let s = format!(\"{}\", r.blocking_now());\r\n    r\r\n        .blocking_now()\r\n        && s.is_empty()\r\n}";
    let files = [
        ("src/lib.rs", "pub mod a;\r\npub mod b;\r\n"),
        ("src/a.rs", a),
        ("src/b.rs", b),
    ];
    let (root, answer) = run(
        "crlf-method",
        &files,
        &[("blocking_now", "src/a.rs", None, "blocks_now")],
        false,
        true,
    );
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        a.replace("blocking_now", "blocks_now")
    );
    assert_eq!(
        read(&root, "src/b.rs"),
        b.replace("blocking_now", "blocks_now")
    );
    let (root, answer) = run(
        "crlf-assoc",
        &files,
        &[("make_risk", "src/a.rs", None, "new_risk")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(read(&root, "src/a.rs"), a.replace("make_risk", "new_risk"));
    assert_eq!(read(&root, "src/b.rs"), b.replace("make_risk", "new_risk"));
}

// ---------------------------------------------------------------------------------------------
// Methods: `Self` and dot calls.
// ---------------------------------------------------------------------------------------------

/// `Self::blocking_now(self)` inside `impl Display for Risk` and inside an `impl super::Risk`
/// nested in an inline module, and a dot call there, are all the renamed method.
#[test]
fn self_paths_in_a_trait_impl_and_a_nested_impl_are_the_method() {
    let a = "pub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn blocking_now(&self) -> bool {\n        self.0 > 2\n    }\n}\n\nimpl std::fmt::Display for Risk {\n    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n        write!(f, \"{}\", Self::blocking_now(self))\n    }\n}\n\nmod inner {\n    impl super::Risk {\n        pub fn twice(&self) -> bool {\n            Self::blocking_now(self) && self.blocking_now()\n        }\n    }\n}\n";
    let (root, answer) = run(
        "self-paths",
        &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", a)],
        &[("blocking_now", "src/a.rs", None, "blocks_now")],
        false,
        true,
    );
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        a.replace("blocking_now", "blocks_now")
    );
}

/// Two unique methods swapped in one batch: each call follows its own method.
#[test]
fn a_batch_swaps_two_methods_and_their_calls() {
    let a = "pub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn alpha_go(&self) -> u8 {\n        1\n    }\n\n    pub fn beta_go(&self) -> u8 {\n        2\n    }\n}\n";
    let b = "use crate::a::Risk;\n\npub fn go(r: &Risk) -> u8 {\n    r.alpha_go() * 10 + r.beta_go()\n}\n";
    let (root, answer) = run(
        "swap",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", a),
            ("src/b.rs", b),
        ],
        &[
            ("alpha_go", "src/a.rs", None, "beta_go"),
            ("beta_go", "src/a.rs", None, "alpha_go"),
        ],
        true,
        true,
    );
    assert_eq!(status(&answer), "PREVIEW_OK", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/a.rs"),
        "pub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn beta_go(&self) -> u8 {\n        1\n    }\n\n    pub fn alpha_go(&self) -> u8 {\n        2\n    }\n}\n"
    );
    assert_eq!(
        read(&root, "src/b.rs"),
        "use crate::a::Risk;\n\npub fn go(r: &Risk) -> u8 {\n    r.beta_go() * 10 + r.alpha_go()\n}\n"
    );
}

/// A new name the type already answers to — in the same `impl`, in another `impl` block, or
/// through a trait it implements — is a conflict, not a plan.
#[test]
fn a_method_name_the_type_already_has_is_a_conflict() {
    let user = (
        "src/b.rs",
        "use crate::a::Risk;\n\npub fn go(r: &Risk) -> u8 {\n    r.alpha_go()\n}\n",
    );
    let cases = [
        "pub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn alpha_go(&self) -> u8 {\n        1\n    }\n\n    pub fn beta_go(&self) -> u8 {\n        2\n    }\n}\n",
        "pub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn alpha_go(&self) -> u8 {\n        1\n    }\n}\n\nimpl Risk {\n    pub fn beta_go(&self) -> u8 {\n        2\n    }\n}\n",
        "pub trait Gate {\n    fn beta_go(&self) -> u8;\n}\n\npub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn alpha_go(&self) -> u8 {\n        1\n    }\n}\n\nimpl Gate for Risk {\n    fn beta_go(&self) -> u8 {\n        2\n    }\n}\n",
    ];
    for (index, a) in cases.iter().enumerate() {
        let (_, answer) = run(
            &format!("taken-{index}"),
            &[
                ("src/lib.rs", "pub mod a;\npub mod b;\n"),
                ("src/a.rs", *a),
                user,
            ],
            &[("alpha_go", "src/a.rs", None, "beta_go")],
            false,
            false,
        );
        assert_eq!(status(&answer), "CONFLICT", "case {index}: {answer:?}");
        assert_refused_without_a_plan(&answer);
    }
}

/// Another type answers to `.greet_all()` through a trait's default method, or a trait implemented
/// for `String` declares `shout_loud`: a dot call of either name cannot be attributed by the name,
/// so the rename is refused with the calls counted.
#[test]
fn a_trait_method_of_the_same_name_blocks_a_method_rename() {
    let default = [
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod t;\n"),
        (
            "src/t.rs",
            "pub trait Greeter {\n    fn greet_all(&self) -> u8 {\n        1\n    }\n}\n\npub struct Other;\n\nimpl Greeter for Other {}\n",
        ),
        (
            "src/a.rs",
            "pub struct Owner;\n\nimpl Owner {\n    pub fn greet_all(&self) -> u8 {\n        2\n    }\n}\n",
        ),
        (
            "src/b.rs",
            "use crate::a::Owner;\nuse crate::t::{Greeter, Other};\n\npub fn go() -> u8 {\n    Owner.greet_all() + Other.greet_all()\n}\n",
        ),
    ];
    let (_, answer) = run(
        "trait-default",
        &default,
        &[("greet_all", "src/a.rs", None, "welcome_all")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
    assert_eq!(answer.get("callSites").and_then(Value::as_u64), Some(2));
    let required = [
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod t;\n"),
        (
            "src/t.rs",
            "pub trait Shout {\n    fn shout_loud(&self) -> String;\n}\n\nimpl Shout for String {\n    fn shout_loud(&self) -> String {\n        self.to_uppercase()\n    }\n}\n",
        ),
        (
            "src/a.rs",
            "pub struct Owner;\n\nimpl Owner {\n    pub fn shout_loud(&self) -> String {\n        String::new()\n    }\n}\n",
        ),
        (
            "src/b.rs",
            "use crate::a::Owner;\nuse crate::t::Shout;\n\npub fn go() -> String {\n    Owner.shout_loud() + &String::from(\"x\").shout_loud()\n}\n",
        ),
    ];
    let (_, answer) = run(
        "trait-required",
        &required,
        &[("shout_loud", "src/a.rs", None, "yell")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_eq!(
        answer.get("callProof").and_then(Value::as_str),
        Some("DECLARED_ELSEWHERE"),
        "{answer:?}"
    );
}

/// A path inside a macro call whose arguments are not expressions may expand to anything, so it is
/// not claimed; it is listed, and the rename refuses to leave it calling the old name.
#[test]
fn a_path_in_an_opaque_macro_argument_blocks_an_associated_function_rename() {
    let b = "use crate::a::Risk;\n\nmacro_rules! pair {\n    ($k:ident => $v:expr) => {\n        (stringify!($k), $v)\n    };\n}\n\npub fn go() -> u8 {\n    let r = Risk::make_risk();\n    let p = pair!(x => Risk::make_risk());\n    r.0 + (p.1).0\n}\n";
    let (_, answer) = run(
        "opaque-macro",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            (
                "src/a.rs",
                "pub struct Risk(pub u8);\n\nimpl Risk {\n    pub fn make_risk() -> Self {\n        Risk(1)\n    }\n}\n",
            ),
            ("src/b.rs", b),
        ],
        &[("make_risk", "src/a.rs", None, "new_risk")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
    assert!(
        listed(&answer).contains(&("src/b.rs".to_owned(), 11, "PATH".to_owned())),
        "{answer:?}"
    );
}

/// An inline `mod helpers { .. }` is refused like a file module.
#[test]
fn an_inline_rust_module_is_not_supported() {
    let (_, answer) = run(
        "inline-mod",
        &[(
            "src/lib.rs",
            "pub mod helpers {\n    pub fn one() -> u8 {\n        1\n    }\n}\n\npub fn go() -> u8 {\n    helpers::one()\n}\n",
        )],
        &[("helpers", "src/lib.rs", None, "utils")],
        false,
        false,
    );
    assert_eq!(status(&answer), "NOT_SUPPORTED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
}

// ---------------------------------------------------------------------------------------------
// Scripts.
// ---------------------------------------------------------------------------------------------

/// A TSX file with CRLF endings: calls in a template literal, in a JSX attribute and an optional
/// call in JSX children are all renamed with the unique method.
#[test]
fn tsx_template_jsx_and_optional_calls_of_a_unique_method_are_renamed() {
    let tsx = "export class Box {\r\n  unwrapBox(x: number): number {\r\n    return x + 1\r\n  }\r\n}\r\n\r\nexport const label = `v=${new Box().unwrapBox(1)}`\r\nexport const view = <div onClick={() => new Box().unwrapBox(2)}>{new Box()?.unwrapBox?.(3)}</div>\r\n";
    let (root, answer) = run(
        "tsx-calls",
        &[PACKAGE, ("src/box.tsx", tsx)],
        &[("unwrapBox", "src/box.tsx", None, "openBox")],
        false,
        true,
    );
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "src/box.tsx"),
        tsx.replace("unwrapBox", "openBox")
    );
}

/// An interface declaring the same method makes `o.unwrapBox(1)` unattributable: refused.
#[test]
fn a_typescript_interface_of_the_same_method_blocks_the_rename() {
    let (_, answer) = run(
        "ts-interface",
        &[
            PACKAGE,
            (
                "src/box.ts",
                "export interface Openable {\n  unwrapBox(x: number): number\n}\n\nexport class Box implements Openable {\n  unwrapBox(x: number): number {\n    return x + 1\n  }\n}\n\nexport function go(o: Openable) {\n  return o.unwrapBox(1)\n}\n",
            ),
        ],
        &[("unwrapBox", "src/box.ts", Some(6), "openBox")],
        false,
        false,
    );
    assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
    assert_refused_without_a_plan(&answer);
}

/// Namespace imports: of the declaring module and of a barrel that star-re-exports it, members are
/// renamed (a call and a bare reference). A file where the namespace's name is also a parameter,
/// one where a `for (const pack of ..)` rebinds it, and a namespace of another module that declares
/// its own `packRecords` are not edited, and their sites are listed.
#[test]
fn namespace_import_members_follow_the_module_and_stop_where_rebound() {
    let direct = "import * as pack from './pack.mjs'\n\nexport const viaNamespace = pack.packRecords(1)\nexport const ref = pack.packRecords\n";
    let barrelled = "import * as barrel from './barrel.mjs'\n\nexport const viaBarrel = barrel.packRecords(2)\n";
    let parameter = "import * as pack from './pack.mjs'\n\nexport function f(pack) {\n  return pack.packRecords\n}\nexport const top = pack.packRecords(3)\n";
    let foreign = "import * as other from './other.mjs'\n\nexport const o = other.packRecords(4)\n";
    let rebound = "import * as pack from './pack.mjs'\n\nexport function g() {\n  for (const pack of [{ packRecords: (x) => x }]) {\n    return pack.packRecords(1)\n  }\n}\nexport const top = pack.packRecords(3)\n";
    let (root, answer) = run(
        "namespaces",
        &[
            PACKAGE,
            (
                "src/pack.mjs",
                "export function packRecords(x) {\n  return [x]\n}\n",
            ),
            ("src/barrel.mjs", "export * from './pack.mjs'\n"),
            ("src/a.mjs", direct),
            ("src/b.mjs", barrelled),
            ("src/c.mjs", parameter),
            ("src/d.mjs", foreign),
            ("src/e.mjs", rebound),
            (
                "src/other.mjs",
                "export function packRecords(x) {\n  return x\n}\n",
            ),
        ],
        &[("packRecords", "src/pack.mjs", None, "bundleRecords")],
        false,
        true,
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert_eq!(
        read(&root, "src/a.mjs"),
        direct.replace("packRecords", "bundleRecords")
    );
    assert_eq!(
        read(&root, "src/b.mjs"),
        barrelled.replace("packRecords", "bundleRecords")
    );
    assert_eq!(read(&root, "src/c.mjs"), parameter);
    assert_eq!(read(&root, "src/d.mjs"), foreign);
    assert_eq!(read(&root, "src/e.mjs"), rebound);
    let sites = listed(&answer);
    for (file, line) in [("src/c.mjs", 6), ("src/d.mjs", 3), ("src/e.mjs", 8)] {
        assert!(
            sites.iter().any(|(at, row, _)| at == file && *row == line),
            "{file}:{line} is not listed: {sites:?}"
        );
    }
}

/// Python: calls inside an f-string and a `super()` call from a subclass are the method's.
#[test]
fn python_fstring_and_super_calls_are_renamed() {
    let counter = "class Counter:\n    def __init__(self):\n        self.n = 0\n\n    def bump_up(self):\n        self.n += 1\n        return self.n\n\n\nclass Child(Counter):\n    def go(self):\n        return super().bump_up() + self.bump_up()\n\n\ndef use_counter():\n    c = Counter()\n    return f\"{c.bump_up()} and {c.bump_up()!r}\"\n";
    let (root, answer) = run(
        "py-fstring",
        &[("pkg/__init__.py", ""), ("pkg/counter.py", counter)],
        &[("bump_up", "pkg/counter.py", None, "increment")],
        false,
        true,
    );
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    assert_eq!(
        read(&root, "pkg/counter.py"),
        counter.replace("bump_up", "increment")
    );
}
