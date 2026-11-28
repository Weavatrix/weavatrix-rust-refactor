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
fn html_binding_attributes_are_code_and_plain_attributes_are_text() {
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
            (2, Code),
            (3, Interpolation),
            (3, Interpolation),
            (3, Code),
            (4, Comment),
        ]
    );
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
