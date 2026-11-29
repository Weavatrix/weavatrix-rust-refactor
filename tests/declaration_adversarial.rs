//! Adversarial checks of the declaration layer by an independent verifier.
//!
//! Each case varies one of the confirmed defects (a qualifier before `fn`, a literal the
//! tokenizer misreads, a line-ended member, a same-named declaration elsewhere, two items on one
//! line) and asserts the range a cut or a replacement would use. Rust extents are compared with
//! `proc_macro2`, and every Rust cut is parsed with `syn`.

use blazingly_json::{Value, json};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::declaration::{DeclarationRange, locate, removal_span};
use weavatrix_rust_refactor::operations::RefactorSession;

const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n",
);

const QUALIFIERS: [&str; 7] = [
    "pub", "const", "async", "unsafe", "extern", "default", "safe",
];

fn line_of(source: &str, offset: usize) -> u32 {
    u32::try_from(source[..offset].matches('\n').count() + 1).expect("line")
}

fn cut(source: &str, range: &DeclarationRange) -> Option<String> {
    let (start, end) = removal_span(source, range)?;
    Some(format!("{}{}", &source[..start], &source[end..]))
}

fn text<'a>(source: &'a str, range: &DeclarationRange) -> &'a str {
    &source[range.start..range.end]
}

/// Whether the token tree at `index` is a qualifier of the `fn` after it.
fn qualifier(trees: &[TokenTree], index: usize) -> bool {
    let after_word = |word: &str| {
        index
            .checked_sub(1)
            .and_then(|before| trees.get(before))
            .is_some_and(|tree| matches!(tree, TokenTree::Ident(ident) if ident == word))
    };
    match &trees[index] {
        TokenTree::Ident(word) => QUALIFIERS.iter().any(|keyword| word == keyword),
        TokenTree::Literal(_) => after_word("extern"),
        TokenTree::Group(group) => group.delimiter() == Delimiter::Parenthesis && after_word("pub"),
        TokenTree::Punct(_) => false,
    }
}

/// Every `fn` with a body, by `proc_macro2`: its name, first qualifier and closing brace.
fn rust_fns(stream: TokenStream, found: &mut Vec<(String, usize, usize)>) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    for (index, tree) in trees.iter().enumerate() {
        if let TokenTree::Group(group) = tree {
            rust_fns(group.stream(), found);
        }
        let (TokenTree::Ident(word), Some(TokenTree::Ident(name))) = (tree, trees.get(index + 1))
        else {
            continue;
        };
        if word != "fn" {
            continue;
        }
        let Some(end) = trees[index + 1..].iter().find_map(|tree| match tree {
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                Some(group.span().byte_range().end)
            }
            _ => None,
        }) else {
            continue;
        };
        let mut first = index;
        while first > 0 && qualifier(&trees, first - 1) {
            first -= 1;
        }
        found.push((
            name.to_string(),
            trees[first].span().byte_range().start,
            end,
        ));
    }
}

fn mismatches(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    rust_fns(TokenStream::from_str(source).expect("lexes"), &mut found);
    let mut wrong = Vec::new();
    for (name, start, end) in found {
        let line = line_of(source, start + source[start..].find(&name).expect("name"));
        match locate(source, "src/lib.rs", &name, line) {
            Some(range) if range.start == start && range.end == end && range.end_proven => {}
            other => wrong.push(format!("{name}@{line}: want {start}..{end}, got {other:?}")),
        }
    }
    wrong
}

// ---------------------------------------------------------------------------------------------
// Rust: the tokenizer against a second lexer
// ---------------------------------------------------------------------------------------------

