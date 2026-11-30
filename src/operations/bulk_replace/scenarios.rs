//! `bulk_replace` end to end through [`RefactorSession`]: preview, plan, apply, and what the
//! applied files hold.
//!
//! * Markup. The rendered text of an HTML page or a Vue or Svelte component was classified as
//!   code, so the default code-only scan rewrote what the page shows (`<p>vwidget says ...`)
//!   in a `COMPLETE` plan. Only `<script>` blocks and template expressions are code there;
//!   markup the scan cannot read is listed as uncertain and keeps the plan `PARTIAL`.
//! * Doc tests. A Rust doc test and a Python doctest were skipped as comment and string text:
//!   the plan was `COMPLETE`, then `cargo test --doc` failed with E0425 and `doctest` with a
//!   `NameError`. Their code is code; what the scan cannot read there keeps the plan
//!   `PARTIAL`.

use crate::operations::RefactorSession;
use crate::test_support::{fixture_bytes, fixture_repository, remove_fixture_path};
use blazingly_json::{Value, json};
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let mut all = vec![("Cargo.toml", MANIFEST), ("src/lib.rs", "\n")];
    all.extend_from_slice(files);
    fixture_repository(name, &all)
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

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or_default()
}

fn with(arguments: &Value, key: &str, value: Value) -> Value {
    let mut extended = arguments.clone();
    if let Some(object) = extended.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
    extended
}

fn replace(pattern: &str, replacement: &str, prefix: &str) -> Value {
    json!({
        "pattern": pattern,
        "replacement": replacement,
        "literal": false,
        "path_prefix": prefix,
    })
}

/// The ids of every listed occurrence, sorted.
fn ids(value: &Value) -> Vec<String> {
    let mut ids = value
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|occurrence| text(occurrence, "id").to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// `file:line context` of every listed occurrence, sorted.
fn lines(value: &Value) -> Vec<String> {
    let mut lines = value
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|occurrence| {
            format!(
                "{}:{} {}",
                text(occurrence, "file"),
                number(occurrence, "line"),
                text(occurrence, "context")
            )
        })
        .collect::<Vec<_>>();
    lines.sort();
    lines
}

/// `file:line context` of every uncertain reference, sorted.
fn uncertain(value: &Value) -> Vec<String> {
    let mut sites = value
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|site| {
            format!(
                "{}:{} {}",
                text(site, "file"),
                number(site, "line"),
                text(site, "context")
            )
        })
        .collect::<Vec<_>>();
    sites.sort();
    sites
}

fn plan_everything(root: &Path, arguments: &Value) -> Value {
    let preview = call(root, arguments);
    call(
        root,
        &with(
            arguments,
            "expected_count",
            json!(number(&preview, "total")),
        ),
    )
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
    std::fs::read_to_string(root.join(file)).expect("source")
}

const TS: &str = "export function vwidget(n: number): number { return n + 1 }\n\
const a = <any>vwidget(1)\n\
console.log(a)\n";

const VUE: &str = r#"<template>
  <p title="vwidget text">vwidget says {{ vwidget(1) }}</p>
  <button @click="vwidget(2)">go</button>
</template>
<script setup>
import { vwidget } from './fx_tsassert'
const x = vwidget(3)
</script>
"#;

const SVELTE: &str = r"<script>
  import { vwidget } from './fx_tsassert'
  const y = vwidget(4)
</script>
<p>vwidget text {vwidget(5)}</p>
";

const PAGE: &str = "<!doctype html>\n\
<html><body>\n\
<p>vwidget text, don't panic</p>\n\
<script type=\"module\">\n\
import { vwidget } from './fx_tsassert.js'\n\
document.title = String(vwidget(1))\n\
</script>\n\
<p>it's a vwidget</p>\n\
</body></html>\n";

