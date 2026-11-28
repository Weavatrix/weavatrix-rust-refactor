//! Adversarial checks of the `bulk_replace` repairs: each test re-creates a gap from the
//! self-evaluation, or a near variant of it, with its own fixture, and asserts the behaviour the
//! tool now promises.

use blazingly_json::{Value, json};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn fixture(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-bulkadv-{}-{name}", std::process::id()));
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

fn files_named(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    entry
                        .as_str()
                        .unwrap_or_else(|| text(entry, "file"))
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default()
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

fn plan_everything(root: &Path, arguments: &Value) -> Value {
    let preview = call(root, arguments);
    let total = number(&preview, "total").unwrap_or_default();
    call(root, &with(arguments, "expected_count", json!(total)))
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).expect("source")
}

// ------------------------------------------------------------------------------------------
// Cap
// ------------------------------------------------------------------------------------------

#[test]
fn a_cap_on_files_keeps_every_batch_partial_until_the_last() {
    let mut files = vec![("src/lib.rs".to_owned(), String::new())];
    for index in 0..70 {
        writeln!(files[0].1, "mod f{index:02};").expect("module list");
        files.push((
            format!("src/f{index:02}.rs"),
            "pub fn call() -> u32 { old_cap_name() }\n".to_owned(),
        ));
    }
    let borrowed = files
        .iter()
        .map(|(path, contents)| (path.as_str(), contents.as_str()))
        .collect::<Vec<_>>();
    let root = text_fixture("filecap", &borrowed);
    let arguments = json!({"pattern": "old_cap_name", "replacement": "new_cap_name"});
    let preview = call(&root, &arguments);
    assert_eq!(number(&preview, "total"), Some(70), "{preview:?}");
    assert_eq!(preview.get("capped").and_then(Value::as_bool), Some(true));
    let listed = u64::try_from(sites(&preview).len()).expect("count");
    assert!(listed <= 64, "one batch must fit the applier's 64 files");
    let planned = call(&root, &with(&arguments, "expected_count", json!(70)));
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    apply(&root, &planned);
    let rest = plan_everything(&root, &arguments);
    assert_eq!(number(&rest, "total"), Some(70 - listed), "{rest:?}");
    assert_eq!(text(&rest, "completeness"), "COMPLETE", "{rest:?}");
    apply(&root, &rest);
    assert_eq!(text(&call(&root, &arguments), "status"), "NO_MATCHES");
}

// ------------------------------------------------------------------------------------------
// Rust lexing and format strings
// ------------------------------------------------------------------------------------------

const RUST_FORMATS: &str = r##"pub fn formats(widget: u32, width: usize) -> String {
    let a = format!("{{widget}}");
    let b = format!(r#"{widget}"#);
    let c = format!("{widget:>width$}");
    let d = format!(
        "{widget}"
    );
    let e = std::format!("{widget:?}");
    let f = format!("{}", width);
    a + &b + &c + &d + &e + &f
}
"##;

#[test]
fn rust_format_captures_raw_strings_and_counts_are_code_and_escaped_braces_are_not() {
    let root = text_fixture("rustfmt", &[("src/lib.rs", RUST_FORMATS)]);
    let widget = call(
        &root,
        &json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false}),
    );
    assert_eq!(
        lines_in(&widget, "src/lib.rs"),
        vec![1, 3, 4, 6, 8],
        "{widget:?}"
    );
    let width = call(
        &root,
        &json!({"pattern": "\\bwidth\\b", "replacement": "span", "literal": false}),
    );
    assert_eq!(lines_in(&width, "src/lib.rs"), vec![1, 4, 9], "{width:?}");
    let planned = plan_everything(
        &root,
        &json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false}),
    );
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let after = read(&root, "src/lib.rs");
    assert!(after.contains("format!(\"{{widget}}\")"), "{after}");
    assert!(after.contains("format!(r#\"{gadget}\"#)"), "{after}");
    assert!(after.contains("\"{gadget:>width$}\""), "{after}");
    assert!(after.contains("std::format!(\"{gadget:?}\")"), "{after}");
}