const TRICKY: [&str; 21] = [
    "pub fn a() -> &'static str {\n    \"}\"\n}\n",
    "pub fn b<'x>(s: &'x str) -> char {\n    let _ = s;\n    '}'\n}\n",
    "pub fn c() -> char {\n    '\\u{7d}'\n}\n",
    "pub fn d() -> u8 {\n    b'}'\n}\n",
    "pub fn e() -> &'static [u8] {\n    b\"\\\"}\"\n}\n",
    "pub fn f() -> &'static str {\n    r#\"}\"#\n}\n",
    "pub fn g() -> u32 {\n    /* outer /* inner */ } */\n    1\n}\n",
    "pub fn h() {\n    'outer: loop {\n        break 'outer;\n    }\n}\n",
    "/// doc with } and \"\npub fn i() {}\n",
    "pub fn j() -> &'static str {\n    \"\\\\\"\n}\n",
    "pub fn k() -> char {\n    '\\''\n}\n",
    "pub fn l() -> char {\n    '\"'\n}\n",
    "pub fn m() -> &'static str {\n    \"\\\n    }\"\n}\n",
    "pub fn n() -> u8 {\n    b'\\''\n}\n",
    "pub fn o() -> &'static [u8] {\n    br##\"}\"#\"##\n}\n",
    "pub fn p() -> char {\n    '{'\n}\n",
    "pub fn q<'a, 'b: 'a>(x: &'a str, _y: &'b str) -> &'a str {\n    x\n}\n",
    "pub fn r() -> u32 {\n    /*/ } */ 1\n}\n",
    "pub fn s() -> u32 {\n    /** doc } */\n    1\n}\n",
    "pub fn t() -> &'static std::ffi::CStr {\n    c\"}\"\n}\n",
    "pub fn u() -> usize {\n    let r#type = 1;\n    r#type\n}\n",
];

