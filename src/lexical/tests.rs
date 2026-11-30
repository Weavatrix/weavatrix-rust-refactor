//! Every context on realistic snippets, one language at a time.

use super::Context::{Code, Comment, Interpolation, StringText};
use super::{Context, occurrences, repository_occurrences, scan};

/// `(line, context)` of every occurrence, checking each span really spells the name.
fn seen(path: &str, source: &str, name: &str) -> Vec<(u32, Context)> {
    occurrences(path, source, name)
        .into_iter()
        .map(|occurrence| {
            assert_eq!(&source[occurrence.start..occurrence.end], name);
            (occurrence.line, occurrence.context)
        })
        .collect()
}

#[test]
fn typescript_templates_comments_strings_and_regexes() {
    let source = "import { users } from './store';\n\
// users are loaded lazily\n\
export function render(): string {\n\
  const title = \"all users\";\n\
  return `<ul>${users.map((u) => `<li>${u.name} of users</li>`).join('')}</ul>`;\n\
}\n\
const $users = /users/g;\n\
type Key = `key-${typeof users}`;\n\
const nested = `${ { a: users }['a'] } users`;\n";
    assert_eq!(
        seen("src/view.ts", source, "users"),
        vec![
            (1, Code),
            (2, Comment),
            (4, StringText),
            (5, Interpolation),
            (5, StringText),
            (7, StringText),
            (8, Interpolation),
            (9, Interpolation),
            (9, StringText),
        ]
    );
}

#[test]
fn javascript_dollar_is_part_of_the_name() {
    let source = "const $x = 1;\nconst x = $x + x;\n";
    assert_eq!(seen("a.js", source, "x"), vec![(2, Code), (2, Code)]);
    assert_eq!(seen("a.js", source, "$x"), vec![(1, Code), (2, Code)]);
}

#[test]
fn rust_format_strings_byte_strings_and_doc_comments() {
    let source = "/// Returns users.\n\
pub fn load(users: &[u8]) -> String {\n\
    // users here\n\
    let a = format!(\"{users:?} and {} users\", 1);\n\
    let b = b\"\\\"users\\\"\";\n\
    let c = br#\"users \"quoted\" users\"#;\n\
    let d = format!(\"{:>users$}\", 1);\n\
    let e = '\"';\n\
    /* block users /* nested users */ users */\n\
    users.len().to_string()\n\
}\n";
    assert_eq!(
        seen("src/lib.rs", source, "users"),
        vec![
            (1, Comment),
            (2, Code),
            (3, Comment),
            (4, Interpolation),
            (4, StringText),
            (5, StringText),
            (6, StringText),
            (6, StringText),
            (7, Interpolation),
            (9, Comment),
            (9, Comment),
            (9, Comment),
            (10, Code),
        ]
    );
}

#[test]
fn rust_byte_string_escapes_do_not_shift_what_follows() {
    // The tokenizer reads `b"\""` as a raw string and ends it one quote early; proc_macro2
    // does not, so the identifier after it stays code.
    let source = "fn f() -> usize {\n    let quote = b\"\\\"\";\n    quote.len() + users()\n}\n";
    assert_eq!(seen("src/a.rs", source, "users"), vec![(3, Code)]);
}

#[test]
fn rust_raw_identifiers_and_prefixes() {
    let source = "fn r#match() {}\nfn g() { r#match(); let b = b'b'; let r = r\"r\"; }\n";
    assert_eq!(
        seen("src/a.rs", source, "match"),
        vec![(1, Code), (2, Code)]
    );
    // `b` in `b'b'` is a prefix, the quoted `b` is text; the binding `b` is code.
    assert_eq!(
        seen("src/a.rs", source, "b"),
        vec![(2, Code), (2, StringText)]
    );
    assert_eq!(
        seen("src/a.rs", source, "r"),
        vec![(2, Code), (2, StringText)]
    );
}

#[test]
fn rust_falls_back_to_the_tokenizer_when_it_does_not_lex() {
    // An unbalanced brace: proc_macro2 refuses, the tokenizer still classifies.
    let source = "fn f() {\n    // users\n    let s = \"users\";\n    users(\n";
    assert_eq!(
        seen("src/a.rs", source, "users"),
        vec![(2, Comment), (3, StringText), (4, Code)]
    );
    assert_eq!(
        scan("src/a.rs", source, "users", false),
        occurrences("src/a.rs", source, "users")
    );
}

