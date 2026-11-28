//! `bulk_replace` at the edges a second, independent verification found: which Rust strings
//! are format strings, JSX text, files that do not lex, batches whose replacement matches the
//! pattern again, files outside the index (dot-directories, `.gitignore` negations, Latin-1
//! text), a child repository's tool state, and an empty `${}` in the replacement.
//!
//! Each test failed before the repair; the plan it now checks is either right or says it is
//! not complete.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn fixture(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-bulkedge-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    for (path, contents) in files {
        let target = root.join(path);
        fs::create_dir_all(target.parent().expect("parent")).expect("directories");
        fs::write(target, contents).expect("source");
    }
    root
}

fn text_fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let bytes = files
        .iter()
        .map(|(path, contents)| (*path, contents.as_bytes()))
        .collect::<Vec<_>>();
    fixture(name, &bytes)
}

fn call(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::new(true)
        .call(engine.state(), "bulk_replace", arguments)
        .expect("declared tool")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn with(arguments: &Value, key: &str, value: Value) -> Value {
    let mut extended = arguments.clone();
    if let Some(object) = extended.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
    extended
}

/// `(file, line, context)` of every listed occurrence, sorted.
fn sites(value: &Value) -> Vec<(String, u64, String)> {
    let mut found = value
        .get("occurrences")
        .and_then(Value::as_array)
        .map(|listed| {
            listed
                .iter()
                .map(|occurrence| {
                    (
                        text(occurrence, "file").to_owned(),
                        number(occurrence, "line").unwrap_or_default(),
                        text(occurrence, "context").to_owned(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    found.sort();
    found
}

fn lines_in(value: &Value, file: &str) -> Vec<u64> {
    sites(value)
        .into_iter()
        .filter(|(path, _, _)| path == file)
        .map(|(_, line, _)| line)
        .collect()
}

/// The `file` of every entry under `key`.
fn files_under(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| text(entry, "file").to_owned())
        .collect()
}

fn warned(value: &Value, warning: &str) -> bool {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .is_some_and(|warnings| warnings.iter().any(|each| each.as_str() == Some(warning)))
}

fn plan_everything(root: &Path, arguments: &Value) -> Value {
    let preview = call(root, arguments);
    let total = number(&preview, "total").unwrap_or_default();
    call(root, &with(arguments, "expected_count", json!(total)))
}

fn planned_files(planned: &Value) -> Vec<String> {
    planned
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|file| text(file, "path").to_owned())
        .collect()
}

fn apply(root: &Path, planned: &Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let session = RefactorSession::new(true);
    let plan = planned.get("plan").expect("plan").clone();
    let checked = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan.clone()}),
        )
        .expect("declared tool");
    assert_eq!(text(&checked, "status"), "PREVIEW_OK", "{checked:?}");
    let token = text(&checked, "confirmToken").to_owned();
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).expect("source")
}

const WIDGET: &str = "\\bwidget\\b";

fn widget_to_gadget() -> Value {
    json!({"pattern": WIDGET, "replacement": "gadget", "literal": false})
}

// ------------------------------------------------------------------------------------------
// Rust format strings
// ------------------------------------------------------------------------------------------

// A string *argument* of a macro is a value, not a format string: the second argument of
// `format!("{}", "{widget}")`, the expected value of `assert_eq!(label, "{widget}")`, an element
// of `vec!["{widget}"]`. A code-only replace leaves them and edits only the real capture.
#[test]
fn a_plain_string_argument_inside_a_macro_is_not_rewritten_in_code_mode() {
    let source = concat!(
        "pub fn show(widget: u32) -> String {\n",
        "    let label = format!(\"{}\", \"{widget}\");\n",
        "    assert_eq!(label, \"{widget}\");\n",
        "    let names = vec![\"{widget}\"];\n",
        "    format!(\"{widget}{label}{}\", names.len())\n",
        "}\n",
    );
    let root = text_fixture("macroargs", &[("src/lib.rs", source)]);
    let found = call(&root, &widget_to_gadget());
    assert_eq!(
        lines_in(&found, "src/lib.rs"),
        vec![1, 5],
        "only the parameter and the real format capture are code: {found:?}"
    );
    let planned = plan_everything(&root, &widget_to_gadget());
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let after = read(&root, "src/lib.rs");
    assert!(after.contains("format!(\"{}\", \"{widget}\")"), "{after}");
    assert!(after.contains("assert_eq!(label, \"{widget}\")"), "{after}");
    assert!(after.contains("vec![\"{widget}\"]"), "{after}");
    assert!(after.contains("format!(\"{gadget}{label}{}\""), "{after}");
}

// A `{name}` in a string handed to a macro this scan does not know may be a capture or text.
// It is neither edited nor skipped silently: the plan is PARTIAL and names the site, and
// include_trivia lists it for an explicit choice.
#[test]
fn a_string_in_an_unknown_macro_is_reported_not_guessed() {
    let source = "pub fn show(widget: u32) {\n    my_macro!(\"{widget}\");\n}\n";
    let root = text_fixture("unknownmacro", &[("src/lib.rs", source)]);
    let planned = plan_everything(&root, &widget_to_gadget());
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert!(
        planned
            .get("uncertainReferences")
            .and_then(Value::as_array)
            .is_some_and(|sites| sites.iter().any(|site| number(site, "line") == Some(2))),
        "{planned:?}"
    );
    let listed = call(
        &root,
        &with(&widget_to_gadget(), "include_trivia", json!(true)),
    );
    assert!(
        sites(&listed).contains(&("src/lib.rs".to_owned(), 2, "MAYBE_INTERPOLATION".to_owned())),
        "{listed:?}"
    );
}

// thiserror's `#[error("... {widget}")]` captures the field: renaming the field renames the
// capture too, or the derive stops compiling.
#[test]
fn a_format_capture_in_an_error_attribute_is_planned() {
    let source = concat!(
        "#[derive(Debug, thiserror::Error)]\n",
        "pub enum Failure {\n",
        "    #[error(\"bad input {widget}\")]\n",
        "    Bad { widget: u32 },\n",
        "}\n",
        "pub fn make(widget: u32) -> Failure {\n",
        "    Failure::Bad { widget }\n",
        "}\n",
    );
    let root = text_fixture("attrfmt", &[("src/lib.rs", source)]);
    let planned = plan_everything(&root, &widget_to_gadget());
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let after = read(&root, "src/lib.rs");
    assert!(
        after.contains("#[error(\"bad input {gadget}\")]"),
        "{after}"
    );
    assert!(!after.contains("widget"), "{after}");
}

// ------------------------------------------------------------------------------------------
// Lexing
// ------------------------------------------------------------------------------------------

// JSX text with an apostrophe (`<p>Don't {widget(1)}</p>`) is no string literal: a JS quote
// cannot open a literal glued to a word, and a literal cannot cross a line. The tokenizer read
// it as a string to the end of the file, hiding the expression and every later line.
#[test]
fn jsx_text_with_an_apostrophe_does_not_hide_the_code_after_it() {
    let jsx = "import { widget } from './adv.mjs'\nexport const View = () => <p>Don't {widget(1)}</p>\nexport const after = widget(2)\n";
    let root = text_fixture(
        "jsx",
        &[
            ("src/lib.rs", "\n"),
            (
                "scripts/adv.mjs",
                "export function widget(n) { return n }\n",
            ),
            ("scripts/view.jsx", jsx),
            ("scripts/view.tsx", jsx),
            ("scripts/view.js", jsx),
        ],
    );
    let found = call(&root, &widget_to_gadget());
    for file in ["scripts/view.jsx", "scripts/view.tsx", "scripts/view.js"] {
        assert_eq!(lines_in(&found, file), vec![1, 2, 3], "{file}: {found:?}");
    }
}

// When proc_macro2 refuses a Rust file (an unbalanced delimiter, a file mid-edit), the
// tokenizer fallback still misreads `b"\""` and would hide the code after it. No match in
// such a file is classified: an empty scan is UNPROVEN, not NO_MATCHES, and include_trivia
// lists every match for an explicit choice.
#[test]
fn a_rust_file_proc_macro2_cannot_lex_is_unproven_not_no_matches() {
    let source = "fn a() -> u32 { let _q = b\"\\\"\"; probe(1) }\nfn b() -> u32 { probe(2) }\n}\n";
    let root = text_fixture(
        "unlexable",
        &[("src/lib.rs", "mod broken;\n"), ("src/broken.rs", source)],
    );
    let arguments =
        json!({"pattern": "probe(", "replacement": "probe2(", "path_prefix": "src/broken.rs"});
    let preview = call(&root, &arguments);
    assert_eq!(text(&preview, "status"), "UNPROVEN", "{preview:?}");
    assert_eq!(number(&preview, "uncertainCount"), Some(2), "{preview:?}");
    let listed = call(&root, &with(&arguments, "include_trivia", json!(true)));
    assert_eq!(
        sites(&listed),
        [1, 2]
            .map(|line| ("src/broken.rs".to_owned(), line, "UNLEXED".to_owned()))
            .to_vec(),
        "{listed:?}"
    );
}

// ------------------------------------------------------------------------------------------
// Batches whose replacement matches the pattern
// ------------------------------------------------------------------------------------------

// `old` -> `bold`: after an apply, a new scan also lists the edited sites. The batch therefore
// ends at a file boundary: the file the listing would have cut goes whole to unlistedFiles, so
// following `next` (path_prefix on that file) lists only unedited sites. That file alone holds
// more matches than a batch carries, so a plan of all of them is BLOCKED, and a pattern that
// does not match its replacement reaches them in ordinary batches.
#[test]
fn a_rematching_replacement_batches_whole_files_and_never_relists_edited_sites() {
    let mut many = String::from("pub fn many() -> u32 {\n    let mut t = 0;\n");
    for _ in 0..2_050 {
        many.push_str("    t += old(1);\n");
    }
    many.push_str("    t\n}\n");
    let root = text_fixture(
        "rematch",
        &[
            (
                "src/lib.rs",
                "mod a;\nmod many;\nfn old(n: u32) -> u32 { n }\n",
            ),
            (
                "src/a.rs",
                "pub fn a() -> u32 { crate::old(1) + crate::old(2) }\n",
            ),
            ("src/many.rs", &many),
        ],
    );
    let arguments = json!({"pattern": "old", "replacement": "bold"});
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert!(
        warned(&planned, "REPLACEMENT_MATCHES_PATTERN"),
        "{planned:?}"
    );
    assert_eq!(
        planned_files(&planned),
        vec!["src/a.rs".to_owned(), "src/lib.rs".to_owned()],
        "the cut file is left whole: {planned:?}"
    );
    assert_eq!(number(&planned, "remaining"), Some(2_050));
    assert_eq!(
        files_under(&planned, "unlistedFiles"),
        vec!["src/many.rs".to_owned()]
    );
    let next = text(&planned, "next").to_owned();
    assert!(next.contains("path_prefix"), "{next}");
    apply(&root, &planned);
    assert!(!read(&root, "src/many.rs").contains("bold"));

    let continued = call(
        &root,
        &with(&arguments, "path_prefix", json!("src/many.rs")),
    );
    let relisted = continued
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|occurrence| text(occurrence, "excerpt").contains("bold"))
        .count();
    assert_eq!(relisted, 0, "following `{next}` lists edited sites");
    let blocked = call(
        &root,
        &with(
            &with(&arguments, "path_prefix", json!("src/many.rs")),
            "expected_count",
            json!(2_050),
        ),
    );
    assert_eq!(text(&blocked, "status"), "BLOCKED", "{blocked:?}");
    assert!(blocked.get("plan").is_none(), "{blocked:?}");

    let bounded = json!({"pattern": "\\bold\\b", "replacement": "bold", "literal": false});
    let first = plan_everything(&root, &bounded);
    assert_eq!(text(&first, "completeness"), "PARTIAL", "{first:?}");
    assert!(!warned(&first, "REPLACEMENT_MATCHES_PATTERN"), "{first:?}");
    apply(&root, &first);
    let rest = plan_everything(&root, &bounded);
    assert_eq!(number(&rest, "total"), Some(50), "{rest:?}");
    assert_eq!(text(&rest, "completeness"), "COMPLETE", "{rest:?}");
    apply(&root, &rest);
    assert_eq!(text(&call(&root, &bounded), "status"), "NO_MATCHES");
}

