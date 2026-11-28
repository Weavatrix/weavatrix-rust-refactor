use super::{DeclarationRange, body_range, locate, removal_span};

fn located(source: &str, path: &str, name: &str, line: u32) -> DeclarationRange {
    locate(source, path, name, line).expect("declaration")
}

fn removed(source: &str, path: &str, name: &str, line: u32) -> String {
    let range = located(source, path, name, line);
    let (start, end) = removal_span(source, &range).expect("a proven span");
    format!("{}{}", &source[..start], &source[end..])
}

// ---------------------------------------------------------------------------------------------
// What a deletion removes
// ---------------------------------------------------------------------------------------------

#[test]
fn removing_a_rust_test_takes_its_attribute_and_docs_and_one_blank_line() {
    let source =
        "fn keep() {}\n\n/// Docs.\n#[test]\nfn gone() {\n    assert!(true);\n}\n\nfn after() {}\n";
    assert_eq!(
        removed(source, "src/lib.rs", "gone", 5),
        "fn keep() {}\n\nfn after() {}\n"
    );
}

#[test]
fn removing_an_indented_method_keeps_its_neighbours_parseable() {
    let source = "impl A {\n    #[inline]\n    pub fn gone(&self) -> u32 {\n        1\n    }\n\n    fn keep(&self) {}\n}\n";
    assert_eq!(
        removed(source, "src/lib.rs", "gone", 3),
        "impl A {\n\n    fn keep(&self) {}\n}\n"
    );
}

#[test]
fn removing_a_python_def_takes_its_whole_body_and_decorator() {
    let source = "def keep():\n    return 0\n\n\n@cache\ndef gone(x):\n    y = x + 1\n    return y\n\n\ndef after():\n    return 2\n";
    let after = removed(source, "pkg/m.py", "gone", 6);
    assert!(
        !after.contains("gone") && !after.contains("@cache") && !after.contains("y = x"),
        "{after}"
    );
    assert!(after.contains("def keep():\n    return 0\n") && after.contains("def after():"));
}

#[test]
fn a_crlf_deletion_takes_whole_lines_and_leaves_no_stray_carriage_return() {
    let source = "fn keep() {}\r\n\r\n/// Docs.\r\n#[test]\r\nfn gone() {\r\n    assert!(true);\r\n}\r\n\r\nfn after() {}\r\n";
    assert_eq!(
        removed(source, "src/lib.rs", "gone", 5),
        "fn keep() {}\r\n\r\nfn after() {}\r\n"
    );
    let python = "def keep():\r\n    return 0\r\n\r\n\r\n@cache\r\ndef gone(x):\r\n    y = x\r\n    return y\r\n\r\n\r\ndef after():\r\n    return 2\r\n";
    let after = removed(python, "pkg/m.py", "gone", 6);
    assert!(
        !after.contains("gone") && !after.contains("@cache") && !after.contains("y = x"),
        "{after:?}"
    );
    assert!(
        after.starts_with("def keep():\r\n    return 0\r\n"),
        "{after:?}"
    );
    assert!(
        after.ends_with("\r\ndef after():\r\n    return 2\r\n"),
        "{after:?}"
    );
    assert_eq!(
        after.matches('\r').count(),
        after.matches('\n').count(),
        "every line still ends in CRLF: {after:?}"
    );
}

#[test]
fn the_first_item_of_a_file_is_removed_with_its_attributes() {
    let source = "/// Docs.\n#[inline]\nfn gone() {}\n\nfn after() {}\n";
    assert_eq!(removed(source, "src/lib.rs", "gone", 3), "fn after() {}\n");
    let python = "@dec\ndef gone():\n    pass\n\n\ndef after():\n    pass\n";
    let after = removed(python, "pkg/m.py", "gone", 2);
    assert_eq!(after.trim_start(), "def after():\n    pass\n", "{after:?}");
}