#[test]
fn rust_crlf_and_a_byte_order_mark_keep_offsets() {
    let source = "\u{feff}// users\r\nfn users() {}\r\n";
    let found = occurrences("src/a.rs", source, "users");
    assert_eq!(
        found
            .iter()
            .map(|occurrence| (occurrence.line, occurrence.context))
            .collect::<Vec<_>>(),
        vec![(1, Comment), (2, Code)]
    );
    for occurrence in found {
        assert_eq!(&source[occurrence.start..occurrence.end], "users");
    }
}

#[test]
fn python_f_strings_docstrings_and_prefixes() {
    let source = "import users  # users are imported\n\
@users.route(\"/users\")\n\
def show(name):\n\
    \"\"\"Docstring mentions users.\"\"\"\n\
    label = f\"{users.count()!r:>{width}} users {{users}}\"\n\
    raw = rf'{users}\\d'\n\
    plain = r\"{users}\"\n\
    data = b\"users\"\n\
    spec = f\"{value:{users}}\"\n\
    compare = f\"{a != users}\"\n\
    return users\n";
    assert_eq!(
        seen("app/views.py", source, "users"),
        vec![
            (1, Code),
            (1, Comment),
            (2, Code),
            (2, StringText),
            (4, StringText),
            (5, Interpolation),
            (5, StringText),
            (5, StringText),
            (6, Interpolation),
            (7, StringText),
            (8, StringText),
            (9, Interpolation),
            (10, Interpolation),
            (11, Code),
        ]
    );
}

#[test]
fn a_python_string_prefix_is_not_an_occurrence() {
    let source = "f = 1\nprint(f\"{f}\", rb\"f\")\n";
    assert_eq!(
        seen("a.py", source, "f"),
        vec![(1, Code), (2, Interpolation), (2, StringText)]
    );
}

#[test]
fn nested_quotes_inside_holes_do_not_end_the_literal() {
    // Python 3.12 reuses the outer quote inside a field; the tokenizer ends the string there.
    let python = "x = f\"{d[\"users\"]} users\"\nusers = 1\n";
    assert_eq!(
        seen("a.py", python, "users"),
        vec![(1, StringText), (1, StringText), (2, Code)]
    );
    let swift = "print(\"\\(f(\"users\")) users\")\nlet users = 1\n";
    assert_eq!(
        seen("a.swift", swift, "users"),
        vec![(1, StringText), (1, StringText), (2, Code)]
    );
}

#[test]
fn go_strings_raw_strings_and_comments() {
    let source = "package main\n\
\n\
import \"fmt\"\n\
\n\
// users lists users\n\
func users() []string { return nil }\n\
\n\
func main() {\n\
\tfmt.Println(\"users\", `raw users`)\n\
\t_ = users() /* users */\n\
}\n";
    assert_eq!(
        seen("cmd/main.go", source, "users"),
        vec![
            (5, Comment),
            (5, Comment),
            (6, Code),
            (9, StringText),
            (9, StringText),
            (10, Code),
            (10, Comment),
        ]
    );
}

#[test]
fn java_annotations_javadoc_and_text_blocks() {
    let source = "/** Javadoc names users. */\n\
@Users\n\
public class Service {\n\
    private final List<User> users = new ArrayList<>();\n\
    String s = \"users\";\n\
    String t = \"\"\"\n\
        users text block\n\
        \"\"\";\n\
    int count() { return users.size(); }\n\
}\n";
    assert_eq!(
        seen("src/Service.java", source, "users"),
        vec![
            (1, Comment),
            (4, Code),
            (5, StringText),
            (7, StringText),
            (9, Code),
        ]
    );
    assert_eq!(seen("src/Service.java", source, "Users"), vec![(2, Code)]);
}

#[test]
fn csharp_interpolated_verbatim_and_escaped_strings() {
    let source = "// users\n\
var users = GetUsers();\n\
var a = $\"Count: {users.Count,5:N0} users\";\n\
var b = $@\"C:\\{users}\\path\";\n\
var c = @\"users\";\n\
var d = \"{users}\";\n\
var e = $\"{{users}}\";\n\
var f = $\"{(users.Any() ? \"some users\" : \"none\")}\";\n";
    assert_eq!(
        seen("src/Report.cs", source, "users"),
        vec![
            (1, Comment),
            (2, Code),
            (3, Interpolation),
            (3, StringText),
            (4, Interpolation),
            (5, StringText),
            (6, StringText),
            (7, StringText),
            (8, Interpolation),
            (8, StringText),
        ]
    );
}