// ------------------------------------------------------------------------------------------
// Files outside the index, tool state, templates
// ------------------------------------------------------------------------------------------

// A version string in `.cargo/config.toml` is outside the index; the walk searches
// dot-directories other than version-control and tool state, so a bump plans PARTIAL.
#[test]
fn a_cargo_config_in_a_dot_directory_is_searched_too() {
    let root = text_fixture(
        "dotdir",
        &[
            ("src/lib.rs", "pub const VERSION: &str = \"1.0.16\";\n"),
            (".cargo/config.toml", "[env]\nTOOL_VERSION = \"1.0.16\"\n"),
        ],
    );
    let planned = plan_everything(
        &root,
        &json!({"pattern": "1.0.16", "replacement": "1.0.17", "include_trivia": true}),
    );
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert!(
        files_under(&planned, "uncertainReferences").contains(&".cargo/config.toml".to_owned()),
        "{planned:?}"
    );
}

// `*.txt` + `!requirements.txt`: git tracks requirements.txt, so the walk must not hide it. A
// rule a negation could override is not applied (scratch.txt is then reported too, which only
// over-states what is left).
#[test]
fn a_gitignore_negation_does_not_hide_a_tracked_file() {
    let root = text_fixture(
        "negation",
        &[
            ("src/lib.rs", "pub const VERSION: &str = \"1.0.16\";\n"),
            (".gitignore", "*.txt\n!requirements.txt\n"),
            ("requirements.txt", "widget==1.0.16\n"),
            ("scratch.txt", "1.0.16\n"),
        ],
    );
    let planned = plan_everything(
        &root,
        &json!({"pattern": "1.0.16", "replacement": "1.0.17", "include_trivia": true}),
    );
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert!(
        files_under(&planned, "uncertainReferences").contains(&"requirements.txt".to_owned()),
        "{planned:?}"
    );
}