#[test]
fn the_last_item_without_a_trailing_newline_is_removed_whole() {
    // One trailing blank line may stay: a span never reaches above its own first line.
    let source = "fn keep() {}\n\nfn gone() {\n    1;\n}";
    assert_eq!(removed(source, "src/lib.rs", "gone", 3), "fn keep() {}\n\n");
    let tight = "fn keep() {}\nfn gone() {}";
    assert_eq!(removed(tight, "src/lib.rs", "gone", 2), "fn keep() {}\n");
    let python = "def keep():\n    return 0\n\n\ndef gone():\n    return 1";
    let after = removed(python, "pkg/m.py", "gone", 5);
    assert_eq!(after.trim_end(), "def keep():\n    return 0", "{after:?}");
    assert!(!after.contains("return 1"), "{after:?}");
}

#[test]
fn the_spans_of_adjacent_declarations_never_overlap() {
    for (path, source, names) in [
        (
            "src/lib.rs",
            "fn keep() {}\n\nfn a() {}\n\nfn b() {}\n\nfn c() {}",
            [("a", 3), ("b", 5), ("c", 7)],
        ),
        (
            "pkg/m.py",
            "def keep():\n    pass\n\n\ndef a():\n    pass\n\n\ndef b():\n    pass\n\n\ndef c():\n    pass\n",
            [("a", 5), ("b", 9), ("c", 13)],
        ),
    ] {
        let spans = names
            .iter()
            .map(|(name, line)| {
                let range = located(source, path, name, *line);
                removal_span(source, &range).expect("a proven span")
            })
            .collect::<Vec<_>>();
        for pair in spans.windows(2) {
            assert!(pair[0].1 <= pair[1].0, "{path}: {spans:?}");
        }
        let mut kept = source.to_owned();
        for (start, end) in spans.iter().rev() {
            kept.replace_range(*start..*end, "");
        }
        assert!(kept.starts_with("fn keep() {}\n") || kept.starts_with("def keep():\n    pass\n"));
        assert!(
            !kept.contains(" a(") && !kept.contains(" b(") && !kept.contains(" c("),
            "{path}: {kept:?}"
        );
    }
}

#[test]
fn a_nested_python_method_is_removed_and_the_class_keeps_its_other_members() {
    let source = "class A:\n    def one(self):\n        return 1\n\n    @property\n    def two(self):\n        return 2\n\n    def three(self):\n        return 3\n\n\nx = 1\n";
    let without_two = removed(source, "pkg/m.py", "two", 6);
    assert_eq!(
        without_two,
        "class A:\n    def one(self):\n        return 1\n\n    def three(self):\n        return 3\n\n\nx = 1\n"
    );
    let without_three = removed(source, "pkg/m.py", "three", 9);
    assert!(
        without_three.ends_with("        return 2\n\n\nx = 1\n"),
        "{without_three:?}"
    );
    let without_one = removed(source, "pkg/m.py", "one", 2);
    assert!(
        without_one.starts_with("class A:\n")
            && without_one.contains("    @property\n    def two(self):\n        return 2\n")
            && !without_one.contains("return 1"),
        "{without_one:?}"
    );
    let nested = "def outer():\n    def inner():\n        return 1\n    return 2\n";
    assert_eq!(
        removed(nested, "pkg/m.py", "inner", 2),
        "def outer():\n    return 2\n"
    );
}

#[test]
fn a_multi_line_decorator_is_removed_with_its_declaration() {
    let python = "x = 1\n\n\n@app.route(\n    \"/a)\",\n    methods=[\"GET\"],\n)\n@other\ndef handler():\n    return 1\n\n\ndef after():\n    pass\n";
    let after = removed(python, "pkg/m.py", "handler", 9);
    assert!(
        !after.contains("app.route")
            && !after.contains("methods")
            && !after.contains("@other")
            && !after.contains("return 1"),
        "{after:?}"
    );
    assert!(after.starts_with("x = 1\n") && after.contains("def after():"));
    let typescript = "const a = 1\n\n@Component({\n  selector: 'x',\n  template: `<p>)</p>`,\n})\nexport class Gone {\n  run() {}\n}\n\nexport class After {}\n";
    let after = removed(typescript, "src/a.ts", "Gone", 7);
    assert_eq!(after, "const a = 1\n\nexport class After {}\n");
    let rust =
        "#[cfg_attr(\n    feature = \"x\",\n    derive(Debug)\n)]\nstruct Gone;\n\nstruct After;\n";
    assert_eq!(removed(rust, "src/lib.rs", "Gone", 5), "struct After;\n");
}

