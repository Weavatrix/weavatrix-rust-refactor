//! Adversarial checks for the lexical area: JSX text read by JSX's rules, and imports that a
//! `macro_rules!` macro of another file expands to.
//!
//! Each case is a near variant of a confirmed defect: CRLF line ends, `return` without
//! parentheses, `export default`, nested markup inside `{...}`, fragments, prettier-style
//! attributes, comments and templates inside containers, `.mjs` and `.cjs`, a template literal
//! that spells HTML, a `.ts` type assertion, generic signatures in `.tsx`, `organize_imports` on
//! JSX, the four lexical views agreeing, and the macro hold across CRLF, nested scopes, the last
//! item of a file, brace invocations and an alias spelled in the organized file itself.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::lexical::{self, Classified, Context};
use weavatrix_rust_refactor::operations::RefactorSession;

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-lexadv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("repository");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    if !files.iter().any(|(path, _)| *path == "src/lib.rs") {
        fs::write(root.join("src/lib.rs"), "\n").expect("lib");
    }
    for (path, contents) in files {
        let target = root.join(path);
        fs::create_dir_all(target.parent().expect("parent")).expect("directories");
        fs::write(target, contents).expect("source");
    }
    root
}

fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::new(true)
        .call(engine.state(), tool, arguments)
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

fn lines_in(value: &Value, file: &str) -> Vec<u64> {
    let mut lines = value
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|occurrence| text(occurrence, "file") == file)
        .map(|occurrence| number(occurrence, "line").unwrap_or_default())
        .collect::<Vec<_>>();
    lines.sort_unstable();
    lines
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

fn widget_in(file: &str) -> Value {
    json!({
        "pattern": "\\bwidget\\b",
        "replacement": "gadget",
        "literal": false,
        "path_prefix": file,
    })
}

/// Renames `widget` to `gadget` in `file`: the preview lists exactly `lines`, the plan is
/// `PLANNED` / `COMPLETE`, and once applied no `widget` is left outside the `kept` trivia.
fn complete_rename(label: &str, file: &str, source: &str, lines: &[u64], kept: &[&str]) {
    let root = fixture(label, &[(file, source)]);
    let found = call(&root, "bulk_replace", &widget_in(file));
    assert_eq!(lines_in(&found, file), lines.to_vec(), "{label}: {found:?}");
    let total = number(&found, "total").unwrap_or_default();
    let planned = call(
        &root,
        "bulk_replace",
        &with(&widget_in(file), "expected_count", json!(total)),
    );
    assert_eq!(text(&planned, "status"), "PLANNED", "{label}: {planned:?}");
    assert_eq!(
        text(&planned, "completeness"),
        "COMPLETE",
        "{label}: {planned:?}"
    );
    apply(&root, &planned);
    let mut after = fs::read_to_string(root.join(file)).expect("source");
    for keep in kept {
        assert!(after.contains(keep), "{label}: {keep} kept: {after}");
        after = after.replace(keep, "");
    }
    assert!(!after.contains("widget"), "{label}: {after}");
    let _ = fs::remove_dir_all(&root);
}

const DEF: &str = "export function widget(x) { return x }\n";

#[test]
fn jsx_text_with_crlf_line_ends_hides_no_expression() {
    for file in ["scripts/a.jsx", "scripts/a.tsx", "scripts/a.js"] {
        let source = format!(
            "{DEF}export const A = () => <p>a // b {{widget(1)}}</p>\nexport const B = () => <p>\n  see https://example.com and {{widget(2)}}\n</p>\nexport const C = () => <p>copies src/* into dist</p>\nconst a = widget(3)\n"
        )
        .replace('\n', "\r\n");
        let label = format!("crlf-{}", file.replace(['/', '.'], "-"));
        complete_rename(&label, file, &source, &[1, 2, 4, 7], &[]);
    }
}

#[test]
fn jsx_after_return_and_export_default_is_read_as_markup() {
    let source = format!(
        "{DEF}export function A() {{\n  return <p>see http://x {{widget(1)}}</p>\n}}\nexport default <p>// {{widget(2)}}</p>\n"
    );
    complete_rename("ret", "scripts/r.jsx", &source, &[1, 3, 5], &[]);
}