// A Latin-1 `.properties` file outside the index is text, not binary: a key renamed in code
// and still present there keeps the plan PARTIAL.
#[test]
fn a_latin1_text_file_outside_the_index_is_reported_not_taken_for_binary() {
    let root = fixture(
        "latin1outside",
        &[
            ("src/lib.rs", b"pub const KEY: &str = \"probe.title\";\n"),
            ("config/messages.properties", b"probe.title=Caf\xe9 probe\n"),
        ],
    );
    let planned = plan_everything(
        &root,
        &json!({"pattern": "probe.title", "replacement": "probe.heading", "include_trivia": true}),
    );
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert!(
        files_under(&planned, "uncertainReferences")
            .contains(&"config/messages.properties".to_owned()),
        "{planned:?}"
    );
}

// A child repository's `.weavatrix` state is reserved like the root's: it is never planned,
// so the applier does not reject the whole plan with RESERVED_PATH.
#[test]
fn a_child_repository_tool_state_is_never_planned() {
    let root = text_fixture(
        "childstate",
        &[
            ("src/lib.rs", "pub const NAME: &str = \"server.json\";\n"),
            (
                "child/.weavatrix/worktree/undo-1.json",
                "{\"path\":\"server.json\"}\n",
            ),
        ],
    );
    let planned = plan_everything(
        &root,
        &json!({"pattern": "server.json", "replacement": "server.manifest.json", "include_trivia": true}),
    );
    assert_eq!(
        planned_files(&planned),
        vec!["src/lib.rs".to_owned()],
        "{planned:?}"
    );
    apply(&root, &planned);
}

// `${}` names the empty group, which the regex crate expands to nothing: `x${}y` would turn
// `read_source` into `xy`.
#[test]
fn an_empty_braced_capture_reference_is_refused() {
    let root = text_fixture("emptybrace", &[("src/lib.rs", "let read_source = 1;\n")]);
    let answer = call(
        &root,
        &json!({"pattern": "(read)_source", "replacement": "x${}y", "literal": false, "expected_count": 1}),
    );
    assert_eq!(text(&answer, "status"), "INVALID_PATTERN", "{answer:?}");
}
