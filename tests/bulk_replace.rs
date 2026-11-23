//! `bulk_replace` against real files, including the trap the benchmark found.
//!
//! The point of two stages is that a caller can see what a pattern matched before anything is
//! planned. So the tests care most about the cases where "replace them all" would be wrong: a
//! literal that also appears in a string, and a selection that must exclude it.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let bytes = files
        .iter()
        .map(|(path, contents)| (*path, contents.as_bytes()))
        .collect::<Vec<_>>();
    repository_bytes(name, &bytes)
}

fn repository_bytes(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-bulk-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    for (path, contents) in files {
        let target = root.join(path);
        fs::create_dir_all(target.parent().expect("parent")).expect("directories");
        fs::write(target, contents).expect("source");
    }
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn call(root: &std::path::Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::new(true)
        .call(engine.state(), "bulk_replace", arguments)
        .expect("declared tool")
}

fn occurrences(value: &Value) -> Vec<(String, String)> {
    value
        .get("occurrences")
        .and_then(Value::as_array)
        .map(|found| {
            found
                .iter()
                .map(|occurrence| {
                    (
                        occurrence
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        occurrence
                            .get("file")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

const CODE: &str = "pub fn resolve() -> &'static str {\n    \"resolve\"\n}\n";

#[test]
fn the_first_stage_lists_occurrences_and_plans_nothing() {
    let root = repository("preview", &[("src/lib.rs", CODE)]);
    let answer = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate"}),
    );
    assert_eq!(status(&answer), "PREVIEW");
    assert!(answer.get("plan").is_none(), "stage one must not plan");
    assert_eq!(
        answer.get("total").and_then(Value::as_u64),
        Some(1),
        "the string literal is trivia and stays out of the default scan"
    );
    let with_trivia = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true}),
    );
    assert_eq!(
        with_trivia.get("total").and_then(Value::as_u64),
        Some(2),
        "include_trivia restores the string literal"
    );
}

#[test]
fn a_selection_plans_only_the_chosen_occurrence() {
    let root = repository("select", &[("src/lib.rs", CODE)]);
    let preview = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true}),
    );
    let ids = occurrences(&preview);
    assert_eq!(ids.len(), 2);
    let planned = call(
        &root,
        &json!({
            "pattern": "resolve",
            "replacement": "locate",
            "include_trivia": true,
            "occurrence_ids": [ids[0].0.clone()],
        }),
    );
    assert_eq!(status(&planned), "PLANNED");
    assert_eq!(planned.get("total").and_then(Value::as_u64), Some(1));
}

#[test]
fn planning_everything_requires_the_count_to_match() {
    let root = repository("count", &[("src/lib.rs", CODE)]);
    let wrong = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true, "expected_count": 99}),
    );
    assert_eq!(status(&wrong), "COUNT_MISMATCH");

    let right = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true, "expected_count": 2}),
    );
    assert_eq!(status(&right), "PLANNED");
    assert_eq!(right.get("total").and_then(Value::as_u64), Some(2));
}

#[test]
fn an_id_from_a_stale_preview_is_refused_by_name() {
    let root = repository("stale", &[("src/lib.rs", CODE)]);
    let answer = call(
        &root,
        &json!({
            "pattern": "resolve",
            "replacement": "locate",
            "occurrence_ids": ["src/lib.rs@99:0"],
        }),
    );
    assert_eq!(status(&answer), "UNKNOWN_OCCURRENCES");
    assert_eq!(
        answer
            .get("unknown")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
}

#[test]
fn an_empty_selection_is_refused_rather_than_treated_as_all() {
    let root = repository("empty", &[("src/lib.rs", CODE)]);
    let answer = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "occurrence_ids": []}),
    );
    assert_eq!(status(&answer), "NO_SELECTION");
}

#[test]
fn a_pattern_that_matches_nothing_says_so() {
    let root = repository("none", &[("src/lib.rs", CODE)]);
    let answer = call(
        &root,
        &json!({"pattern": "absent_name", "replacement": "x"}),
    );
    assert_eq!(status(&answer), "NO_MATCHES");
}

#[test]
fn a_bad_regex_is_a_pattern_refusal_not_a_crash() {
    let root = repository("badre", &[("src/lib.rs", CODE)]);
    let answer = call(
        &root,
        &json!({"pattern": "(unclosed", "replacement": "x", "literal": false}),
    );
    assert_eq!(status(&answer), "INVALID_PATTERN");
}