#[test]
fn the_line_selects_one_of_two_same_named_declarations_and_a_wrong_line_selects_none() {
    let source = "struct A;\nstruct B;\n\nimpl A {\n    fn new() -> Self {\n        A\n    }\n}\n\nimpl B {\n    fn new() -> Self {\n        B\n    }\n}\n";
    let first = located(source, "src/lib.rs", "new", 5);
    let second = located(source, "src/lib.rs", "new", 11);
    assert!(text(source, &first).contains("        A\n"), "{first:?}");
    assert!(text(source, &second).contains("        B\n"), "{second:?}");
    assert_eq!(
        locate(source, "src/lib.rs", "new", 1),
        None,
        "two declarations share the name and neither is on line 1"
    );
}

#[test]
fn a_declaration_sharing_a_line_takes_only_itself_and_the_blanks_beside_it() {
    let source = "fn a() -> u32 { 1 } fn b() -> u32 { 2 }\nfn c() {}\n";
    assert_eq!(
        removed(source, "src/lib.rs", "a", 1),
        "fn b() -> u32 { 2 }\nfn c() {}\n"
    );
    assert_eq!(
        removed(source, "src/lib.rs", "b", 1),
        "fn a() -> u32 { 1 }\nfn c() {}\n"
    );
    let crlf = "fn a() {} fn b() {}  \r\nfn c() {}\r\n";
    assert_eq!(
        removed(crlf, "src/lib.rs", "b", 1),
        "fn a() {}\r\nfn c() {}\r\n"
    );
    let javascript = "function helper() { return 1 } export function user() { return helper() }\n";
    assert_eq!(
        removed(javascript, "src/a.mjs", "helper", 1),
        "export function user() { return helper() }\n"
    );
    let java = "class A {\n  private int a() { return 1; } int b() { return a(); }\n}\n";
    assert_eq!(
        removed(java, "src/A.java", "a", 2),
        "class A {\n  int b() { return a(); }\n}\n"
    );
}

#[test]
fn a_rust_literal_the_tokenizer_misreads_leaves_the_end_unproven_not_stretched() {
    // `b"\""` and `br"\"` open a phantom string in the tokenizer, which then matches the body's
    // brace to the `}` inside `caller`'s string literal on line 8.
    let escaped = "fn quote() -> u8 {\n    let _q = b\"\\\"\";\n    1\n}\n\npub fn caller() -> u8 {\n    let n = quote();\n    let s = \"}\";\n    n + s.len() as u8\n}\n";
    let raw = "fn raw() -> usize {\n    br\"\\\".len()\n}\n\npub fn user() -> usize {\n    let n = raw();\n    let s = \"}\";\n    n + s.len()\n}\n";
    for (source, name) in [(escaped, "quote"), (raw, "raw")] {
        let range = located(source, "src/q.rs", name, 1);
        let caller = source.find("pub fn").expect("caller");
        assert!(
            range.end <= caller,
            "{name}: the range must not reach into the next function: {range:?}"
        );
        if range.end_proven {
            assert!(text(source, &range).ends_with('}'), "{name}: {range:?}");
        }
        assert_eq!(removal_span(source, &range).is_some(), range.end_proven);
    }
    let control = "fn quote() -> u8 {\n    let _q = b\"x\";\n    1\n}\n\npub fn caller() -> u8 {\n    quote()\n}\n";
    let range = located(control, "src/q.rs", "quote", 1);
    assert!(range.end_proven, "{range:?}");
    assert_eq!(&control[range.end - 1..=range.end], "}\n");
}

#[test]
fn rust_lifetimes_char_literals_and_raw_strings_still_prove_their_end() {
    let source = "fn pick<'a>(x: &'a str) -> char {\n    let _r = r#\"}\"#;\n    let _c = '{';\n    x.chars().next().unwrap_or('}')\n}\n\nfn after() {}\n";
    let range = located(source, "src/lib.rs", "pick", 1);
    assert!(range.end_proven, "{range:?}");
    assert!(
        text(source, &range).ends_with("unwrap_or('}')\n}"),
        "{range:?}"
    );
}