#[test]
fn markup_text_is_left_alone_and_scripts_and_expressions_are_replaced() {
    let root = repository(
        "bulk-markup",
        &[
            ("scripts/fx_tsassert.ts", TS),
            ("scripts/FxV.vue", VUE),
            ("scripts/FxS.svelte", SVELTE),
            ("scripts/fx_page.html", PAGE),
        ],
    );
    let arguments = replace("\\bvwidget\\b", "vgadget", "scripts/");
    let found = call(&root, &arguments);
    assert_eq!(
        ids(&found),
        [
            "scripts/FxS.svelte@2:11",
            "scripts/FxS.svelte@3:12",
            "scripts/FxS.svelte@5:17",
            "scripts/FxV.vue@2:42",
            "scripts/FxV.vue@3:18",
            "scripts/FxV.vue@6:9",
            "scripts/FxV.vue@7:10",
            "scripts/fx_page.html@5:9",
            "scripts/fx_page.html@6:24",
            "scripts/fx_tsassert.ts@1:16",
            "scripts/fx_tsassert.ts@2:15",
        ],
        "{found:?}"
    );
    // The title attribute, the three element texts and `it's a vwidget`.
    assert_eq!(number(&found, "skippedTrivia"), 5, "{found:?}");
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let vue = read(&root, "scripts/FxV.vue");
    assert!(
        vue.contains("<p title=\"vwidget text\">vwidget says {{ vgadget(1) }}</p>"),
        "{vue}"
    );
    assert!(vue.contains("@click=\"vgadget(2)\""), "{vue}");
    assert!(vue.contains("import { vgadget }"), "{vue}");
    let svelte = read(&root, "scripts/FxS.svelte");
    assert!(
        svelte.contains("<p>vwidget text {vgadget(5)}</p>"),
        "{svelte}"
    );
    let page = read(&root, "scripts/fx_page.html");
    assert!(page.contains("<p>vwidget text, don't panic</p>"), "{page}");
    assert!(page.contains("<p>it's a vwidget</p>"), "{page}");
    assert!(page.contains("String(vgadget(1))"), "{page}");
    remove_fixture_path(&root);
}