#[test]
fn an_unsupported_flag_is_refused() {
    let root = repository("flag", &[("src/lib.rs", CODE)]);
    let answer = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "x", "literal": false, "flags": "g"}),
    );
    assert_eq!(status(&answer), "INVALID_PATTERN");
}

#[test]
fn a_literal_dollar_in_the_replacement_stays_literal() {
    let root = repository("dollar", &[("src/lib.rs", "let price = 1;\n")]);
    let planned = call(
        &root,
        &json!({"pattern": "price", "replacement": "$total", "expected_count": 1}),
    );
    assert_eq!(status(&planned), "PLANNED");
    let after = planned
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| file.get("edits"))
        .and_then(Value::as_array)
        .and_then(|edits| edits.first())
        .and_then(|edit| edit.get("after"))
        .and_then(Value::as_str);
    assert_eq!(
        after,
        Some("$total"),
        "in literal mode a dollar is a character, not a capture reference"
    );
}

fn planned_after(planned: &Value) -> Option<&str> {
    planned
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| file.get("edits"))
        .and_then(Value::as_array)
        .and_then(|edits| edits.first())
        .and_then(|edit| edit.get("after"))
        .and_then(Value::as_str)
}

#[test]
fn regex_mode_expands_captures() {
    let root = repository("capture", &[("src/lib.rs", "let one_value = 1;\n")]);
    let planned = call(
        &root,
        &json!({
            "pattern": "(\\w+)_value",
            "replacement": "${1}_amount",
            "literal": false,
            "expected_count": 1,
        }),
    );
    assert_eq!(status(&planned), "PLANNED");
    assert_eq!(planned_after(&planned), Some("one_amount"));
}

#[test]
fn an_unbraced_capture_followed_by_word_characters_is_refused_not_expanded_to_nothing() {
    // `$1_amount` is the group named `1_amount`, not group 1 followed by text. That group does
    // not exist, so the regex crate would expand it to an empty string and the plan would delete
    // the identifier. A reference to a group the pattern does not define is refused by name.
    let root = repository("ambiguous", &[("src/lib.rs", "let one_value = 1;\n")]);
    for arguments in [
        json!({
            "pattern": "(\\w+)_value",
            "replacement": "$1_amount",
            "literal": false,
            "expected_count": 1,
        }),
        json!({"pattern": "(\\w+)_value", "replacement": "${2}x", "literal": false}),
        json!({"pattern": "(\\w+)_value", "replacement": "$name", "literal": false}),
    ] {
        let answer = call(&root, &arguments);
        assert_eq!(status(&answer), "INVALID_PATTERN", "{answer:?}");
        assert!(answer.get("plan").is_none(), "{answer:?}");
    }
    let reason = call(
        &root,
        &json!({"pattern": "(\\w+)_value", "replacement": "$1_amount", "literal": false}),
    );
    let reason = reason
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(
        reason.contains("1_amount") && reason.contains("${1}"),
        "the refusal names the group and the braced form: {reason}"
    );
    let named = call(
        &root,
        &json!({
            "pattern": "(?P<stem>\\w+)_value",
            "replacement": "${stem}_amount $$",
            "literal": false,
            "expected_count": 1,
        }),
    );
    assert_eq!(status(&named), "PLANNED", "{named:?}");
    assert_eq!(planned_after(&named), Some("one_amount $"));
}

#[test]
fn a_plan_from_bulk_replace_survives_the_applier_and_writes_the_selection() {
    let root = repository("apply", &[("src/lib.rs", CODE)]);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let session = RefactorSession::new(true);
    let state = engine.state().clone();

    let preview = session
        .call(
            &state,
            "bulk_replace",
            &json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true, "expected_count": 2}),
        )
        .expect("declared tool");
    assert_eq!(status(&preview), "PLANNED");
    let plan = preview.get("plan").expect("plan").clone();

    let checked = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(status(&checked), "PREVIEW_OK", "{checked:?}");
    let token = checked
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        "pub fn locate() -> &'static str {\n    \"locate\"\n}\n"
    );
}

#[test]
fn a_comment_is_skipped_and_a_rust_attribute_is_code() {
    let root = repository(
        "comment",
        &[(
            "src/lib.rs",
            "#[resolve]\npub fn resolve() {}\n// resolve in a comment\n",
        )],
    );
    let answer = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate"}),
    );
    assert_eq!(
        answer.get("total").and_then(Value::as_u64),
        Some(2),
        "{answer:?}"
    );
    let with_trivia = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true}),
    );
    assert_eq!(
        with_trivia.get("total").and_then(Value::as_u64),
        Some(3),
        "{with_trivia:?}"
    );
}