#[test]
fn a_block_that_ends_past_its_newline_keeps_the_line_break_of_the_code_before_it() {
    for (source, line_end) in [
        ("code; def f(): return 1\nnext\n", "\n"),
        ("code; def f(): return 1\r\nnext\r\n", "\r\n"),
    ] {
        let start = source.find("def").expect("def");
        let range = DeclarationRange {
            leading: start,
            start,
            end: source.find("next").expect("next"),
            end_proven: true,
        };
        let (from, to) = removal_span(source, &range).expect("a proven span");
        assert_eq!(
            format!("{}{}", &source[..from], &source[to..]),
            format!("code;{line_end}next{line_end}")
        );
    }
}

#[test]
fn an_unproven_end_is_not_removable() {
    let range = DeclarationRange {
        leading: 0,
        start: 0,
        end: 5,
        end_proven: false,
    };
    assert_eq!(removal_span("fn a(\n", &range), None);
}

fn text<'source>(source: &'source str, range: &DeclarationRange) -> &'source str {
    &source[range.start..range.end]
}

fn leading_text<'source>(source: &'source str, range: &DeclarationRange) -> &'source str {
    &source[range.leading..range.end]
}

// ---------------------------------------------------------------------------------------------
// The end of a braced declaration
// ---------------------------------------------------------------------------------------------

#[test]
fn a_function_range_covers_modifiers_through_the_closing_brace() {
    let source = "pub fn one() -> u32 {\n    1\n}\n\npub fn two() {}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    assert!(range.end_proven);
    assert_eq!(text(source, &range), "pub fn one() -> u32 {\n    1\n}");
    assert_eq!(range.leading, range.start, "nothing is attached");
}

#[test]
fn a_brace_inside_a_string_does_not_close_the_body() {
    let source = "pub fn one() -> &'static str {\n    \"}\"\n}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    assert!(
        text(source, &range).ends_with("}\"\n}"),
        "the string's brace must not end the declaration, got {:?}",
        text(source, &range)
    );
}

#[test]
fn a_brace_inside_a_comment_does_not_close_the_body() {
    let source = "pub fn one() -> u32 {\n    // }\n    1\n}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    assert_eq!(
        text(source, &range),
        "pub fn one() -> u32 {\n    // }\n    1\n}"
    );
}

#[test]
fn nested_braces_are_matched_to_the_outermost() {
    let source = "pub fn one() -> u32 {\n    if true { 1 } else { 2 }\n}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    assert!(text(source, &range).contains("else { 2 }"));
    assert!(text(source, &range).ends_with("\n}"));
}

#[test]
fn the_line_picks_between_same_named_declarations() {
    let source =
        "mod a {\n    pub fn one() -> u32 { 1 }\n}\nmod b {\n    pub fn one() -> u32 { 2 }\n}\n";
    let first = locate(source, "src/lib.rs", "one", 2);
    let second = locate(source, "src/lib.rs", "one", 5);
    if let (Some(first), Some(second)) = (first, second) {
        assert_ne!(
            first.start, second.start,
            "the line must select the declaration, not the first match"
        );
    }
}

#[test]
fn a_declaration_without_a_body_ends_at_its_terminator() {
    let source = "pub const ONE: u32 = 1;\n";
    if let Some(range) = locate(source, "src/lib.rs", "ONE", 1) {
        assert!(range.end_proven);
        assert_eq!(text(source, &range), "pub const ONE: u32 = 1;");
    }
}

#[test]
fn an_unknown_name_locates_nothing() {
    let source = "pub fn one() {}\n";
    assert!(locate(source, "src/lib.rs", "absent", 1).is_none());
}

#[test]
fn an_unclosed_body_stops_at_the_signature_instead_of_the_next_function() {
    let source = "pub fn one() -> u32 {\n    1\n\npub fn two() {}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    let text = text(source, &range);
    assert!(!range.end_proven, "{text:?}");
    assert!(!text.contains("fn two"), "{text:?}");
}

#[test]
fn a_signature_without_a_body_is_not_a_proven_end() {
    let source = "pub fn one()\n";
    let range = located(source, "src/lib.rs", "one", 1);
    let text = text(source, &range);
    assert!(!range.end_proven, "{text:?}");
    assert_eq!(text, "pub fn one()");
}