#[test]
fn swift_kotlin_and_dart_interpolations() {
    let swift = "let users = [String]()\nprint(\"count \\(users.count) users\")\n";
    assert_eq!(
        seen("App/View.swift", swift, "users"),
        vec![(1, Code), (2, Interpolation), (2, StringText)]
    );
    let kotlin = "val users = listOf<String>()\n\
println(\"$users and ${users.size} users\") // users\n\
val raw = \"\\$users\"\n";
    assert_eq!(
        seen("src/Main.kt", kotlin, "users"),
        vec![
            (1, Code),
            (2, Interpolation),
            (2, Interpolation),
            (2, StringText),
            (2, Comment),
            (3, StringText),
        ]
    );
    let dart = "var users = [];\nprint('$users ${users.length} users');\n";
    assert_eq!(
        seen("lib/main.dart", dart, "users"),
        vec![
            (1, Code),
            (2, Interpolation),
            (2, Interpolation),
            (2, StringText)
        ]
    );
}

#[test]
fn shell_and_terraform_interpolations() {
    let shell =
        "users=\"a\"\necho \"$users ${users} $(count users) users\" # users\necho 'users'\n";
    assert_eq!(
        seen("scripts/run.sh", shell, "users"),
        vec![
            (1, Code),
            (2, Interpolation),
            (2, Interpolation),
            (2, Interpolation),
            (2, StringText),
            (2, Comment),
            (3, StringText),
        ]
    );
    // In HCL `-` is a name character: `a-users` is one identifier and holds no `users`.
    let terraform = "name = \"${var.users} users ${a-users}\"\n# users\n";
    assert_eq!(
        seen("main.tf", terraform, "users"),
        vec![(1, Interpolation), (1, StringText), (2, Comment)]
    );
}

#[test]
fn html_binding_attributes_are_code_and_plain_attributes_and_text_are_not() {
    let source = "<template>\n\
  <div :title=\"app.users.length\" @click=\"load(users)\" class=\"users\">{{ users }}</div>\n\
  <button onclick=\"save(users)\" [hidden]=\"!users\">users</button>\n\
  <!-- users -->\n\
</template>\n";
    assert_eq!(
        seen("src/List.vue", source, "users"),
        vec![
            (2, Interpolation),
            (2, Interpolation),
            (2, StringText),
            (2, Interpolation),
            (3, Interpolation),
            (3, Interpolation),
            (3, StringText),
            (4, Comment),
        ]
    );
}

#[test]
fn vue_template_text_is_text_and_its_script_and_expressions_are_code() {
    let source = "<template>\n\
  <p title=\"users text\">users say {{ users.length }} isn't it</p>\n\
  <users v-for=\"u in users\" :key=\"u\" @click=\"pick(users)\">users</users>\n\
  <template v-if=\"users\"><b>users</b></template>\n\
</template>\n\
<script setup lang=\"ts\">\n\
import { users } from './store'\n\
const label: string = 'users' // users\n\
</script>\n\
<style scoped>\n\
.users { color: red } /* users */\n\
</style>\n";
    let expected = vec![
        (2, StringText),
        (2, StringText),
        (2, Interpolation),
        (3, Code),
        (3, Interpolation),
        (3, Interpolation),
        (3, StringText),
        (3, Code),
        (4, Interpolation),
        (4, StringText),
        (7, Code),
        (8, StringText),
        (8, Comment),
        // a stylesheet is no script: `.users` names what the markup's class attribute names
        (11, StringText),
        (11, StringText),
    ];
    assert_eq!(seen("src/List.vue", source, "users"), expected);
    // ... except the argument of `v-bind()`, which runs the component's script
    let bound =
        "<template><i/></template>\n<style>\n.a { color: v-bind(users) } .users {}\n</style>\n";
    let reading = super::reading("src/List.vue", bound);
    assert_eq!(reading.unread_from, bound.find("users)"));
    assert_eq!(
        seen("src/List.vue", bound, "users")
            .into_iter()
            .map(|(_, context)| context)
            .collect::<Vec<_>>(),
        [Code, StringText]
    );
    // The same file with CRLF line ends reads the same.
    let crlf = source.replace('\n', "\r\n");
    assert_eq!(seen("src/List.vue", &crlf, "users"), expected);
    assert_eq!(super::reading("src/List.vue", &crlf).unread_from, None);
}