// -------------------------------------------------------------------------------------------
// Regressions from the self-evaluation: each one used to plan COMPLETE while missing sites.
// -------------------------------------------------------------------------------------------

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn with(arguments: &Value, key: &str, value: Value) -> Value {
    let mut extended = arguments.clone();
    if let Some(object) = extended.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
    extended
}

/// `(file, line, context)` of every listed occurrence.
fn sites(value: &Value) -> Vec<(String, u64, String)> {
    value
        .get("occurrences")
        .and_then(Value::as_array)
        .map(|found| {
            found
                .iter()
                .map(|occurrence| {
                    (
                        text(occurrence, "file").to_owned(),
                        number(occurrence, "line").unwrap_or_default(),
                        text(occurrence, "context").to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn planned_edits(planned: &Value) -> Vec<(String, Value)> {
    planned
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .flat_map(|file| {
                    let path = text(file, "path").to_owned();
                    file.get("edits")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(move |edit| (path.clone(), edit))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn apply(root: &std::path::Path, planned: &Value) {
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
    assert_eq!(status(&checked), "PREVIEW_OK", "{checked:?}");
    let token = text(&checked, "confirmToken").to_owned();
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

fn many_calls(count: usize) -> String {
    let mut source = String::from(
        "pub fn old_name(n: u32) -> u32 {\n    n\n}\n\npub fn many() -> u32 {\n    let mut t = 0;\n    for i in 0..3 {\n",
    );
    for _ in 0..count {
        source.push_str("        t += old_name(i);\n");
    }
    source.push_str("    }\n    t\n}\n");
    source
}

#[test]
fn a_capped_scan_is_partial_and_the_remainder_is_reached_after_apply() {
    let many = many_calls(2_100);
    let root = repository(
        "cap",
        &[
            ("src/lib.rs", "pub mod many;\npub mod zzz;\n"),
            ("src/many.rs", &many),
            (
                "src/zzz.rs",
                "use crate::many::old_name;\n\npub fn after_cap() -> u32 {\n    old_name(1) + old_name(2)\n}\n",
            ),
        ],
    );
    let arguments = json!({
        "pattern": "\\bold_name\\b",
        "replacement": "new_name",
        "literal": false,
    });
    // The declaration and 2100 calls in many.rs, then the import and two calls in zzz.rs.
    let all = 2_104_u64;
    let preview = call(&root, &arguments);
    assert_eq!(status(&preview), "PREVIEW", "{}", text(&preview, "reason"));
    assert_eq!(
        number(&preview, "total"),
        Some(all),
        "the count covers every file, not only what fits in one listing"
    );
    assert_eq!(preview.get("capped").and_then(Value::as_bool), Some(true));
    let listed = u64::try_from(sites(&preview).len()).expect("count");
    assert!(listed > 0 && listed < all, "{listed}");
    assert_eq!(number(&preview, "remaining"), Some(all - listed));

    let planned = call(&root, &with(&arguments, "expected_count", json!(all)));
    assert_eq!(status(&planned), "PLANNED", "{}", text(&planned, "reason"));
    assert_eq!(
        text(&planned, "completeness"),
        "PARTIAL",
        "a batch that leaves sites behind is never COMPLETE"
    );
    assert_eq!(number(&planned, "total"), Some(listed));
    assert_eq!(number(&planned, "remaining"), Some(all - listed));
    assert!(
        text(&planned, "next").contains("again"),
        "the plan says how to reach the rest: {}",
        text(&planned, "next")
    );
    apply(&root, &planned);

    let second = call(&root, &arguments);
    assert_eq!(number(&second, "total"), Some(all - listed), "{second:?}");
    assert_eq!(second.get("capped").and_then(Value::as_bool), Some(false));
    let planned = call(
        &root,
        &with(&arguments, "expected_count", json!(all - listed)),
    );
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);

    let done = call(&root, &arguments);
    assert_eq!(status(&done), "NO_MATCHES", "{done:?}");
    for file in ["src/many.rs", "src/zzz.rs"] {
        let after = fs::read_to_string(root.join(file)).expect("source");
        assert!(!after.contains("old_name"), "{file} still names old_name");
    }
}

const ESCAPES: &str = r#"fn probe(n: u32) -> u32 {
    n
}

pub fn esc_variants() -> u32 {
    let p = "\"";
    let a = probe(1);
    let q = b"\"";
    let b = probe(2);
    let r = br"x";
    let c = probe(3);
    let s = c"\"";
    let d = probe(4);
    let t = b"\\";
    let e = probe(5);
    let u = '\\';
    let f = probe(6);
    let w = r"C:\dir\"; let g = probe(7);
    let x = br"\"; let h = probe(8);
    let _ = (p, q, r, s, t, u, w, x);
    a + b + c + d + e + f + g + h
}
"#;

#[test]
fn escaped_quotes_in_rust_byte_and_raw_strings_do_not_hide_later_code() {
    let root = repository(
        "bytes",
        &[
            ("src/lib.rs", "mod escapes;\nmod iso_a;\nmod iso_c;\n"),
            (
                "src/iso_a.rs",
                "fn a() -> u32 { let _q = b\"\\\"\"; probe(1) }\nfn b() -> u32 { probe(2) }\n",
            ),
            (
                "src/iso_c.rs",
                "fn a() -> u32 { let _q = br\"\\\"; probe(1) }\nfn b() -> u32 { probe(2) }\n",
            ),
            ("src/escapes.rs", ESCAPES),
        ],
    );
    let iso = call(
        &root,
        &json!({"pattern": "probe(", "replacement": "probe2(", "path_prefix": "src/iso_"}),
    );
    let found = sites(&iso);
    for file in ["src/iso_a.rs", "src/iso_c.rs"] {
        let lines = found
            .iter()
            .filter(|(path, _, _)| path == file)
            .map(|(_, line, _)| *line)
            .collect::<Vec<_>>();
        assert_eq!(lines, vec![1, 2], "{file}: {iso:?}");
    }
    let escapes = call(
        &root,
        &json!({"pattern": "probe(", "replacement": "probe2(", "path_prefix": "src/escapes.rs"}),
    );
    assert_eq!(
        number(&escapes, "total"),
        Some(9),
        "the declaration and all eight calls are code: {escapes:?}"
    );
}

#[test]
fn interpolated_code_is_matched_and_a_plain_rust_string_is_not() {
    let root = repository(
        "interpolation",
        &[
            ("src/lib.rs", "pub mod trivia;\n"),
            (
                "src/trivia.rs",
                "pub fn widget(n: u32) -> u32 {\n    n + 1\n}\n\npub fn formats() -> String {\n    let widget = 5u32;\n    let a = format!(\"{widget}\");\n    let b = format!(\"{widget:>4}\");\n    let d = \"{widget}\";\n    format!(\"{a}{b}{d}\")\n}\n",
            ),
            (
                "scripts/trivia.mjs",
                "export function widget(n) { return n + 1 }\nconst t = `value ${widget(2)} and widget text`\nconst nested = `outer ${`inner ${widget(3)}`}`\nexport { t, nested }\n",
            ),
            (
                "scripts/trivia.py",
                "def widget(n):\n    return n + 1\n\n\nb = f\"{widget(2)}\"\nc = f\"{'x'} {widget(3)}\"\ns = \"widget text\"\n",
            ),
        ],
    );
    let arguments = json!({"pattern": "\\bwidget\\b", "replacement": "gadget", "literal": false});
    let preview = call(&root, &arguments);
    let mut found = sites(&preview);
    found.sort();
    let expected = [
        ("scripts/trivia.mjs", 1, "CODE"),
        ("scripts/trivia.mjs", 2, "INTERPOLATION"),
        ("scripts/trivia.mjs", 3, "INTERPOLATION"),
        ("scripts/trivia.py", 1, "CODE"),
        ("scripts/trivia.py", 5, "INTERPOLATION"),
        ("scripts/trivia.py", 6, "INTERPOLATION"),
        ("src/trivia.rs", 1, "CODE"),
        ("src/trivia.rs", 6, "CODE"),
        ("src/trivia.rs", 7, "INTERPOLATION"),
        ("src/trivia.rs", 8, "INTERPOLATION"),
    ]
    .map(|(file, line, context)| (file.to_owned(), line, context.to_owned()))
    .to_vec();
    assert_eq!(found, expected, "{preview:?}");

    let planned = call(&root, &with(&arguments, "expected_count", json!(10)));
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let rust = fs::read_to_string(root.join("src/trivia.rs")).expect("rust");
    assert!(rust.contains("format!(\"{gadget}\")"), "{rust}");
    assert!(rust.contains("format!(\"{gadget:>4}\")"), "{rust}");
    assert!(
        rust.contains("let d = \"{widget}\";"),
        "a string outside any macro is not a format string: {rust}"
    );
    let script = fs::read_to_string(root.join("scripts/trivia.mjs")).expect("script");
    assert!(script.contains("${gadget(2)} and widget text"), "{script}");
    assert!(script.contains("${gadget(3)}"), "{script}");
    let python = fs::read_to_string(root.join("scripts/trivia.py")).expect("python");
    assert!(python.contains("f\"{gadget(2)}\""), "{python}");
    assert!(python.contains("{gadget(3)}"), "{python}");
    assert!(python.contains("s = \"widget text\""), "{python}");
}

#[test]
fn a_match_that_runs_into_a_string_or_comment_is_reported_and_never_planned_silently() {
    let root = repository(
        "straddle",
        &[(
            "src/lib.rs",
            "pub fn f() -> &'static str {\n    let s = \"abc\"; // note\n    s\n}\n\npub fn g() -> u32 {\n    let s = 1;\n    s\n}\n",
        )],
    );
    let arguments = json!({"pattern": "let s = .*", "replacement": "let s = 2;", "literal": false});
    let preview = call(&root, &arguments);
    assert_eq!(status(&preview), "PREVIEW", "{preview:?}");
    let found = sites(&preview);
    assert_eq!(found.len(), 1, "{preview:?}");
    assert_eq!(found[0].1, 7);
    let uncertain = preview
        .get("uncertain")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(uncertain.len(), 1, "{preview:?}");
    assert_eq!(number(&uncertain[0], "line"), Some(2));

    let planned = call(&root, &with(&arguments, "expected_count", json!(1)));
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    let edits = planned_edits(&planned);
    assert_eq!(edits.len(), 1);
    assert_eq!(number(&edits[0].1, "startLine"), Some(7));
    assert!(
        planned
            .get("uncertainReferences")
            .and_then(Value::as_array)
            .is_some_and(|listed| listed.iter().any(|site| number(site, "line") == Some(2))),
        "{planned:?}"
    );

    let comment_only = call(&root, &json!({"pattern": "note", "replacement": "x"}));
    assert_eq!(status(&comment_only), "NO_MATCHES", "{comment_only:?}");
    assert_eq!(number(&comment_only, "skippedTrivia"), Some(1));
    assert!(
        text(&comment_only, "reason").contains("include_trivia"),
        "{comment_only:?}"
    );
}

#[test]
fn an_unreadable_file_keeps_the_plan_partial_and_an_empty_scan_unproven() {
    let root = repository_bytes(
        "latin1",
        &[
            (
                "scripts/fx_latin1.py",
                b"# -*- coding: latin-1 -*-\n# caf\xe9\n\n\ndef lat_probe():\n    return 1\n\n\nprint(lat_probe())\n",
            ),
            (
                "scripts/fx_lat_user.py",
                b"from fx_latin1 import lat_probe\n\nprint(lat_probe() + 1)\n",
            ),
        ],
    );
    let arguments = json!({
        "pattern": "\\blat_probe\\b",
        "replacement": "lat_renamed",
        "literal": false,
    });
    let preview = call(&root, &arguments);
    assert_eq!(number(&preview, "total"), Some(2), "{preview:?}");
    let unreadable = preview
        .get("unreadableFiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        unreadable
            .iter()
            .any(|file| file.as_str() == Some("scripts/fx_latin1.py")),
        "{preview:?}"
    );
    let planned = call(&root, &with(&arguments, "expected_count", json!(2)));
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");

    let alone = call(
        &root,
        &with(&arguments, "path_prefix", json!("scripts/fx_latin1")),
    );
    assert_eq!(
        status(&alone),
        "UNPROVEN",
        "an unread file is not proof of absence: {alone:?}"
    );
}

#[test]
fn reserved_tool_state_is_never_scanned() {
    let root = repository(
        "reserved",
        &[
            ("src/lib.rs", "pub const NAME: &str = \"server.json\";\n"),
            (
                ".weavatrix/worktree/undo-1.json",
                "{\"path\":\"server.json\"}\n",
            ),
        ],
    );
    let preview = call(
        &root,
        &json!({"pattern": "server.json", "replacement": "server.manifest.json", "include_trivia": true}),
    );
    let files = sites(&preview)
        .into_iter()
        .map(|(file, _, _)| file)
        .collect::<Vec<_>>();
    assert_eq!(files, vec!["src/lib.rs".to_owned()], "{preview:?}");
}

#[test]
fn a_pattern_can_span_lines() {
    let source = "pub fn scan(\n    state: u32,\n) -> u32 {\n    state\n}\n";
    let root = repository("multiline", &[("src/lib.rs", source)]);
    let arguments = json!({
        "pattern": "fn scan\\(\\s+state",
        "replacement": "fn scan(state",
        "literal": false,
        "flags": "s",
    });
    let preview = call(&root, &arguments);
    assert_eq!(number(&preview, "total"), Some(1), "{preview:?}");
    let planned = call(&root, &with(&arguments, "expected_count", json!(1)));
    let edits = planned_edits(&planned);
    assert_eq!(edits.len(), 1, "{planned:?}");
    assert_eq!(number(&edits[0].1, "startLine"), Some(1));
    assert_eq!(number(&edits[0].1, "endLine"), Some(2));
    assert_eq!(text(&edits[0].1, "before"), "fn scan(\n    state");

    let literal = call(
        &root,
        &json!({"pattern": "scan(\n    state", "replacement": "scan(state"}),
    );
    assert_eq!(number(&literal, "total"), Some(1), "{literal:?}");

    let anchored = call(
        &root,
        &json!({"pattern": "^    state", "replacement": "  state", "literal": false}),
    );
    assert_eq!(
        number(&anchored, "total"),
        Some(2),
        "`^` still anchors at every line: {anchored:?}"
    );

    apply(&root, &planned);
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("source"),
        "pub fn scan(state: u32,\n) -> u32 {\n    state\n}\n"
    );
}

#[test]
fn path_prefix_is_normalized_and_one_that_matches_no_file_says_so() {
    let root = repository("prefix", &[("src/lib.rs", CODE)]);
    for prefix in ["src\\lib.rs", "./src/lib.rs", "src/", ".\\src"] {
        let answer = call(
            &root,
            &json!({"pattern": "resolve", "replacement": "locate", "path_prefix": prefix}),
        );
        assert_eq!(number(&answer, "total"), Some(1), "{prefix}: {answer:?}");
    }
    let nowhere = call(
        &root,
        &json!({"pattern": "resolve", "replacement": "locate", "path_prefix": "lib/src/lib.rs"}),
    );
    assert_eq!(status(&nowhere), "NOT_FOUND", "{nowhere:?}");
    assert!(
        text(&nowhere, "reason").contains("path_prefix"),
        "{nowhere:?}"
    );
}

#[test]
fn expected_count_is_checked_against_a_selection_and_a_mismatch_says_what_differs() {
    let root = repository("countsel", &[("src/lib.rs", CODE)]);
    let base = json!({"pattern": "resolve", "replacement": "locate", "include_trivia": true});
    let ids = occurrences(&call(&root, &base));
    assert_eq!(ids.len(), 2);
    let selected = with(&base, "occurrence_ids", json!([ids[0].0.clone()]));
    let wrong = call(&root, &with(&selected, "expected_count", json!(99)));
    assert_eq!(status(&wrong), "COUNT_MISMATCH", "{wrong:?}");
    let right = call(&root, &with(&selected, "expected_count", json!(1)));
    assert_eq!(status(&right), "PLANNED", "{right:?}");

    let mismatch = call(&root, &with(&base, "expected_count", json!(3)));
    assert_eq!(status(&mismatch), "COUNT_MISMATCH");
    let reason = text(&mismatch, "reason");
    assert!(reason.contains("found 2"), "{reason}");
    assert!(
        !reason.contains("the files changed since the preview"),
        "a wrong count is not evidence that the files changed: {reason}"
    );
}

#[test]
fn a_match_in_a_file_the_graph_does_not_index_keeps_the_plan_partial() {
    let root = repository(
        "toml",
        &[("src/lib.rs", "pub const VERSION: &str = \"1.0.16\";\n")],
    );
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"1.0.16\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    let arguments = json!({"pattern": "1.0.16", "replacement": "1.0.17", "include_trivia": true});
    let preview = call(&root, &arguments);
    assert_eq!(number(&preview, "total"), Some(1), "{preview:?}");
    let outside = preview
        .get("notIndexed")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        outside
            .iter()
            .any(|entry| text(entry, "file") == "Cargo.toml"),
        "{preview:?}"
    );
    let planned = call(&root, &with(&arguments, "expected_count", json!(1)));
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
}