#[test]
fn a_semicolon_inside_brackets_does_not_end_the_declaration() {
    let source = "fn one(x: [u8; 4]) -> u32 {\n    u32::from(x[0])\n}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    assert!(range.end_proven);
    assert_eq!(text(source, &range), source.trim_end());
    let constant = "const ONE: [u8; 4] = [0; 4];\nfn two() {}\n";
    let range = super::range_at(constant, "src/lib.rs", 0);
    assert_eq!(text(constant, &range), "const ONE: [u8; 4] = [0; 4];");
}

#[test]
fn a_typescript_return_type_literal_is_not_the_body() {
    let source =
        "function one(n: number): { x: number } {\n  return { x: n };\n}\nfunction two() {}\n";
    let range = located(source, "src/a.ts", "one", 1);
    assert!(range.end_proven);
    assert_eq!(
        text(source, &range),
        "function one(n: number): { x: number } {\n  return { x: n };\n}"
    );
}

#[test]
fn destructured_and_defaulted_parameters_do_not_open_the_body() {
    let source =
        "function one({ a, b }: { a: number; b: number } = { a: 1, b: 2 }) {\n  return a + b;\n}\n";
    let range = located(source, "src/a.ts", "one", 1);
    assert_eq!(text(source, &range), source.trim_end());
    let generic = "function one(): Promise<{ a: number }> {\n  return load();\n}\n";
    let range = super::range_at(generic, "src/a.ts", 0);
    assert_eq!(text(generic, &range), generic.trim_end());
}

#[test]
fn typescript_values_end_at_their_terminator() {
    let arrow =
        "const one = ({ a }: { a: number }): { b: number } => ({ b: a });\nconst two = 2;\n";
    let range = super::range_at(arrow, "src/a.ts", 0);
    assert_eq!(
        text(arrow, &range),
        "const one = ({ a }: { a: number }): { b: number } => ({ b: a });"
    );
    let routes = "export const routes = [{ path: 'a' }, { path: 'b' }];\nconst two = 2;\n";
    let range = super::range_at(routes, "src/a.ts", 0);
    assert_eq!(
        text(routes, &range),
        "export const routes = [{ path: 'a' }, { path: 'b' }];"
    );
}

// ---------------------------------------------------------------------------------------------
// Python blocks
// ---------------------------------------------------------------------------------------------

#[test]
fn a_python_function_ends_at_its_indent_block() {
    let source = "def one():\n    return 1\n\ndef two():\n    return 2\n";
    let range = located(source, "src/app.py", "one", 1);
    let text = text(source, &range);
    assert!(text.contains("return 1"), "{text:?}");
    assert!(!text.contains("def two"), "{text:?}");
}

#[test]
fn a_python_signature_may_span_lines() {
    let source = "def one(\n    a,\n    b,\n) -> int:\n    return a + b\n\ndef two():\n    pass\n";
    let range = located(source, "src/app.py", "one", 1);
    assert!(range.end_proven);
    assert_eq!(
        text(source, &range),
        "def one(\n    a,\n    b,\n) -> int:\n    return a + b\n"
    );
}

#[test]
fn a_dedented_docstring_line_does_not_end_the_block() {
    let source = "def one():\n    \"\"\"Doc.\n\nnot indented\n    \"\"\"\n    return 1\nx = 2\n";
    let range = located(source, "src/app.py", "one", 1);
    let text = text(source, &range);
    assert!(text.ends_with("return 1\n"), "{text:?}");
    assert!(!text.contains("x = 2"), "{text:?}");
}

#[test]
fn bracket_and_backslash_continuations_do_not_end_the_block() {
    let source = "def one():\n    x = call(\n1,\n)\n    y = 1 + \\\n2\n    return x + y\nz = 1\n";
    let range = located(source, "src/app.py", "one", 1);
    let text = text(source, &range);
    assert!(text.ends_with("return x + y\n"), "{text:?}");
    assert!(!text.contains("z = 1"), "{text:?}");
}

#[test]
fn comment_rows_neither_end_nor_extend_the_block() {
    let inside = "def one():\n    x = 1\n# note\n    return x\ny = 1\n";
    let range = located(inside, "src/app.py", "one", 1);
    assert!(text(inside, &range).ends_with("return x\n"));
    let trailing = "def one():\n    return 1\n    # trailing\n\ndef two():\n    pass\n";
    let range = super::range_at(trailing, "src/app.py", 0);
    assert_eq!(text(trailing, &range), "def one():\n    return 1\n");
}