#[test]
fn svelte_markup_text_is_text_and_braces_are_code() {
    let source = "<script>\n\
  import { users } from './store'\n\
</script>\n\
<p class=\"users {users.length}\" on:click={() => users.pop()}>users: {users.length}</p>\n\
{#each users as user (user)}<i>users</i>{/each}\n\
<input bind:value={users} title='users' />\n";
    assert_eq!(
        seen("src/List.svelte", source, "users"),
        vec![
            (2, Code),
            (4, StringText),
            (4, Interpolation),
            (4, Interpolation),
            (4, StringText),
            (4, Interpolation),
            (5, Interpolation),
            (5, StringText),
            (6, Interpolation),
            (6, StringText),
        ]
    );
}

#[test]
fn an_html_page_reads_text_as_text_and_scripts_handlers_and_templates_as_code() {
    let source = "<!doctype html>\n\
<html><body>\n\
<p>users text, don't panic</p>\n\
<script type=\"module\">\n\
import { users } from './store.js'\n\
document.title = String(users) // users\n\
</script>\n\
<p>it's users</p>\n\
<button onclick=\"users()\" title=\"users\">users</button>\n\
<a href=\"javascript:users()\">users</a> <a href=\"/users\">x</a>\n\
@if (users.length > 0) { <i>users</i> } @else if (!users) { none }\n\
@for (u of users; track u) { {{ u }} } @let all = users;\n\
{% for u in users %}users{% endfor %} {# users #} me@users.example\n\
<![CDATA[ users > 1 ]]>\n\
</body></html>\n";
    assert_eq!(
        seen("public/index.html", source, "users"),
        vec![
            (3, StringText),
            (5, Code),
            (6, Code),
            (6, Comment),
            (8, StringText),
            (9, Interpolation),
            (9, StringText),
            (9, StringText),
            (10, Interpolation),
            (10, StringText),
            (10, StringText),
            (11, Interpolation),
            (11, StringText),
            (11, Interpolation),
            (12, Interpolation),
            (12, Interpolation),
            (13, Interpolation),
            (13, StringText),
            (13, Comment),
            (13, StringText),
            (14, StringText),
        ]
    );
    assert_eq!(
        super::reading("public/index.html", source).unread_from,
        None
    );
}

#[test]
fn markup_that_cannot_be_read_is_code_from_where_it_starts() {
    // An unclosed `{{` hides whether what follows is text: from there on every byte is code,
    // and the reading says where that began.
    let source = "<p>users</p>\n<p>{{ users </p>\n<p>users</p>\n";
    assert_eq!(
        seen("src/A.vue", source, "users"),
        vec![(1, StringText), (2, Code), (3, Code)]
    );
    assert_eq!(
        super::reading("src/A.vue", source).unread_from,
        source.find("{{")
    );
    // A template in another language, and a script of a type nobody reads.
    let pug = "<template lang=\"pug\">\np users\n</template>\n";
    assert_eq!(seen("src/B.vue", pug, "users"), vec![(2, Code)]);
    assert_eq!(super::reading("src/B.vue", pug).unread_from, Some(0));
    let template = "<script type=\"text/x-template\"><p>users</p></script>\n<p>users</p>\n";
    assert_eq!(
        seen("index.html", template, "users"),
        vec![(1, Code), (2, StringText)]
    );
    assert!(super::reading("index.html", template).unread_from.is_some());
}

#[test]
fn prose_is_documentation() {
    let source = "# Users\n\nCall `users()` to list users.\n";
    assert_eq!(
        seen("README.md", source, "users"),
        vec![(3, Comment), (3, Comment)]
    );
}

#[test]
fn an_unknown_extension_uses_the_trivia_scanner() {
    let source = "{\"users\": 1}\n// users\nusers: 2\n";
    assert_eq!(
        seen("config.json5", source, "users"),
        vec![(1, StringText), (2, Comment), (3, Code)]
    );
}

#[test]
fn word_boundaries_follow_the_language() {
    let css = ".users-list { color: red; }\n.users { color: blue; }\n";
    assert_eq!(seen("a.css", css, "users"), vec![(2, Code)]);
    assert_eq!(
        seen("a.rs", "fn users_v2() {}\nfn users() {}\n", "users"),
        vec![(2, Code)]
    );
    assert!(occurrences("a.rs", "fn f() {}\n", "").is_empty());
    assert!(occurrences("a.rs", "fn f() {}\n", "absent").is_empty());
}