#[test]
fn nested_markup_fragments_and_multiline_attributes_hide_no_expression() {
    let source = format!(
        "{DEF}export const L = (xs) => <ul>{{xs.map((x) => <li>a // b {{widget(x)}}</li>)}}</ul>\nexport const F = () => <>see http://x {{widget(2)}}</>\nexport const P = () => (\n  <a\n    href=\"https://example.com\"\n    onClick={{() => widget(3)}}\n  >\n    see https://x // y {{widget(4)}}\n  </a>\n)\nexport const G = () => <p>a > b // c {{widget(5)}}</p>\n"
    );
    complete_rename(
        "nested",
        "scripts/n.jsx",
        &source,
        &[1, 2, 3, 7, 9, 12],
        &[],
    );
}

#[test]
fn comments_templates_and_regexes_inside_containers_are_read_as_code() {
    let source = format!(
        "{DEF}export const A = () => <p>{{/* widget */}}{{widget(1)}}</p>\nexport const B = () => <p>{{`}}${{widget(2)}}`}} // x {{widget(3)}}</p>\nexport const C = () => <p>{{/\\/\\//.test('a') && <b>a // b {{widget(4)}}</b>}}</p>\n"
    );
    complete_rename(
        "containers",
        "scripts/c.jsx",
        &source,
        &[1, 2, 3, 3, 4],
        &["/* widget */"],
    );
}

#[test]
fn module_script_extensions_read_jsx_too() {
    for file in ["scripts/m.mjs", "scripts/m.cjs"] {
        let source = format!("{DEF}export const A = () => <p>a // b {{widget(1)}}</p>\n");
        let label = format!("mjs-{}", file.replace(['/', '.'], "-"));
        complete_rename(&label, file, &source, &[1, 2], &[]);
    }
}

#[test]
fn html_in_a_template_literal_keeps_its_interpolation() {
    let source = format!(
        "{DEF}export const s = `<p>see http://x ${{widget(1)}}</p>`\nexport const t = widget(2)\n"
    );
    complete_rename("tpl", "scripts/t.js", &source, &[1, 2, 3], &[]);
}

#[test]
fn a_typescript_type_assertion_reads_as_before() {
    let source = "export function widget(x: number) { return x }\nconst v = <number>widget(1); // widget\nexport const w = v < widget(2) ? 1 : 2\n";
    complete_rename("ts", "scripts/t.ts", source, &[1, 2, 3], &["// widget"]);
}

#[test]
fn a_few_generic_signatures_in_tsx_keep_a_complete_plan() {
    let aliases = (0..8)
        .map(|index| {
            [
                "export type F",
                &index.to_string(),
                " = <T>(value: T) => T;\n",
            ]
            .concat()
        })
        .collect::<String>();
    let source = format!(
        "export function widget(x: number) {{ return x }}\n{aliases}export function View() {{\n  const n = widget(1);\n  return <div><p>see {{widget(n)}}</p><span>{{n}}</span></div>;\n}}\nexport const tail = widget(3);\n"
    );
    complete_rename("sigs", "scripts/s.tsx", &source, &[1, 11, 12, 14], &[]);

    let members = (0..8)
        .map(|index| {
            [
                "  select",
                &index.to_string(),
                ": <T>(pick: (state: number) => T) => T;\n",
            ]
            .concat()
        })
        .collect::<String>();
    let source = format!(
        "export function widget(x: number) {{ return x }}\nexport interface Store {{\n{members}}}\nexport function View() {{\n  const n = widget(1);\n  return <div>{{widget(n)}}</div>;\n}}\n"
    );
    complete_rename("members", "scripts/i.tsx", &source, &[1, 13, 14], &[]);
}

#[test]
fn organize_imports_keeps_an_import_used_after_jsx_text_with_a_url() {
    for file in ["src/a.jsx", "src/a.tsx"] {
        let source = "import { widget, unused } from './w.js';\n\nexport const A = () => <p>see http://x {widget()}</p>;\nexport const B = () => <p>copies src/* into dist</p>;\nexport const C = () => widget();\n";
        let root = fixture(
            &format!("oi-{}", file.replace(['/', '.'], "-")),
            &[
                (file, source),
                (
                    "src/w.js",
                    "export const widget = () => 1;\nexport const unused = 2;\n",
                ),
            ],
        );
        let answer = call(&root, "organize_imports", &json!({"file": file}));
        let removed = answer
            .get("removed")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(removed, vec![json!("unused")], "{file}: {answer:?}");
        let _ = fs::remove_dir_all(&root);
    }
}