#[test]
fn a_one_line_python_body_ends_with_its_line() {
    let source = "def one(): return 1\ndef two(): pass\n";
    let range = located(source, "src/app.py", "one", 1);
    assert!(range.end_proven);
    assert_eq!(text(source, &range), "def one(): return 1\n");
}

#[test]
fn a_python_class_keeps_every_member() {
    let source = "class A:\n    def m(self):\n        pass\n\n    x = 1\nb = 2\n";
    let range = located(source, "src/app.py", "A", 1);
    assert_eq!(
        text(source, &range),
        "class A:\n    def m(self):\n        pass\n\n    x = 1\n"
    );
}

#[test]
fn an_unterminated_python_string_is_not_a_proven_block() {
    let source = "def one():\n    return \"\"\"never closed\n";
    let range = located(source, "src/app.py", "one", 1);
    assert!(!range.end_proven);
}

// ---------------------------------------------------------------------------------------------
// Modifiers the parser span leaves out
// ---------------------------------------------------------------------------------------------

#[test]
fn java_csharp_typescript_and_cpp_modifiers_belong_to_the_declaration() {
    let java = "class A {\n  public static <T> java.util.List<T> one() { return null; }\n}\n";
    let range = located(java, "src/A.java", "one", 2);
    assert!(
        text(java, &range).starts_with("public static <T>"),
        "{range:?}"
    );
    let csharp = "class A {\n  public static async Task<int> One() { return 1; }\n}\n";
    let range = super::locate(csharp, "src/A.cs", "One", 2).expect("one");
    assert!(text(csharp, &range).starts_with("public static async Task<int> One()"));
    let typescript =
        "class B { private static readonly two = 1; public async three(): Promise<void> {} }\n";
    let range = located(typescript, "src/b.ts", "three", 1);
    assert_eq!(
        text(typescript, &range),
        "public async three(): Promise<void> {}"
    );
    let cpp = "static inline int one(int x) { return x; }\n";
    let range = located(cpp, "src/a.cpp", "one", 1);
    assert_eq!(text(cpp, &range), cpp.trim_end());
}

// ---------------------------------------------------------------------------------------------
// Attached leading trivia
// ---------------------------------------------------------------------------------------------

#[test]
fn rust_attributes_and_doc_comments_are_attached() {
    let source = "#![allow(dead_code)]\n//! Crate docs.\n\n/// One.\n#[inline]\n#[cfg(\n    test\n)]\npub fn one() {}\n";
    let range = located(source, "src/lib.rs", "one", 9);
    assert_eq!(
        leading_text(source, &range),
        "/// One.\n#[inline]\n#[cfg(\n    test\n)]\npub fn one() {}"
    );
}

#[test]
fn a_rust_doc_comment_stays_attached_across_a_blank_line_and_a_plain_comment_does_not() {
    let doc = "fn zero() {}\n/// One.\n\nfn one() {}\n";
    let range = located(doc, "src/lib.rs", "one", 4);
    assert_eq!(leading_text(doc, &range), "/// One.\n\nfn one() {}");
    let plain = "fn zero() {}\n// one\n\nfn one() {}\n";
    let range = located(plain, "src/lib.rs", "one", 4);
    assert_eq!(range.leading, range.start);
}

#[test]
fn a_trailing_comment_of_the_line_above_is_not_attached() {
    let source = "const ZERO: u32 = 0; // zero\nfn one() {}\n";
    let range = located(source, "src/lib.rs", "one", 2);
    assert_eq!(range.leading, range.start);
}

#[test]
fn python_decorators_and_comments_are_attached() {
    let source = "x = 1\n# about one\n@dec\n@other(\n  1)\ndef one():\n    pass\n";
    let range = located(source, "src/app.py", "one", 6);
    assert_eq!(
        leading_text(source, &range),
        "# about one\n@dec\n@other(\n  1)\ndef one():\n    pass\n"
    );
    let blank = "@dec\n\ndef one():\n    pass\n";
    let range = super::locate(blank, "src/app.py", "one", 3).expect("one");
    assert_eq!(range.leading, 0, "a decorator applies across a blank line");
}