#[test]
fn multi_byte_text_keeps_spans_on_character_boundaries() {
    let source = "// café users\nconst s = `é${users}é`; // ü users\n";
    assert_eq!(
        seen("a.ts", source, "users"),
        vec![(1, Comment), (2, Interpolation), (2, Comment)]
    );
}

#[test]
fn context_names_are_stable() {
    assert_eq!(Code.as_str(), "CODE");
    assert_eq!(Interpolation.as_str(), "INTERPOLATION");
    assert_eq!(StringText.as_str(), "STRING");
    assert_eq!(Comment.as_str(), "COMMENT");
    assert!(Code.is_code() && Interpolation.is_code());
    assert!(!StringText.is_code() && !Comment.is_code());
}

#[test]
fn the_repository_scan_reads_every_indexed_file_and_names_the_unreadable() {
    let root = crate::test_support::fixture_repository(
        "lexical",
        &[
            ("src/lib.rs", "pub mod a;\npub mod gone;\n"),
            (
                "src/a.rs",
                "/// helper docs\npub fn helper() -> u32 {\n    1\n}\n",
            ),
            ("src/gone.rs", "pub fn helper2() {}\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
            ),
        ],
    );
    let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
    crate::test_support::remove_fixture_path(&root.join("src/gone.rs"));
    let (found, unreadable) = repository_occurrences(engine.state(), "helper");
    let seen = found
        .iter()
        .map(|found| {
            (
                found.file.as_str(),
                found.occurrence.line,
                found.occurrence.context,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(seen, vec![("src/a.rs", 1, Comment), ("src/a.rs", 2, Code)]);
    assert_eq!(unreadable, vec!["src/gone.rs".to_owned()]);
    crate::test_support::remove_fixture_path(&root);
}

/// Fails unless [`code_only`], [`super::Classified`] and [`super::context_ranges`] tell every
/// occurrence of `name` the same story [`occurrences`] tells.
fn agrees(path: &str, source: &str, name: &str) {
    let found = occurrences(path, source, name);
    let classified = super::Classified::new(path, source);
    assert_eq!(classified.occurrences(name), found, "{path}: Classified");
    let code = super::code_only(path, source);
    let ranges = super::context_ranges(path, source);
    for occurrence in &found {
        let kept = &code[occurrence.start..occurrence.end] == name;
        assert_eq!(
            kept,
            occurrence.context.is_code(),
            "{path}: code_only at line {} ({:?})",
            occurrence.line,
            occurrence.context
        );
        let listed = ranges
            .iter()
            .find(|(start, end, _)| *start <= occurrence.start && occurrence.start < *end)
            .map_or(Code, |range| range.2);
        assert_eq!(
            listed, occurrence.context,
            "{path}: context_ranges at line {}",
            occurrence.line
        );
    }
}

#[test]
fn jsx_text_is_text_and_its_expression_containers_are_code() {
    let source = "export const A = () => <p>see http://widget.example {widget()}</p>\n\
export const B = () => <p>a // b {widget()} it's</p>\n\
export const C = () => <p>/* {widget()} */</p>\n\
export const D = () => <a href=\"http://widget.example\" title='widget'>{/* widget */ widget()}</a>\n\
export const E = () => <p>copies src/* into dist</p>\n\
const after = widget()\n\
export const F = () => <p>\n  see https://example.com and {widget()}\n</p>\n\
export const G = () => <p>{`t ${widget()}`} \"quote {cond && <b>widget {widget()}</b>}</p>\n";
    for path in ["v.jsx", "v.tsx", "v.js"] {
        assert_eq!(
            seen(path, source, "widget"),
            vec![
                (1, StringText),
                (1, Code),
                (2, Code),
                (3, Code),
                (4, StringText),
                (4, StringText),
                (4, Comment),
                (4, Code),
                (6, Code),
                (8, Code),
                (10, Interpolation),
                (10, StringText),
                (10, Code),
            ],
            "{path}"
        );
        agrees(path, source, "widget");
    }
}

#[test]
fn an_unclosed_block_comment_in_jsx_text_hides_nothing() {
    let source = "export function widget() { return 1 }\n\
export const A = () => <p>copies src/* into dist</p>\n\
export const B = () => widget()\n\
export function C() {\n  return widget() + 1\n}\n\
const a = widget() // widget\n";
    for path in ["v.jsx", "v.tsx", "v.js"] {
        assert_eq!(
            seen(path, source, "widget"),
            vec![(1, Code), (3, Code), (5, Code), (7, Code), (7, Comment)],
            "{path}"
        );
        agrees(path, source, "widget");
        assert!(
            super::code_only(path, source).contains("return widget() + 1"),
            "{path}"
        );
    }
}

#[test]
fn jsx_tag_names_are_code_and_text_between_tags_is_not() {
    let source = "import Widget from './w'\n\
const a = <Widget.Item key=\"Widget\" {...rest}>Widget</Widget.Item>\n\
const b = <><Widget /> Widget's</>\n\
const c = <Select<Widget> value={Widget} />\n";
    for path in ["v.jsx", "v.tsx"] {
        assert_eq!(
            seen(path, source, "Widget"),
            vec![
                (1, Code),
                (2, Code),
                (2, StringText),
                (2, StringText),
                (2, Code),
                (3, Code),
                (3, StringText),
                (4, Code),
                (4, Code),
            ],
            "{path}"
        );
        agrees(path, source, "Widget");
    }
}

#[test]
fn type_syntax_that_looks_like_a_tag_stays_code() {
    // A generic arrow in a .tsx file, a generic function type, generic calls and a comparison
    // are no JSX: the comments after them stay comments and the code stays code.
    let tsx = "const id = <T,>(x: T) => x; // widget\n\
const id2 = <T extends object>(x: T) => x; // widget\n\
type F = <T>(x: T) => T; // widget\n\
function g<T>(x: T): Array<T> { return [x] } // widget\n\
const n = a < widget ? 1 : 2; // widget\n\
const m = useState<string>(widget); // widget\n";
    assert_eq!(
        seen("v.tsx", tsx, "widget"),
        vec![
            (1, Comment),
            (2, Comment),
            (3, Comment),
            (4, Comment),
            (5, Code),
            (5, Comment),
            (6, Code),
            (6, Comment),
        ]
    );
    agrees("v.tsx", tsx, "widget");
    // A .ts file has no JSX at all: `<Widget>value` is a type assertion.
    let ts =
        "const v = <Widget>widget; // widget\nconst w = <Widget>(widget as Widget); // 'widget\n";
    assert_eq!(
        seen("v.ts", ts, "widget"),
        vec![(1, Code), (1, Comment), (2, Code), (2, Comment)]
    );
    agrees("v.ts", ts, "widget");
}

#[test]
fn jsx_that_cannot_be_read_is_code_never_trivia() {
    // No closing tag: where the text ends is unknown, so nothing after the tag is called a
    // comment or a string.
    let source = "export const A = () => <p>a // b {widget()}\nconst B = widget() // widget\n";
    for path in ["v.jsx", "v.tsx", "v.js"] {
        assert_eq!(
            seen(path, source, "widget"),
            vec![(1, Code), (2, Code), (2, Code)],
            "{path}"
        );
        agrees(path, source, "widget");
    }
}

#[test]
fn a_react_component_reads_markup_containers_and_comments_apart() {
    let source = "import React, { useState } from 'react';\n\
// widget comment\n\
export default function App({ items }) {\n\
  const [open, setOpen] = useState(false);\n\
  return (\n\
    <div className=\"app\" onClick={() => setOpen(!open)}>\n\
      {/* widget here */}\n\
      {items.map((item) => (\n\
        <Item key={item.id} {...item} label={`#${widget}`} />\n\
      ))}\n\
      <p>Don't forget: a // b, see https://x.io/*</p>\n\
      {open && <Modal title='x' onClose={() => setOpen(false)}>widget text</Modal>}\n\
      <input disabled value={widget} />\n\
      <svg:rect xlink:href=\"#widget\" />\n\
      <>\n\
        <Foo.Bar aria-label=\"widget\" /* widget */ data-x={widget} />\n\
      </>\n\
    </div>\n\
  );\n\
}\n\
const after = widget; // widget\n";
    for path in ["v.jsx", "v.js", "v.tsx"] {
        assert_eq!(
            seen(path, source, "widget"),
            vec![
                (2, Comment),
                (7, Comment),
                (9, Interpolation),
                (12, StringText),
                (13, Code),
                (14, StringText),
                (16, StringText),
                (16, Comment),
                (16, Code),
                (21, Code),
                (21, Comment),
            ],
            "{path}"
        );
        agrees(path, source, "widget");
        assert_eq!(super::reading(path, source).unread_from, None, "{path}");
    }
}

#[test]
fn typescript_function_types_and_generic_components_in_tsx_stay_code() {
    let source = "interface Props<T> { render: <U>(x: U) => T; widget: number }\n\
interface Call { <T>(x: T): T } // widget\n\
export function List<T,>({ items }: { items: T[] }) {\n\
  return <ul>{items.map((x, i) => <li key={i}>{String(x)} widget</li>)}</ul>;\n\
}\n\
const ref = useRef<HTMLDivElement>(null); // widget\n\
const n = 1 < 2 ? widget : 0;\n\
const el = <Select<Widget> value={widget} />; // widget\n";
    assert_eq!(
        seen("v.tsx", source, "widget"),
        vec![
            (1, Code),
            (2, Comment),
            (4, StringText),
            (6, Comment),
            (7, Code),
            (8, Code),
            (8, Comment),
        ]
    );
    agrees("v.tsx", source, "widget");
    assert_eq!(super::reading("v.tsx", source).unread_from, None);
}

#[test]
fn markup_nested_past_the_bound_is_code_and_never_overflows() {
    let depth = 400;
    let mut source = String::from("const v = ");
    source.push_str(&"<a>".repeat(depth));
    source.push_str("x // widget {widget}");
    source.push_str(&"</a>".repeat(depth));
    source.push_str(";\nconst w = widget; // widget\n");
    let reading = super::reading("v.jsx", &source);
    assert_eq!(reading.unread_from, source.find('<'));
    assert!(
        seen("v.jsx", &source, "widget")
            .iter()
            .all(|(_, context)| *context == Code),
        "nothing after unread markup is trivia"
    );
    agrees("v.jsx", &source, "widget");
}

#[test]
fn many_type_signatures_in_tsx_stay_bounded_and_safe() {
    // Each `<T>(x: T) => T` is tried as an element first. The tries are bounded: what the
    // budget leaves unread is code, never a comment the scan may skip.
    let line = "type F = <T>(x: T) => T; // widget\n";
    let source = line.repeat(2_000);
    let started = std::time::Instant::now();
    let found = seen("v.tsx", &source, "widget");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(found.len(), 2_000);
    let reading = super::reading("v.tsx", &source);
    let unread = reading.unread_from.unwrap_or(source.len());
    for occurrence in occurrences("v.tsx", &source, "widget") {
        let expected = if occurrence.start < unread {
            Comment
        } else {
            Code
        };
        assert_eq!(occurrence.context, expected, "line {}", occurrence.line);
    }
    assert!(
        unread > source.len() / 50,
        "the first signatures read as type syntax"
    );
}

#[test]
fn a_typescript_file_reads_no_markup() {
    let source = "const v = <Widget>value; // widget\nconst s = '<p>widget</p>';\n";
    assert_eq!(
        seen("v.ts", source, "widget"),
        vec![(1, Comment), (2, StringText)]
    );
    assert_eq!(
        super::reading("v.ts", source),
        super::reading("v.mts", source)
    );
    assert!(super::reading("v.ts", source).markup.is_empty());
}

#[test]
fn a_file_classified_once_answers_as_occurrences_does() {
    let cases = [
        (
            "src/a.rs",
            "/// [`gamma`]\nuse x::gamma;\nfn f() {\n    println!(\"{gamma}\");\n    let s = \"gamma\";\n    gamma()\n}\n",
            "gamma",
        ),
        (
            "src/a.ts",
            "import { users } from './s';\n// users\nconst t = `${users}`;\n",
            "users",
        ),
        (
            "pkg/a.py",
            "from os import sep\nprint(f\"{sep}\", 'sep')  # sep\n",
            "sep",
        ),
        ("src/A.kt", "import a.b.C\nval s = \"$C\"\n", "C"),
        ("notes.md", "Call `gamma` first.\n", "gamma"),
        (
            "src/v.tsx",
            "import { Card } from './c';\nconst v = <p>Card's // {Card}</p>;\n",
            "Card",
        ),
    ];
    for (path, source, name) in cases {
        let classified = super::Classified::new(path, source);
        assert_eq!(classified.source(), source);
        assert_eq!(
            classified.occurrences(name),
            occurrences(path, source, name),
            "{path}"
        );
        assert!(classified.occurrences("").is_empty());
        assert!(classified.occurrences("absent").is_empty());
    }
}