#[test]
fn every_rust_fn_extent_agrees_with_a_second_lexer_after_tricky_literals() {
    let mut failures = Vec::new();
    for piece in TRICKY {
        let source = format!("{piece}\npub fn after() -> &'static str {{\n    \"}}\"\n}}\n");
        failures.extend(
            mismatches(&source)
                .into_iter()
                .map(|wrong| format!("{wrong}\n{source}")),
        );
    }
    failures.extend(
        mismatches(&TRICKY.concat())
            .into_iter()
            .map(|wrong| format!("all: {wrong}")),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn every_rust_qualifier_on_the_fn_line_is_cut_with_it() {
    let heads = [
        "extern \"C\" fn",
        "extern \"system\" fn",
        "pub(crate) extern \"C\" fn",
        "unsafe extern \"C\" fn",
        "pub unsafe extern \"C-unwind\" fn",
        "pub(in crate) const unsafe fn",
        "pub(super) async unsafe fn",
        "extern fn",
        "const extern \"C\" fn",
        "pub const unsafe extern \"C\" fn",
        "pub(self) const fn",
        "#[unsafe(no_mangle)] pub extern \"C\" fn",
        "/// d\n#[inline] pub(crate) unsafe extern \"system\" fn",
    ];
    let expected = "pub fn keep() -> u8 {\n    0\n}\n\npub fn after() -> u8 {\n    2\n}\n";
    for head in heads {
        let source = format!(
            "pub fn keep() -> u8 {{\n    0\n}}\n\n{head} dead() -> u8 {{\n    1\n}}\n\npub fn after() -> u8 {{\n    2\n}}\n"
        );
        let line = line_of(&source, source.find("dead").expect("dead"));
        let range = locate(&source, "src/a.rs", "dead", line).expect("located");
        assert_eq!(
            cut(&source, &range).as_deref(),
            Some(expected),
            "{head}: {range:?}"
        );
    }
    for head in [
        "pub(crate) const unsafe fn",
        "pub extern \"C\" fn",
        "default unsafe fn",
    ] {
        let source = format!(
            "impl A {{\n    pub fn keep() {{}}\n\n    {head} dead() -> u8 {{\n        1\n    }}\n}}\n"
        );
        let range = locate(&source, "src/a.rs", "dead", 4).expect("located");
        assert_eq!(
            cut(&source, &range).as_deref(),
            Some("impl A {\n    pub fn keep() {}\n\n}\n"),
            "impl {head}: {range:?}"
        );
    }
}

#[test]
fn attributes_and_ends_survive_every_misreadable_literal_form() {
    let literals = [
        "b\"\\\"\"",
        "br\"\\\"",
        "br#\"a\"b\"#",
        "cr\"\\\"",
        "c\"\\\"\"",
        "b'\"'",
        "b'\\''",
        "'\"'",
        "b\"\\\\\"",
    ];
    for crlf in [false, true] {
        for literal in literals {
            let mut source = format!(
                "pub fn quote() -> usize {{\n    let _x = {literal};\n    1\n}}\n\n/// Docs.\n#[must_use]\n#[inline]\nfn flag() -> u8 {{\n    let _s = \"}}\";\n    2\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn checks() {{\n        let _s = \"{{\";\n    }}\n}}\n"
            );
            if crlf {
                source = source.replace('\n', "\r\n");
            }
            let context = format!("crlf {crlf}, {literal}");
            let flag_line = line_of(&source, source.find("fn flag").expect("flag"));
            let flag = locate(&source, "src/a.rs", "flag", flag_line).expect("flag");
            let tail = if crlf { "    2\r\n}" } else { "    2\n}" };
            assert_eq!(
                flag.leading,
                source.find("/// Docs").expect("docs"),
                "{context}"
            );
            assert_eq!(
                flag.end,
                source.find(tail).expect("tail") + tail.len(),
                "{context}"
            );
            assert!(flag.end_proven, "{context}");
            let checks_line = line_of(&source, source.find("fn checks").expect("checks"));
            let checks = locate(&source, "src/a.rs", "checks", checks_line).expect("checks");
            assert_eq!(
                checks.leading,
                source.find("#[test]").expect("test"),
                "{context}"
            );
            let after = cut(&source, &flag).expect("a proven span");
            assert!(
                !after.contains("must_use") && !after.contains("Docs"),
                "{context}: {after}"
            );
            assert!(syn::parse_file(&after).is_ok(), "{context}: {after}");
        }
    }
}

#[test]
fn a_byte_order_mark_does_not_shift_the_corrected_tokens() {
    let source = "\u{feff}pub fn q() -> usize {\n    b\"\\\"\".len()\n}\n\n#[test]\nfn t() {\n    let _s = \"}\";\n}\n\npub fn z() {}\n";
    let range = locate(source, "src/lib.rs", "t", 6).expect("t");
    assert_eq!(
        range.leading,
        source.find("#[test]").expect("test"),
        "{range:?}"
    );
    assert!(range.end_proven, "{range:?}");
    assert_eq!(text(source, &range), "fn t() {\n    let _s = \"}\";\n}");
}

#[test]
fn a_misread_literal_inside_macro_rules_hides_no_later_attribute() {
    let source = "macro_rules! m {\n    () => { b\"\\\"\" };\n}\n\n/// Docs.\n#[inline]\npub fn after() -> &'static str {\n    \"}\"\n}\n";
    let range = locate(source, "src/lib.rs", "after", 7).expect("after");
    assert_eq!(
        range.leading,
        source.find("/// Docs").expect("docs"),
        "{range:?}"
    );
    assert!(
        range.end_proven && source[..range.end].ends_with("\"}\"\n}"),
        "{range:?}"
    );
}

#[test]
fn a_rust_value_with_a_braced_initializer_keeps_its_semicolon() {
    for source in [
        "pub const X: S = S {\n    a: 1,\n};\n\npub fn f() {}\n",
        "pub static X: u8 = if A { 1 } else { 2 };\n\npub fn f() {}\n",
        "pub(crate) const X: u8 = match A {\n    _ => 1,\n};\n\npub fn f() {}\n",
    ] {
        let range = locate(source, "src/lib.rs", "X", 1).expect("X");
        assert!(
            range.end_proven && source[..range.end].ends_with(';'),
            "{range:?}"
        );
        let after = cut(source, &range).expect("span");
        assert_eq!(after, "pub fn f() {}\n");
    }
}

// ---------------------------------------------------------------------------------------------
// Line-ended declarations that must stay correct
// ---------------------------------------------------------------------------------------------

fn assert_ends(cases: &[(&str, &str, &str, u32, &str)]) {
    let mut failures = Vec::new();
    for (path, source, name, line, want) in cases {
        match locate(source, path, name, *line) {
            Some(range) if range.end_proven && text(source, &range).ends_with(want) => {}
            other => failures.push(format!("{path} {name}: want ..{want:?}, got {other:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

const TYPESCRIPT_ENDS: &[(&str, &str, &str, u32, &str)] = &[
    (
        "src/a.ts",
        "export class A {\n  x = 1\n  m() {\n    return 1\n  }\n}\n",
        "x",
        2,
        "x = 1",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = 1 +\n    2\n  m() {}\n}\n",
        "x",
        2,
        "1 +\n    2",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = foo\n    .bar()\n  m() {}\n}\n",
        "x",
        2,
        "foo\n    .bar()",
    ),
    (
        "src/a.ts",
        "export class A {\n  x: {\n    a: number\n  }\n  m() {}\n}\n",
        "x",
        2,
        "number\n  }",
    ),
    (
        "src/a.ts",
        "export class A {\n  h = () => {\n    return 1\n  }\n  m() {}\n}\n",
        "h",
        2,
        "return 1\n  }",
    ),
    (
        "src/a.ts",
        "export class A {\n  cb: (a: number) => void\n  m() {}\n}\n",
        "cb",
        2,
        "=> void",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = 1\n  @dec() m() {}\n}\n",
        "x",
        2,
        "x = 1",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = 1\n  static {\n    init()\n  }\n}\n",
        "x",
        2,
        "x = 1",
    ),
    (
        "src/a.ts",
        "export class A {\n  x?: string\n  get y() {\n    return 1\n  }\n}\n",
        "x",
        2,
        "x?: string",
    ),
    (
        "src/a.ts",
        "export class A {\n  #p = 0\n  m() {}\n}\n",
        "p",
        2,
        "#p = 0",
    ),
    (
        "src/a.ts",
        "export class A {\n  m = async () =>\n    1\n  n() {}\n}\n",
        "m",
        2,
        "=>\n    1",
    ),
    (
        "src/a.ts",
        "export class A {\n  wide = a > b\n  n() {\n    return 1\n  }\n}\n",
        "wide",
        2,
        "a > b",
    ),
    (
        "src/a.ts",
        "export class A {\n  c: Map<string, Array<number>>\n  n() {}\n}\n",
        "c",
        2,
        "Array<number>>",
    ),
    (
        "src/a.ts",
        "export const small = w < 600;\nexport function n() {\n  return 1\n}\n",
        "small",
        1,
        "600;",
    ),
    (
        "src/a.ts",
        "export enum E {\n  A = 1,\n  B,\n  C\n}\n",
        "C",
        4,
        "C",
    ),
    (
        "src/a.ts",
        "export enum E {\n  A = 1,\n  B,\n  C\n}\n",
        "A",
        2,
        "A = 1,",
    ),
    (
        "src/a.ts",
        "export type T =\n  | 'a'\n  | 'b'\nexport function n() {}\n",
        "T",
        1,
        "| 'b'",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = { a: 1 }\n  m() {}\n}\n",
        "x",
        2,
        "{ a: 1 }",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = [1,\n    2]\n  m() {}\n}\n",
        "x",
        2,
        "2]",
    ),
    (
        "src/a.ts",
        "export class A {\n  x = c\n    ? 1\n    : 2\n  m() {}\n}\n",
        "x",
        2,
        ": 2",
    ),
];

#[test]
fn typescript_members_end_where_the_statement_ends() {
    assert_ends(TYPESCRIPT_ENDS);
}

#[test]
fn go_and_swift_declarations_end_where_the_statement_ends() {
    assert_ends(&[
        (
            "a/a.go",
            "package a\n\nvar x = 1\n\nfunc f() int {\n\treturn 1\n}\n",
            "x",
            3,
            "var x = 1",
        ),
        (
            "a/a.go",
            "package a\n\nconst (\n\tA = 1\n\tB = 2\n)\n",
            "A",
            4,
            "A = 1",
        ),
        (
            "a/a.go",
            "package a\n\nvar m = map[string]int{\n\t\"a\": 1,\n}\n\nfunc f() {}\n",
            "m",
            3,
            "1,\n}",
        ),
        (
            "a/a.go",
            "package a\n\ntype R interface {\n\tRead(p []byte) (n int, err error)\n\tClose() error\n}\n",
            "Read",
            4,
            "err error)",
        ),
        (
            "a/a.go",
            "package a\n\nfunc f(\n\ta int,\n) error {\n\treturn nil\n}\n\nfunc g() {}\n",
            "f",
            3,
            "nil\n}",
        ),
        (
            "a/A.swift",
            "protocol P {\n    func f() -> Int\n    func g()\n}\n",
            "f",
            2,
            "-> Int",
        ),
        (
            "a/A.swift",
            "class A {\n    var x: Int {\n        return 1\n    }\n    func g() {}\n}\n",
            "x",
            2,
            "1\n    }",
        ),
        (
            "a/A.swift",
            "class A {\n    var x = 1\n    @objc func g() {}\n}\n",
            "x",
            2,
            "var x = 1",
        ),
        (
            "a/A.swift",
            "func f(a: Int)\n    -> Int {\n    return a\n}\nfunc g() {}\n",
            "f",
            1,
            "a\n}",
        ),
    ]);
}

// ---------------------------------------------------------------------------------------------
// locate: the line selects the declaration
// ---------------------------------------------------------------------------------------------

#[test]
fn locate_never_measures_a_same_named_declaration_on_another_line() {
    let twin = "#[cfg(unix)]\npub const fn sep() -> char {\n    '/'\n}\n#[cfg(windows)]\npub fn sep() -> char {\n    '\\\\'\n}\n";
    let range = locate(twin, "src/a.rs", "sep", 2).expect("sep");
    assert!(text(twin, &range).contains("'/'"), "{range:?}");
    let source = "impl A {\n    pub const unsafe fn get(&self) -> u8 {\n        1\n    }\n}\nimpl B {\n    pub fn get(&self) -> u8 {\n        2\n    }\n}\n";
    let range = locate(source, "src/a.rs", "get", 2).expect("get");
    assert!(
        text(source, &range).starts_with("pub const unsafe fn get"),
        "{range:?}"
    );
    assert!(text(source, &range).contains('1'), "{range:?}");
    let source = "pub fn run() -> u8 {\n    1\n}\n\npub fn caller() -> u8 {\n    run()\n}\n";
    if let Some(range) = locate(source, "src/a.rs", "run", 6) {
        assert!(!text(source, &range).starts_with("pub fn run"), "{range:?}");
    }
    let split = "pub fn\n    j() -> u8 {\n    1\n}\n";
    let range = locate(split, "src/a.rs", "j", 2).expect("j");
    assert!(range.start == 0 && range.end_proven, "{range:?}");
    let python = "@app.route('/')\ndef index():\n    return 1\n\n\ndef other():\n    return 2\n";
    let range = locate(python, "app/a.py", "index", 1).expect("index");
    assert!(text(python, &range).starts_with("def index"), "{range:?}");
}

// ---------------------------------------------------------------------------------------------
// removal_span: items sharing a line
// ---------------------------------------------------------------------------------------------

#[test]
fn three_items_on_one_line_have_disjoint_spans_that_compose() {
    let source = "fn a() {} fn b() {} fn c() {}\nfn d() {}\n";
    let spans: Vec<(usize, usize)> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            let range = locate(source, "src/lib.rs", name, 1).expect("located");
            removal_span(source, &range).expect("span")
        })
        .collect();
    assert!(
        spans.windows(2).all(|pair| pair[0].1 <= pair[1].0),
        "{spans:?}"
    );
    let mut all = source.to_owned();
    for (start, end) in spans.iter().rev() {
        all.replace_range(*start..*end, "");
    }
    assert!(
        syn::parse_file(&all).is_ok() && !all.contains("fn a"),
        "{all:?}"
    );
    for (start, end) in &spans {
        let after = format!("{}{}", &source[..*start], &source[*end..]);
        assert!(syn::parse_file(&after).is_ok(), "{after:?}");
    }
}