/// `occurrences`, `Classified`, `code_only` and `context_ranges` classify every occurrence alike.
fn agree(path: &str, source: &str, name: &str) -> Vec<(u32, Context)> {
    let found = lexical::occurrences(path, source, name);
    assert_eq!(
        found,
        Classified::new(path, source).occurrences(name),
        "{path}"
    );
    let code = lexical::code_only(path, source);
    let ranges = lexical::context_ranges(path, source);
    for occurrence in &found {
        let blank = code[occurrence.start..occurrence.end].trim().is_empty();
        assert_eq!(
            blank,
            matches!(occurrence.context, Context::StringText | Context::Comment),
            "{path}: code_only at line {}",
            occurrence.line
        );
        let listed = ranges
            .iter()
            .find(|(start, end, _)| *start <= occurrence.start && occurrence.start < *end)
            .map_or(Context::Code, |(_, _, context)| *context);
        assert_eq!(listed, occurrence.context, "{path}: context_ranges");
    }
    found
        .iter()
        .map(|occurrence| (occurrence.line, occurrence.context))
        .collect()
}

#[test]
fn the_lexical_views_agree_on_jsx_attributes_text_and_containers() {
    let source = "const A = () => <p title=\"widget // x\">it's widget {widget} {/* widget */}</p>\nconst B = cond ? <a>widget</a> : widget\n";
    for path in ["a.jsx", "a.tsx", "a.js"] {
        assert_eq!(
            agree(path, source, "widget"),
            vec![
                (1, Context::StringText),
                (1, Context::StringText),
                (1, Context::Code),
                (1, Context::Comment),
                (2, Context::StringText),
                (2, Context::Code),
            ],
            "{path}"
        );
    }
}

const RS_FIXTURE: &str = "pub fn gamma() -> u32 {\n    3\n}\n\npub fn beta() -> u32 {\n    2\n}\n";

const RS_MACROS: &str =
    "#[macro_export]\nmacro_rules! m_plain {\n    () => {\n        gamma()\n    };\n}\n";

fn organize(root: &Path, file: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "organize_imports", &json!({"file": file}))
        .expect("declared tool")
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

/// `gamma` is kept, and reported with `m_plain` from `src/macros.rs`.
fn keeps_gamma(label: &str, user: &str) {
    let root = fixture(
        label,
        &[
            (
                "src/lib.rs",
                "pub mod fixture;\npub mod macros;\npub mod user;\n",
            ),
            ("src/fixture.rs", RS_FIXTURE),
            ("src/macros.rs", RS_MACROS),
            ("src/user.rs", user),
        ],
    );
    let answer = organize(&root, "src/user.rs");
    assert!(
        !removed(&answer).contains(&"gamma".to_owned()),
        "{label}: {answer:?}"
    );
    let held = answer
        .get("uncertain")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|entry| text(entry, "binding") == "gamma")
        .unwrap_or_else(|| panic!("{label}: {answer:?}"));
    assert_eq!(text(held, "macro"), "m_plain", "{label}: {held:?}");
    assert_eq!(
        text(held, "macroFile"),
        "src/macros.rs",
        "{label}: {held:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_foreign_macro_keeps_its_import_across_crlf_scopes_and_invocation_shapes() {
    keeps_gamma(
        "m-crlf",
        &"use crate::fixture::gamma;\nuse crate::fixture::beta;\n\npub fn f() -> u32 {\n    crate::m_plain!()\n}\n"
            .replace('\n', "\r\n"),
    );
    keeps_gamma(
        "m-nested",
        "pub mod inner {\n    use crate::fixture::gamma;\n\n    pub fn f() -> u32 {\n        crate::m_plain!()\n    }\n}\n",
    );
    keeps_gamma(
        "m-last",
        "pub fn f() -> u32 {\n    crate::m_plain!()\n}\n\nuse crate::fixture::gamma;",
    );
    keeps_gamma(
        "m-braces",
        "use crate::fixture::{beta, gamma};\n\npub fn f() -> u32 {\n    crate::m_plain! {}\n}\n",
    );
    keeps_gamma(
        "m-alias-here",
        "use crate::m_plain as mp;\nuse crate::fixture::gamma;\n\npub fn f() -> u32 {\n    mp!()\n}\n",
    );
}