#[test]
fn a_python_method_decorator_is_attached_at_its_own_indentation() {
    let source = "class A:\n    @property\n    def one(self):\n        return 1\n";
    let range = located(source, "src/app.py", "one", 3);
    assert_eq!(
        leading_text(source, &range),
        "@property\n    def one(self):\n        return 1\n"
    );
    let other = "def a():\n    x = 1\n    # tail of a\ndef one():\n    pass\n";
    let range = located(other, "src/app.py", "one", 4);
    assert_eq!(range.leading, range.start, "a deeper comment belongs to a");
}

#[test]
fn a_shebang_is_never_attached() {
    let source = "#!/usr/bin/env python\ndef one():\n    pass\n";
    let range = located(source, "src/app.py", "one", 2);
    assert_eq!(range.leading, range.start);
}

#[test]
fn typescript_java_and_csharp_annotations_are_attached() {
    let typescript = "/** d */\n@Component({\n  a: 1,\n})\nexport class One {}\n";
    let range = located(typescript, "src/a.ts", "One", 5);
    assert_eq!(range.leading, 0, "{range:?}");
    let member = "class A {\n  @Input() one: string;\n  @dec()\n  two() {}\n}\n";
    let range = located(member, "src/a.ts", "two", 4);
    assert!(
        member[range.leading..].starts_with("@dec()\n  two() {}"),
        "{range:?}"
    );
    let java = "class A {\n  // note\n  @Override\n  public void one() {}\n}\n";
    let range = located(java, "src/A.java", "one", 4);
    assert!(java[range.leading..].starts_with("// note\n  @Override\n  public void one()"));
    let csharp = "class A {\n  /// <summary>x</summary>\n  [Obsolete]\n  public void One() {}\n}\n";
    let range = located(csharp, "src/A.cs", "One", 4);
    assert!(
        csharp[range.leading..].starts_with("/// <summary>x</summary>\n  [Obsolete]\n  public")
    );
    let go = "package a\n\n// One doc.\nfunc One() {}\n";
    let range = located(go, "a.go", "One", 4);
    assert!(go[range.leading..].starts_with("// One doc.\nfunc One()"));
}

// ---------------------------------------------------------------------------------------------
// Body contents
// ---------------------------------------------------------------------------------------------

#[test]
fn a_braced_body_is_everything_between_its_braces() {
    let source = "pub fn one() -> u32 {\n    1\n}\n";
    let range = located(source, "src/lib.rs", "one", 1);
    let (start, end) = body_range(source, "src/lib.rs", &range).expect("body");
    assert_eq!(&source[start..end], "\n    1\n");
    let typed = "function one(n: number): { x: number } {\n  return { x: n };\n}\n";
    let range = super::range_at(typed, "src/a.ts", 0);
    let (start, end) = body_range(typed, "src/a.ts", &range).expect("body");
    assert_eq!(&typed[start..end], "\n  return { x: n };\n");
}

#[test]
fn a_python_body_is_the_suite_after_the_signature_colon() {
    let source = "def one(\n    a,\n) -> dict[str, int]:\n    return a\n\nx = 1\n";
    let range = located(source, "src/app.py", "one", 1);
    let (start, end) = body_range(source, "src/app.py", &range).expect("body");
    assert_eq!(&source[start..end], "\n    return a\n");
    let short = "def one(): return 1\n";
    let range = super::range_at(short, "src/app.py", 0);
    let (start, end) = body_range(short, "src/app.py", &range).expect("body");
    assert_eq!(&short[start..end], " return 1\n");
}

#[test]
fn a_declaration_without_a_proven_body_has_no_body_range() {
    let bodiless = "trait T {\n    fn one(&self);\n}\n";
    let range = super::range_at(bodiless, "src/lib.rs", bodiless.find("fn").expect("fn"));
    assert!(range.end_proven);
    assert_eq!(body_range(bodiless, "src/lib.rs", &range), None);
    let unclosed = "pub fn one() -> u32 {\n    1\n";
    let range = super::range_at(unclosed, "src/lib.rs", 0);
    assert_eq!(body_range(unclosed, "src/lib.rs", &range), None);
    let stale = DeclarationRange {
        leading: 0,
        start: 0,
        end: 3,
        end_proven: true,
    };
    assert_eq!(body_range("fn one() {}\n", "src/lib.rs", &stale), None);
}