#[test]
fn an_attribute_between_two_items_on_one_line_goes_with_the_second() {
    let source = "fn keep() {} #[cfg(test)] fn gone() {} fn next() {}\n";
    let gone = locate(source, "src/lib.rs", "gone", 1).expect("gone");
    let after = cut(source, &gone).expect("span");
    assert!(
        !after.contains("cfg") && syn::parse_file(&after).is_ok(),
        "{after:?}"
    );
    let keep = locate(source, "src/lib.rs", "keep", 1).expect("keep");
    let (keep_start, keep_end) = removal_span(source, &keep).expect("keep span");
    let (gone_start, _) = removal_span(source, &gone).expect("gone span");
    assert!(
        keep_start == 0 && keep_end <= gone_start,
        "{keep_end} {gone_start}"
    );
    let fields = "export class A {\n  a = 1; b = 2\n  m() {}\n}\n";
    let a = locate(fields, "src/a.ts", "a", 2).expect("a");
    let b = locate(fields, "src/a.ts", "b", 2).expect("b");
    let (span_a, span_b) = (
        removal_span(fields, &a).expect("a span"),
        removal_span(fields, &b).expect("b span"),
    );
    assert!(span_a.1 <= span_b.0, "{span_a:?} {span_b:?}");
}

// ---------------------------------------------------------------------------------------------
// Through the tools
// ---------------------------------------------------------------------------------------------

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-decladv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn open(root: &Path) -> RepositoryState {
    Weavatrix::open(root).expect("opens").state().clone()
}