#[test]
fn escaped_quotes_in_byte_raw_and_c_strings_do_not_hide_code_after_them() {
    let source = concat!(
        "fn probe(n: u32) -> u32 { n }\n",
        "pub fn a() -> u32 { let _q = b\"\\\"\"; probe(1) }\n",
        "pub fn b() -> u32 { let _q = br\"\\\"; probe(2) }\n",
        "pub fn c() -> u32 { let _q = br#\"\"\"#; probe(3) }\n",
        "pub fn d() -> u32 { let _q = c\"\\\"\"; probe(4) }\n",
        "pub fn e() -> u32 { let _q = b'\\''; probe(5) }\n",
        "pub fn f() -> u32 { let _q = '\"'; probe(6) }\n",
        "pub fn g<'a>(_x: &'a str) -> u32 { probe(7) }\n",
        "pub fn h() -> u32 { /* \" */ probe(8) }\n",
        "pub fn i() -> u32 { let _q = cr#\"\\\"#; probe(9) }\n",
    );
    let root = text_fixture("rustesc", &[("src/lib.rs", source)]);
    let found = call(
        &root,
        &json!({"pattern": "probe(", "replacement": "probe2("}),
    );
    assert_eq!(
        lines_in(&found, "src/lib.rs"),
        (1..=10).collect::<Vec<_>>(),
        "{found:?}"
    );
}

#[test]
fn rust_doc_comments_and_doc_attributes_are_text_not_code() {
    let source = "//! widget module\n/// calls widget()\n#[doc = \"widget\"]\n/** widget */\npub fn widget() {}\n";
    let root = text_fixture("rustdoc", &[("src/lib.rs", source)]);
    let found = call(
        &root,
        &json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false}),
    );
    assert_eq!(lines_in(&found, "src/lib.rs"), vec![5], "{found:?}");
    assert_eq!(number(&found, "skippedTrivia"), Some(4), "{found:?}");
}

// ------------------------------------------------------------------------------------------
// JS / TS / Python interpolation
// ------------------------------------------------------------------------------------------