#[test]
fn crlf_components_nested_templates_and_page_templates_keep_their_text() {
    let vue = r#"<template>
  <template v-if="ready">
    <WidgetCard v-for="w in widgets" :key="w" @select="pick(widgets)">
      widgets: {{ widgets.length }}
    </WidgetCard>
  </template>
</template>
<script setup lang="ts">
import WidgetCard from './WidgetCard.vue'
const widgets: string[] = ['widgets'] // widgets
function pick(all: string[]) { return all }
</script>
"#
    .replace('\n', "\r\n");
    let svelte = r#"<script lang="ts">
  export let widgets: string[] = []
</script>
{#each widgets as w}<i title="widgets {widgets.length}">widgets</i>{/each}
<input bind:value={widgets} on:change={() => widgets.pop()} />
"#;
    let page = r#"<ul>
@for (w of widgets; track w) { <li>widgets</li> }
</ul>
<button onclick="widgets.pop()" title="widgets">widgets</button>
{% for w in widgets %}{{ w }}{% endfor %} {# widgets #}
"#;
    let root = repository(
        "bulk-markup-variants",
        &[
            ("app/Board.vue", vue.as_str()),
            ("app/List.svelte", svelte),
            ("app/list.component.html", page),
        ],
    );
    let arguments = replace("\\bwidgets\\b", "gadgets", "app/");
    let found = call(&root, &arguments);
    assert_eq!(
        lines(&found),
        [
            "app/Board.vue:10 CODE",
            "app/Board.vue:3 INTERPOLATION",
            "app/Board.vue:3 INTERPOLATION",
            "app/Board.vue:4 INTERPOLATION",
            "app/List.svelte:2 CODE",
            "app/List.svelte:4 INTERPOLATION",
            "app/List.svelte:4 INTERPOLATION",
            "app/List.svelte:5 INTERPOLATION",
            "app/List.svelte:5 INTERPOLATION",
            "app/list.component.html:2 INTERPOLATION",
            "app/list.component.html:4 INTERPOLATION",
            "app/list.component.html:5 INTERPOLATION",
        ],
        "{found:?}"
    );
    // Element text, plain attribute values, the string and comment in the script, the Jinja
    // comment.
    assert_eq!(number(&found, "skippedTrivia"), 9, "{found:?}");
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let board = read(&root, "app/Board.vue");
    assert!(
        board.contains("\r\n      widgets: {{ gadgets.length }}\r\n"),
        "{board}"
    );
    assert!(
        board.contains("const gadgets: string[] = ['widgets'] // widgets\r\n"),
        "{board}"
    );
    assert_eq!(board.matches("\r\n").count(), board.matches('\n').count());
    let list = read(&root, "app/List.svelte");
    assert!(
        list.contains("<i title=\"widgets {gadgets.length}\">widgets</i>"),
        "{list}"
    );
    let html = read(&root, "app/list.component.html");
    assert!(html.contains("<li>widgets</li>"), "{html}");
    assert!(
        html.contains("title=\"widgets\">widgets</button>"),
        "{html}"
    );
    assert!(html.contains("{# widgets #}"), "{html}");
    remove_fixture_path(&root);
}

#[test]
fn a_component_name_is_code_in_its_tags_and_text_in_prose() {
    let vue = r#"<template>
  <section>VWidget docs<VWidget :size="2" /><v-widget /></section>
</template>
<script setup>
import VWidget from './VWidget.vue'
</script>
"#;
    let root = repository("bulk-markup-tags", &[("app/Page.vue", vue)]);
    let arguments = replace("\\bVWidget\\b", "VGadget", "app/");
    let found = call(&root, &arguments);
    assert_eq!(
        lines(&found),
        ["app/Page.vue:2 CODE", "app/Page.vue:5 CODE"],
        "{found:?}"
    );
    // The prose and the import path.
    assert_eq!(number(&found, "skippedTrivia"), 2, "{found:?}");
    remove_fixture_path(&root);
}

#[test]
fn markup_the_scan_cannot_read_is_listed_and_keeps_the_plan_partial() {
    let unclosed = r"<template>
  <p>{{ vwidget(1) }}</p>
  <p>{{ vwidget(2) </p>
  <p>vwidget text</p>
</template>
<script setup>
const vwidget = (n) => n
</script>
";
    let pug = r#"<template lang="pug">
p vwidget text
</template>
<script setup>
const vwidget = (n) => n
</script>
"#;
    let page = r#"<script type="text/x-template" id="t"><p>vwidget</p></script>
<script>const vwidget = (n) => n</script>
"#;
    let root = repository(
        "bulk-markup-unread",
        &[
            ("app/Unclosed.vue", unclosed),
            ("app/Pug.vue", pug),
            ("app/page.html", page),
        ],
    );
    let arguments = replace("\\bvwidget\\b", "vgadget", "app/");
    let found = call(&root, &arguments);
    assert_eq!(
        ids(&found),
        ["app/Unclosed.vue@2:8"],
        "only what precedes the unreadable markup is listed: {found:?}"
    );
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert_eq!(
        uncertain(&planned),
        [
            "app/Pug.vue:2 UNLEXED",
            "app/Pug.vue:5 UNLEXED",
            "app/Unclosed.vue:3 UNLEXED",
            "app/Unclosed.vue:4 UNLEXED",
            "app/Unclosed.vue:7 UNLEXED",
            "app/page.html:1 UNLEXED",
            "app/page.html:2 UNLEXED",
        ],
        "{planned:?}"
    );
    remove_fixture_path(&root);
}

const RUST_DOC: &str = r#"//! Widgets.
//!
//! ```
//! use fixture::fx_doc::dwidget as w;
//! assert_eq!(w(1), 2);
//! ```

/// Adds one.
///
/// ```
/// # use fixture::fx_doc::dwidget;
/// let name = "dwidget"; // dwidget
/// assert_eq!(dwidget(1), 2);
/// ```
///
/// ```text
/// dwidget(1) == 2
/// ```
///
/// ```rust,ignore
/// dwidget(9)
/// ```
pub fn dwidget(n: u32) -> u32 {
    n + 1
}

pub fn use_it() -> u32 {
    dwidget(2)
}
"#;

#[test]
fn a_rust_doc_test_is_code_and_is_replaced_with_the_code_it_tests() {
    for (name, source) in [
        ("bulk-doc-rs", RUST_DOC.to_owned()),
        ("bulk-doc-rs-crlf", RUST_DOC.replace('\n', "\r\n")),
    ] {
        let root = fixture_repository(
            name,
            &[
                ("Cargo.toml", MANIFEST),
                ("src/lib.rs", "pub mod fx_doc;\n"),
                ("src/fx_doc.rs", source.as_str()),
            ],
        );
        let arguments = replace("\\bdwidget\\b", "dgadget", "src/fx_doc.rs");
        let found = call(&root, &arguments);
        assert_eq!(
            lines(&found),
            [
                "src/fx_doc.rs:11 DOC_TEST",
                "src/fx_doc.rs:13 DOC_TEST",
                "src/fx_doc.rs:23 CODE",
                "src/fx_doc.rs:28 CODE",
                "src/fx_doc.rs:4 DOC_TEST",
            ],
            "{name}: {found:?}"
        );
        // The string and the comment in the doc test, the `text` block and the `ignore` block.
        assert_eq!(number(&found, "skippedTrivia"), 4, "{name}: {found:?}");
        let planned = plan_everything(&root, &arguments);
        assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
        assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
        apply(&root, &planned);
        let after = read(&root, "src/fx_doc.rs");
        for kept in [
            "//! use fixture::fx_doc::dgadget as w;",
            "/// # use fixture::fx_doc::dgadget;",
            "/// let name = \"dwidget\"; // dwidget",
            "/// assert_eq!(dgadget(1), 2);",
            "/// dwidget(1) == 2",
            "/// dwidget(9)",
            "pub fn dgadget(n: u32)",
            "    dgadget(2)",
        ] {
            assert!(after.contains(kept), "{name}: {kept}\n{after}");
        }
        assert_eq!(
            after.matches("\r\n").count(),
            source.matches("\r\n").count()
        );
        remove_fixture_path(&root);
    }
}

#[test]
fn a_rust_doc_test_the_scan_cannot_read_keeps_the_plan_partial() {
    let source = r"/**
 * Adds one.
 *
 * ```
 * assert_eq!(fixture::fx_block::dwidget(1), 2);
 * ```
 */
pub fn dwidget(n: u32) -> u32 { n + 1 }

/// ```
/// let v = (dwidget(1);
/// ```
pub fn other() {}
";
    let root = fixture_repository(
        "bulk-doc-rs-unread",
        &[
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", "pub mod fx_block;\n"),
            ("src/fx_block.rs", source),
        ],
    );
    let arguments = replace("\\bdwidget\\b", "dgadget", "src/");
    let found = call(&root, &arguments);
    assert_eq!(lines(&found), ["src/fx_block.rs:8 CODE"], "{found:?}");
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    assert_eq!(
        uncertain(&planned),
        ["src/fx_block.rs:11 DOC_TEST", "src/fx_block.rs:5 DOC_TEST"],
        "{planned:?}"
    );
    remove_fixture_path(&root);
}

const PYTHON_DOC: &str = r#"def dwidget(n):
    """Add one.

    >>> dwidget(1)
    2
    >>> for i in [1]:
    ...     print(dwidget(i), 'dwidget')  # dwidget
    2 dwidget
    """
    return n + 1


class Box:
    def size(self):
        """
        >>> Box().size() == dwidget(0)
        True
        """
        return dwidget(0)


if __name__ == '__main__':
    import doctest
    print(doctest.testmod())
"#;

#[test]
fn a_python_doctest_is_code_and_its_expected_output_is_listed() {
    for (name, source) in [
        ("bulk-doc-py", PYTHON_DOC.to_owned()),
        ("bulk-doc-py-crlf", PYTHON_DOC.replace('\n', "\r\n")),
    ] {
        let root = repository(name, &[("scripts/fx_doctest.py", source.as_str())]);
        let arguments = replace("\\bdwidget\\b", "dgadget", "scripts/");
        let found = call(&root, &arguments);
        assert_eq!(
            lines(&found),
            [
                "scripts/fx_doctest.py:1 CODE",
                "scripts/fx_doctest.py:16 DOC_TEST",
                "scripts/fx_doctest.py:19 CODE",
                "scripts/fx_doctest.py:4 DOC_TEST",
                "scripts/fx_doctest.py:7 DOC_TEST",
            ],
            "{name}: {found:?}"
        );
        // The string and the comment in the example.
        assert_eq!(number(&found, "skippedTrivia"), 2, "{name}: {found:?}");
        // The expected output prints the string, which a code-only replace leaves alone; the
        // scan cannot know that, so the plan says so.
        let planned = plan_everything(&root, &arguments);
        assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
        assert_eq!(
            uncertain(&planned),
            ["scripts/fx_doctest.py:8 DOC_TEST"],
            "{planned:?}"
        );
        apply(&root, &planned);
        let after = read(&root, "scripts/fx_doctest.py");
        for kept in [
            "    >>> dgadget(1)",
            "    ...     print(dgadget(i), 'dwidget')  # dwidget",
            "    2 dwidget",
            "        >>> Box().size() == dgadget(0)",
            "        return dgadget(0)",
        ] {
            assert!(after.contains(kept), "{name}: {kept}\n{after}");
        }
        remove_fixture_path(&root);
    }
}

#[test]
fn a_python_doctest_without_the_name_in_its_output_is_complete() {
    let source = "def dwidget(n):\n    \"\"\"\n    >>> dwidget(1)\n    2\n    \"\"\"\n    return n + 1\n\n\nprint(dwidget(2))\n";
    let root = repository("bulk-doc-py-complete", &[("scripts/fx.py", source)]);
    let arguments = replace("\\bdwidget\\b", "dgadget", "scripts/");
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    assert_eq!(number(&planned, "total"), 3, "{planned:?}");
    remove_fixture_path(&root);
}

const PYTHON_FORMAT: &str = r#"def nwidget(n):
    return n + 1


a = "{nwidget(1)}"
b = rb"{nwidget(2)}"
c = "{nwidget}".format(nwidget=3)
d = f"{{nwidget(4)}}"
e = nwidget(5)
# f"{nwidget(6)}"
g = ('{nwidget.real!r:>{width}}'
     .format_map({'nwidget': 1, 'width': 4}))
h = "{nwidget}"
print(a, b, c, d, e, g, h)
"#;

#[test]
fn a_python_format_field_is_listed_beside_the_keyword_that_fills_it() {
    // `"{nwidget}".format(nwidget=3)`: renaming the keyword and not the field raised KeyError
    // under a COMPLETE plan. Whether the field follows the keyword cannot be told from the
    // string (`format_map` takes a dict whose keys are strings), so it is listed.
    for (name, source) in [
        ("bulk-format-py", PYTHON_FORMAT.to_owned()),
        ("bulk-format-py-crlf", PYTHON_FORMAT.replace('\n', "\r\n")),
    ] {
        let root = repository(name, &[("scripts/fx_neg.py", source.as_str())]);
        let arguments = replace("\\bnwidget\\b", "ngadget", "scripts/");
        let found = call(&root, &arguments);
        assert_eq!(
            lines(&found),
            [
                "scripts/fx_neg.py:1 CODE",
                "scripts/fx_neg.py:7 CODE",
                "scripts/fx_neg.py:9 CODE",
            ],
            "{name}: {found:?}"
        );
        // Lines 5, 6, 8, 10, 12 and 13: strings no `format` call fills, and the comment.
        assert_eq!(number(&found, "skippedTrivia"), 6, "{name}: {found:?}");
        let planned = plan_everything(&root, &arguments);
        assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
        assert_eq!(
            uncertain(&planned),
            [
                "scripts/fx_neg.py:11 MAYBE_INTERPOLATION",
                "scripts/fx_neg.py:7 MAYBE_INTERPOLATION",
            ],
            "{planned:?}"
        );
        // include_trivia lists the field for an explicit choice.
        let everything = call(&root, &with(&arguments, "include_trivia", json!(true)));
        let field = everything
            .get("occurrences")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|occurrence| {
                number(occurrence, "line") == 7
                    && text(occurrence, "context") == "MAYBE_INTERPOLATION"
            })
            .map(|occurrence| text(occurrence, "id").to_owned());
        assert!(field.is_some(), "{everything:?}");
        remove_fixture_path(&root);
    }
}

fn warnings(value: &Value) -> Vec<&str> {
    value
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

#[test]
fn an_unreadable_file_outside_the_index_is_no_not_indexed_match() {
    let source = "pub fn widget() -> u32 {\n    1\n}\n\npub fn run() -> u32 {\n    widget()\n}\n";
    let root = fixture_repository(
        "bulk-outside-unreadable",
        &[("Cargo.toml", MANIFEST), ("src/lib.rs", source)],
    );
    fixture_bytes(&root, "docs/latin1.md", b"# caf\xE9\n\nwidget\n");
    let arguments = replace("\\bwidget\\b", "gadget", "");
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "status"), "PLANNED", "{planned:?}");
    assert_eq!(text(&planned, "completeness"), "PARTIAL", "{planned:?}");
    let warned = warnings(&planned);
    assert!(warned.contains(&"UNREADABLE_FILES"), "{planned:?}");
    assert!(
        !warned.contains(&"NOT_INDEXED_MATCHES"),
        "no file outside the index matched: {planned:?}"
    );
    remove_fixture_path(&root);
    // A manifest outside the index that does match is one.
    let manifest = format!("{MANIFEST}description = \"a widget\"\n");
    let root = fixture_repository(
        "bulk-outside-matched",
        &[("Cargo.toml", manifest.as_str()), ("src/lib.rs", source)],
    );
    let planned = plan_everything(&root, &arguments);
    let warned = warnings(&planned);
    assert!(warned.contains(&"NOT_INDEXED_MATCHES"), "{planned:?}");
    assert!(!warned.contains(&"UNREADABLE_FILES"), "{planned:?}");
    remove_fixture_path(&root);
}

const PYTHON_GROUPED: &str = r#"def nwidget(n):
    return n


a = ("{nwidget} "
     "x").format(nwidget=1)
b = "{nwidget}" " y".format(nwidget=2)
c = (
    "{nwidget}"  # the field
    "{n}"
).format_map({'nwidget': 3, 'n': 4})
d = "{nwidget}"
print(a, b, c, d)
"#;

#[test]
fn a_python_format_string_of_adjacent_or_grouped_literals_lists_its_fields() {
    // The literals of `("{nwidget} " "x")` are one string at run time, and `.format` fills all
    // of it: renaming the keyword alone raised KeyError under a COMPLETE plan.
    for (name, source) in [
        ("bulk-format-group", PYTHON_GROUPED.to_owned()),
        (
            "bulk-format-group-crlf",
            PYTHON_GROUPED.replace('\n', "\r\n"),
        ),
    ] {
        let root = repository(name, &[("scripts/fx_group.py", source.as_str())]);
        let arguments = replace("\\bnwidget\\b", "ngadget", "scripts/");
        let planned = plan_everything(&root, &arguments);
        assert_eq!(
            text(&planned, "completeness"),
            "PARTIAL",
            "{name}: {planned:?}"
        );
        assert_eq!(
            uncertain(&planned),
            [
                "scripts/fx_group.py:5 MAYBE_INTERPOLATION",
                "scripts/fx_group.py:7 MAYBE_INTERPOLATION",
                "scripts/fx_group.py:9 MAYBE_INTERPOLATION",
            ],
            "{name}: {planned:?}"
        );
        remove_fixture_path(&root);
    }
}

const RUST_INDENTED: &str = r"/// Adds one.
///
///     assert_eq!(fixture::fx_ind::dwidget(1), 2);
///
/// - an item
///
///     dwidget(7) goes on with the item, and is no code.
pub fn dwidget(n: u32) -> u32 {
    n + 1
}
";

#[test]
fn an_indented_rust_doc_block_is_a_doc_test_too() {
    // rustdoc compiles four spaces of indent after a blank line as Rust, like a fenced block.
    for (name, source) in [
        ("bulk-doc-indented", RUST_INDENTED.to_owned()),
        (
            "bulk-doc-indented-crlf",
            RUST_INDENTED.replace('\n', "\r\n"),
        ),
    ] {
        let root = fixture_repository(
            name,
            &[
                ("Cargo.toml", MANIFEST),
                ("src/lib.rs", "pub mod fx_ind;\n"),
                ("src/fx_ind.rs", source.as_str()),
            ],
        );
        let arguments = replace("\\bdwidget\\b", "dgadget", "src/fx_ind.rs");
        let found = call(&root, &arguments);
        assert_eq!(
            lines(&found),
            ["src/fx_ind.rs:3 DOC_TEST", "src/fx_ind.rs:8 CODE"],
            "{name}: {found:?}"
        );
        let planned = plan_everything(&root, &arguments);
        assert_eq!(
            text(&planned, "completeness"),
            "COMPLETE",
            "{name}: {planned:?}"
        );
        apply(&root, &planned);
        let after = read(&root, "src/fx_ind.rs");
        assert!(
            after.contains("///     assert_eq!(fixture::fx_ind::dgadget(1), 2);"),
            "{after}"
        );
        assert!(after.contains("///     dwidget(7) goes on"), "{after}");
        remove_fixture_path(&root);
    }
}

#[test]
fn a_component_stylesheet_is_text_beside_its_script() {
    // `.vwidget` names what the template's class attribute names: renaming the one and not the
    // other breaks the page, so the default scan leaves both alone.
    let vue = "<template><p class=\"vwidget\">x</p></template>\n<script setup>\nconst vwidget = 1\n</script>\n<style scoped>\n.vwidget { color: red }\n</style>\n";
    let root = repository("bulk-vue-style", &[("scripts/FxStyle.vue", vue)]);
    let arguments = replace("\\bvwidget\\b", "vgadget", "scripts/");
    let found = call(&root, &arguments);
    assert_eq!(lines(&found), ["scripts/FxStyle.vue:3 CODE"], "{found:?}");
    let planned = plan_everything(&root, &arguments);
    assert_eq!(text(&planned, "completeness"), "COMPLETE", "{planned:?}");
    apply(&root, &planned);
    let after = read(&root, "scripts/FxStyle.vue");
    assert!(after.contains("const vgadget = 1"), "{after}");
    assert!(after.contains(".vwidget { color: red }"), "{after}");
    assert!(after.contains("class=\"vwidget\""), "{after}");
    remove_fixture_path(&root);
}