fn id_of(state: &RepositoryState, file: &str, name: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            !matches!(node.kind, NodeKind::File | NodeKind::Module)
                && node
                    .label
                    .trim_end_matches("()")
                    .rsplit([':', '.', '#'])
                    .next()
                    == Some(name)
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .map_or_else(
            || panic!("{file}#{name} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

fn call(state: &RepositoryState, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(state, tool, arguments)
        .expect("declared tool")
}

#[test]
fn a_test_after_a_c_string_or_a_byte_char_still_binds() {
    for (name, literal) in [
        ("cstr", "c\"\\\"\""),
        ("bchar", "b'\"'"),
        ("raw", "br#\"a\"b\"#"),
    ] {
        let source = format!(
            "pub fn quote() -> usize {{\n    let _x = {literal};\n    1\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn checks_{name}() {{\n        let _s = \"}}\";\n    }}\n}}\n"
        );
        let root = fixture(
            &format!("bind-{name}"),
            &[CARGO, ("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &source)],
        );
        let state = open(&root);
        let id = id_of(&state, "src/a.rs", &format!("checks_{name}"));
        let answer = call(&state, "delete_readiness", &json!({"symbol": id}));
        assert_eq!(
            answer.get("safe").and_then(Value::as_bool),
            Some(false),
            "{name}: {answer:?}"
        );
    }
}

#[test]
fn many_files_with_raw_strings_do_not_thrash_the_lex_cache() {
    let mut timings = Vec::new();
    for raw in [false, true] {
        let mut owned = Vec::new();
        let mut lib = String::new();
        for file in 0..8 {
            let mut source = String::new();
            if raw {
                source.push_str("pub fn quote() -> &'static str {\n    r#\"x\"#\n}\n\n");
            }
            for index in 0..60 {
                write!(
                    source,
                    "pub fn f{file}_{index}(x: u32) -> u32 {{\n    x + {index}\n}}\n\n"
                )
                .expect("written");
            }
            owned.push((format!("src/m{file}.rs"), source));
            writeln!(lib, "pub mod m{file};").expect("written");
        }
        let mut files: Vec<(&str, &str)> = vec![CARGO, ("src/lib.rs", &lib)];
        files.extend(
            owned
                .iter()
                .map(|(path, source)| (path.as_str(), source.as_str())),
        );
        let state = open(&fixture(&format!("cache-{raw}"), &files));
        let started = Instant::now();
        let answer = call(&state, "remove_duplicates", &json!({}));
        timings.push(started.elapsed());
        assert!(answer.get("status").is_some(), "{answer:?}");
    }
    // Generous: a second lex per locate made this ten times slower; a working cache costs little.
    assert!(
        timings[1] <= timings[0] * 5 + Duration::from_secs(3),
        "plain {:?}, with raw strings {:?}",
        timings[0],
        timings[1]
    );
}