const MJS: &str = r#"export function widget(n) { return n + 1 }
const q = /"/
const a = widget(1)
const bt = /`/
const b = widget(2)
const o = `${ {k: widget(3)}.k }`
const lit = "${widget}"
const esc = `\${widget}`
const tagged = String.raw`${widget(4)}`
export { q, a, bt, b, o, lit, esc, tagged }
"#;

#[test]
fn js_regex_quotes_nested_braces_tags_and_escapes_classify_right() {
    let root = text_fixture(
        "js",
        &[
            ("src/lib.rs", "\n"),
            ("scripts/adv.mjs", MJS),
            ("scripts/adv.ts", MJS),
        ],
    );
    let found = call(
        &root,
        &json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false}),
    );
    for file in ["scripts/adv.mjs", "scripts/adv.ts"] {
        assert_eq!(
            lines_in(&found, file),
            vec![1, 3, 5, 6, 9],
            "{file}: {found:?}"
        );
    }
}

#[test]
fn python_fstring_conversions_specs_prefixes_and_nested_quotes_are_code() {
    let source = concat!(
        "def widget(n):\n",
        "    return n + 1\n",
        "\n",
        "\n",
        "d = {\"k\": 1}\n",
        "a = f\"{widget(1)!r}\"\n",
        "b = f\"{widget(2)=}\"\n",
        "c = f\"{3:{widget(4)}}\"\n",
        "e = rf\"{widget(5)}\"\n",
        "g = F\"{widget(6)}\"\n",
        "h = f\"\"\"\n",
        "{widget(7)}\n",
        "\"\"\"\n",
        "i = f\"{d[\"k\"]} {widget(8)}\"\n",
        "j = f\"{{widget}}\"\n",
        "k = widget(9)\n",
    );
    let root = text_fixture("py", &[("src/lib.rs", "\n"), ("scripts/adv.py", source)]);
    let found = call(
        &root,
        &json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false}),
    );
    assert_eq!(
        lines_in(&found, "scripts/adv.py"),
        vec![1, 6, 7, 8, 9, 10, 12, 14, 16],
        "{found:?}"
    );
}

// One file holds more matches than a batch carries, and the replacement matches the pattern:
// after a first batch no scan could tell the edited sites from the rest, so a plan of every
// match is refused rather than planned as a first batch with no way to the remainder.
#[test]
fn a_single_file_over_the_cap_whose_replacement_rematches_is_blocked() {
    let mut many = String::from("pub fn many() -> u32 {\n    let mut t = 0;\n");
    for _ in 0..2_050 {
        many.push_str("    t += old(1);\n");
    }
    many.push_str("    t\n}\nfn old(n: u32) -> u32 { n }\nfn old_v2(n: u32) -> u32 { n }\n");
    let root = text_fixture(
        "rematch",
        &[("src/lib.rs", "mod many;\n"), ("src/many.rs", &many)],
    );
    let arguments = json!({"pattern": "old(", "replacement": "old_v2(old("});
    let preview = call(&root, &arguments);
    assert_eq!(preview.get("capped").and_then(Value::as_bool), Some(true));
    let planned = call(
        &root,
        &with(
            &arguments,
            "expected_count",
            json!(number(&preview, "total")),
        ),
    );
    assert_eq!(text(&planned, "status"), "BLOCKED", "{planned:?}");
    assert!(planned.get("plan").is_none(), "{planned:?}");
    let warnings = planned
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.as_str() == Some("REPLACEMENT_MATCHES_PATTERN")),
        "{warnings:?}"
    );
}

// ------------------------------------------------------------------------------------------
// Positions, line endings, multi-line
// ------------------------------------------------------------------------------------------

#[test]
fn a_multi_line_match_in_a_crlf_file_applies_exactly() {
    let source = "pub fn scan(\r\n    state: u32,\r\n) -> u32 {\r\n    state\r\n}\r\n";
    let root = text_fixture("crlf", &[("src/lib.rs", source)]);
    let arguments = json!({
        "pattern": "fn scan\\(\\s+state",
        "replacement": "fn scan(state",
        "literal": false,
    });
    let planned = plan_everything(&root, &arguments);
    assert_eq!(number(&planned, "total"), Some(1), "{planned:?}");
    apply(&root, &planned);
    assert_eq!(
        read(&root, "src/lib.rs"),
        "pub fn scan(state: u32,\r\n) -> u32 {\r\n    state\r\n}\r\n"
    );
    let dollar = call(
        &root,
        &json!({"pattern": "u32,$", "replacement": "u64,", "literal": false}),
    );
    assert_eq!(
        number(&dollar, "total"),
        Some(1),
        "`$` matches before CRLF: {dollar:?}"
    );
}

#[test]
fn byte_order_mark_and_astral_characters_keep_edit_positions_exact() {
    let source = "\u{feff}pub fn probe_b() -> u32 { 1 }\npub fn uni() -> u32 { let s = \"😀é\"; let _ = s; probe_b() }\n";
    let root = text_fixture("bom", &[("src/lib.rs", source)]);
    let planned = plan_everything(
        &root,
        &json!({"pattern": "probe_b", "replacement": "probe_c"}),
    );
    assert_eq!(number(&planned, "total"), Some(2), "{planned:?}");
    apply(&root, &planned);
    assert_eq!(
        read(&root, "src/lib.rs"),
        source.replace("probe_b", "probe_c")
    );
}

#[test]
fn a_multi_line_match_that_crosses_a_comment_is_not_planned_in_code_mode() {
    let source = "pub fn f() -> u32 {\n    probe(1) +\n    // keep this note\n    probe(2)\n}\nfn probe(n: u32) -> u32 { n }\n";
    let root = text_fixture("crosscomment", &[("src/lib.rs", source)]);
    let arguments = json!({
        "pattern": "probe\\(1\\).*?probe\\(2\\)",
        "replacement": "probe(3)",
        "literal": false,
        "flags": "s",
    });
    let preview = call(&root, &arguments);
    assert_eq!(sites(&preview).len(), 0, "{preview:?}");
    assert_ne!(text(&preview, "status"), "NO_MATCHES", "{preview:?}");
}

// ------------------------------------------------------------------------------------------
// Arguments
// ------------------------------------------------------------------------------------------

#[test]
fn selections_and_counts_agree_or_are_refused() {
    let root = text_fixture(
        "selcount",
        &[(
            "src/lib.rs",
            "pub fn a() { hit(); hit(); hit(); }\nfn hit() {}\n",
        )],
    );
    let base = json!({"pattern": "hit", "replacement": "miss"});
    let preview = call(&root, &base);
    let ids = preview
        .get("occurrences")
        .and_then(Value::as_array)
        .map(|listed| {
            listed
                .iter()
                .map(|occurrence| text(occurrence, "id").to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert_eq!(ids.len(), 4);
    let two = with(&base, "occurrence_ids", json!([ids[0], ids[1]]));
    let mismatch = call(&root, &with(&two, "expected_count", json!(1)));
    assert_eq!(text(&mismatch, "status"), "COUNT_MISMATCH", "{mismatch:?}");
    let ok = call(&root, &with(&two, "expected_count", json!(2)));
    assert_eq!(text(&ok, "status"), "PLANNED", "{ok:?}");
    let all_wrong = call(&root, &with(&base, "expected_count", json!(3)));
    assert_eq!(text(&all_wrong, "status"), "COUNT_MISMATCH");
    assert!(
        !text(&all_wrong, "reason").contains("changed since"),
        "{all_wrong:?}"
    );
}

#[test]
fn prefixes_in_any_spelling_reach_the_file_and_an_empty_one_is_not_found() {
    let root = text_fixture(
        "prefixes",
        &[
            ("src/nested/deep.rs", "pub fn hit() {}\n"),
            ("src/lib.rs", "mod nested;\n"),
        ],
    );
    for prefix in [
        "src\\nested\\",
        "./src/nested",
        "/src/nested/deep.rs",
        ".\\src\\nested\\deep.rs",
    ] {
        let answer = call(
            &root,
            &json!({"pattern": "hit", "replacement": "miss", "path_prefix": prefix}),
        );
        assert_eq!(number(&answer, "total"), Some(1), "{prefix}: {answer:?}");
    }
    let nowhere = call(
        &root,
        &json!({"pattern": "hit", "replacement": "miss", "path_prefix": "source/"}),
    );
    assert_eq!(text(&nowhere, "status"), "NOT_FOUND", "{nowhere:?}");
}

#[test]
fn undefined_capture_references_are_refused_in_every_spelling() {
    let root = text_fixture("captures", &[("src/lib.rs", "let read_source = 1;\n")]);
    for replacement in ["$1_src", "${2}", "$verb", "${verb}", "${ 1}"] {
        let answer = call(
            &root,
            &json!({"pattern": "(read)_source", "replacement": replacement, "literal": false, "expected_count": 1}),
        );
        assert_eq!(
            text(&answer, "status"),
            "INVALID_PATTERN",
            "{replacement}: {answer:?}"
        );
    }
}

// ------------------------------------------------------------------------------------------
// Files outside the index, unreadable files, tool state
// ------------------------------------------------------------------------------------------

#[test]
fn an_indexed_non_utf8_rust_file_keeps_the_plan_partial() {
    let root = fixture(
        "latin",
        &[
            (
                "src/lib.rs",
                b"mod latin;\npub fn user() -> u32 { lat_probe() }\n",
            ),
            (
                "src/latin.rs",
                b"// caf\xe9\npub fn lat_probe() -> u32 { 1 }\n",
            ),
        ],
    );
    let arguments = json!({"pattern": "lat_probe", "replacement": "lat_renamed"});
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    let alone = call(
        &root,
        &with(&arguments, "path_prefix", json!("src/latin.rs")),
    );
    assert_ne!(text(&alone, "status"), "NO_MATCHES", "{alone:?}");
}

#[test]
fn a_manifest_match_outside_the_index_keeps_a_version_bump_partial() {
    let root = text_fixture(
        "manifest",
        &[
            ("src/lib.rs", "pub const VERSION: &str = \"1.0.16\";\n"),
            ("docs/notes.txt", "released 1.0.16\n"),
        ],
    );
    let arguments = json!({"pattern": "1.0.16", "replacement": "1.0.17", "include_trivia": true});
    let preview = call(&root, &arguments);
    let outside = files_named(&preview, "notIndexed");
    assert!(
        outside.iter().any(|file| file == "docs/notes.txt"),
        "{preview:?}"
    );
    let planned = call(&root, &with(&arguments, "expected_count", json!(1)));
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
}
