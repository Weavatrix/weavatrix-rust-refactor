//! Where a declaration begins and ends at the edges the first pass at line-ended members and
//! Rust qualifiers missed.
//!
//! Each case was a proven range that took code which is not the declaration's, or left part of
//! it behind: a member measured over the next member because its next line starts with `[`, `(`
//! or `*` (after a type, a bare name or an arrow function's body); an initializer whose `<`
//! compares, read as a type argument list that never closes; the last member of a one-line
//! container taking the container's `}`; an arrow function's object return type taken for its
//! body; Swift effects on a continuation line; qualifiers or a return type on the line above the
//! name (`unsafe extern "C"` above `fn`, GNU-style C); and an enum constant the parser records
//! from the first constant of its list, measured over its neighbours. Each one made
//! `delete_readiness` answer safe with a proven span that breaks the file, or made `edit_symbol`
//! replace the wrong text.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::declaration::{DeclarationRange, body_range, locate, removal_span};
use weavatrix_rust_refactor::operations::RefactorSession;

const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n",
);
const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-declbound-{}-{name}", std::process::id()));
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

fn text<'a>(source: &'a str, range: &DeclarationRange) -> &'a str {
    &source[range.start..range.end]
}

/// Each case: the range `locate` gives must be exactly `want`, with a proven end.
fn assert_ranges(cases: &[(&str, &str, &str, u32, &str)]) {
    let mut failures = Vec::new();
    for (path, source, name, line, want) in cases {
        match locate(source, path, name, *line) {
            Some(range) if text(source, &range) == *want && range.end_proven => {}
            Some(range) => failures.push(format!(
                "{path} {name}: want {want:?}, got {:?} (proven {})",
                text(source, &range),
                range.end_proven
            )),
            None => failures.push(format!("{path} {name}: not located")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `delete_readiness` on the only symbol `name` of `file`: `safe` and the deletion.
fn readiness(files: &[(&str, &str)], file: &str, name: &str) -> (Value, Value) {
    let root = fixture(&format!("rd-{name}"), files);
    let state = open(&root);
    let answer = call(
        &state,
        "delete_readiness",
        &json!({"symbol": id_of(&state, file, name)}),
    );
    (
        answer.get("safe").cloned().unwrap_or(Value::Null),
        answer.get("deletion").cloned().unwrap_or(Value::Null),
    )
}

fn deletion_line(deletion: &Value, key: &str) -> u64 {
    deletion
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

/// `source` without the removal span of the declaration `name` on `line`.
fn cut(source: &str, path: &str, name: &str, line: u32) -> String {
    let range = locate(source, path, name, line).expect("located");
    let (start, end) = removal_span(source, &range).expect("a proven span");
    format!("{}{}", &source[..start], &source[end..])
}

// A type annotation or a bare member name is not an expression: TypeScript ends the member at
// the line break before an index signature, a computed or generator method, a call signature.
#[test]
fn a_member_before_a_line_starting_with_a_bracket_paren_or_star_ends_on_its_own_line() {
    assert_ranges(&[
        (
            "src/a.ts",
            "export interface Props {\n  name: string\n  [key: string]: unknown\n}\n",
            "name",
            2,
            "name: string",
        ),
        (
            "src/a.ts",
            "export class Bag {\n  items: number[]\n  [Symbol.iterator]() {\n    return this.items.values()\n  }\n}\n",
            "items",
            2,
            "items: number[]",
        ),
        (
            "src/a.ts",
            "export class Bag {\n  items: number[]\n  *values() {\n    yield 1\n  }\n}\n",
            "items",
            2,
            "items: number[]",
        ),
        (
            "src/a.js",
            "export class Bag {\n  items\n  *values() {\n    yield 1\n  }\n}\n",
            "items",
            2,
            "items",
        ),
        (
            "src/a.ts",
            "export interface Fn {\n  name: string\n  (x: number): string\n}\n",
            "name",
            2,
            "name: string",
        ),
        (
            "src/a.ts",
            "export interface Fn {\n  name: string\n  <T>(x: T): T\n}\n",
            "name",
            2,
            "name: string",
        ),
        (
            "src/a.ts",
            "export type Ids = number[]\n[1, 2].forEach(print)\n",
            "Ids",
            1,
            "export type Ids = number[]",
        ),
    ]);
    // An initializer is an expression: a call or an index on the next line continues it, as it
    // does for JavaScript itself.
    assert_ranges(&[(
        "src/a.js",
        "export const run = make\n  (options)\nexport function n() {\n  return 1\n}\n",
        "run",
        1,
        "export const run = make\n  (options)",
    )]);
    let source = "class Bag {\n  private zqItems: number[]\n  [Symbol.iterator]() {\n    return [1].values()\n  }\n}\n\nexport const bag = new Bag()\n";
    let (safe, deletion) = readiness(&[PACKAGE, ("src/bag.ts", source)], "src/bag.ts", "zqItems");
    assert!(
        safe.as_bool() != Some(true) || deletion_line(&deletion, "endLine") == 2,
        "safe {safe:?} with a deletion that takes the iterator method: {deletion:?}"
    );
}

// An arrow function is never an operand: once its body closes, the initializer is complete, and
// a computed or generator method on the next line is the next member.
#[test]
fn an_arrow_function_initializer_ends_with_its_body() {
    assert_ranges(&[
        (
            "src/a.ts",
            "export class A {\n  handler = () => {\n    return 1\n  }\n  *values() {\n    yield 1\n  }\n}\n",
            "handler",
            2,
            "handler = () => {\n    return 1\n  }",
        ),
        (
            "src/a.ts",
            "export class A {\n  handler = async (x: number): Promise<number> => {\n    return x\n  }\n  [Symbol.iterator]() {\n    return [1].values()\n  }\n}\n",
            "handler",
            2,
            "handler = async (x: number): Promise<number> => {\n    return x\n  }",
        ),
        (
            "src/a.js",
            "export class A {\n  handler = () => {\n    return 1\n  }\n  [Symbol.iterator]() {\n    return [1].values()\n  }\n}\n",
            "handler",
            2,
            "handler = () => {\n    return 1\n  }",
        ),
        (
            "src/a.ts",
            "export const run = () => {\n  return 1\n}\n(async () => {})()\n",
            "run",
            1,
            "export const run = () => {\n  return 1\n}",
        ),
    ]);
    // An object can still be indexed or read on the next line, as JavaScript itself reads it.
    assert_ranges(&[(
        "src/a.js",
        "export const size = {\n  a: 1,\n}\n.a\nexport function n() {\n  return 1\n}\n",
        "size",
        1,
        "export const size = {\n  a: 1,\n}\n.a",
    )]);
    let source = "class W {\n  private zqHandler = () => {\n    return 1\n  }\n  *values() {\n    yield 1\n  }\n}\n\nexport const w = new W()\n";
    let (safe, deletion) = readiness(&[PACKAGE, ("src/w.ts", source)], "src/w.ts", "zqHandler");
    assert!(
        safe.as_bool() != Some(true) || deletion_line(&deletion, "endLine") == 4,
        "safe {safe:?} with a deletion that takes the generator method: {deletion:?}"
    );
}

// `<` in an initializer compares or shifts unless it plainly opens type arguments that close on
// the same line; an angle left open hid every line break after it.
#[test]
fn a_less_than_in_an_initializer_never_reaches_the_next_declaration() {
    assert_ranges(&[
        (
            "src/a.js",
            "export const MASK = 1 << 4\nexport function n() {\n  return 1\n}\n",
            "MASK",
            1,
            "export const MASK = 1 << 4",
        ),
        (
            "src/a.js",
            "export const small = w <= 600\nexport function n() {\n  return 1\n}\n",
            "small",
            1,
            "export const small = w <= 600",
        ),
        (
            "src/a.ts",
            "export class A {\n  small = w < 600\n  n() {\n    return 1\n  }\n}\n",
            "small",
            2,
            "small = w < 600",
        ),
        (
            "src/a.ts",
            "export class A {\n  pick: number = a < b ? 1 : 2\n  n() {\n    return 1\n  }\n}\n",
            "pick",
            2,
            "pick: number = a < b ? 1 : 2",
        ),
        (
            "src/a.ts",
            "export const both = a < b && c > d\nexport function n() {\n  return 1\n}\n",
            "both",
            1,
            "export const both = a < b && c > d",
        ),
        // Type arguments in an expression still close.
        (
            "src/a.ts",
            "export const ids = new Map<string, Array<number>>()\nexport function n() {\n  return 1\n}\n",
            "ids",
            1,
            "export const ids = new Map<string, Array<number>>()",
        ),
        (
            "src/a.ts",
            "export const cast = value as Map<string, number>\nexport function n() {\n  return 1\n}\n",
            "cast",
            1,
            "export const cast = value as Map<string, number>",
        ),
    ]);
    let source = "export class Screen {\n  small = window.innerWidth < 600\n\n  render() {\n    return this.small ? 'n' : 'w'\n  }\n}\n";
    let root = fixture("lt-edit", &[PACKAGE, ("src/screen.ts", source)]);
    let state = open(&root);
    let answer = call(
        &state,
        "edit_symbol",
        &json!({"symbol": id_of(&state, "src/screen.ts", "small"), "operation": "replace_symbol_body", "content": "small = window.innerWidth < 400"}),
    );
    let plan = format!("{answer:?}");
    assert!(
        !plan.contains("render()"),
        "the plan replaces render() too: {answer:?}"
    );
}

// Rust qualifiers on the line above `fn` can only qualify it; leaving them behind attaches them
// to the next item (or breaks the build).
#[test]
fn rust_qualifiers_on_the_line_above_fn_are_cut_with_it() {
    let source = "pub fn keep() -> u8 {\n    0\n}\n\nunsafe extern \"C\"\nfn dead() -> u8 {\n    1\n}\n\npub fn after() -> u8 {\n    2\n}\n";
    let after = cut(source, "src/a.rs", "dead", 6);
    assert!(
        syn::parse_file(&after).is_ok() && !after.contains("extern"),
        "the cut leaves the qualifiers: {after}"
    );
    for (source, name, line, want) in [
        (
            "pub(crate)\nfn dead() {}\n\npub fn after() {}\n",
            "dead",
            2,
            "pub fn after() {}\n",
        ),
        (
            "fn keep() {}\n\n#[inline]\npub\n\nfn dead() {}\n\nfn after() {}\n",
            "dead",
            6,
            "fn keep() {}\n\nfn after() {}\n",
        ),
    ] {
        let after = cut(source, "src/a.rs", name, line);
        assert_eq!(after, want, "{source:?}");
    }
    // A qualifier after other code on the line above still goes with the item below it.
    let shared = "fn keep() {} pub\nfn dead() {}\nfn after() {}\n";
    let after = cut(shared, "src/a.rs", "dead", 2);
    assert!(
        syn::parse_file(&after).is_ok() && !after.contains("pub") && after.contains("fn after"),
        "{after:?}"
    );
    let (safe, deletion) = readiness(
        &[
            CARGO,
            ("src/lib.rs", "mod a;\npub use a::{keep, after};\n"),
            ("src/a.rs", source),
        ],
        "src/a.rs",
        "dead",
    );
    assert!(
        safe.as_bool() != Some(true) || deletion_line(&deletion, "startLine") == 5,
        "safe {safe:?}, deletion {deletion:?}"
    );
}

// Swift effects on a continuation line belong to the signature; a protocol requirement still
// ends on its own line, and `async let` begins a statement of its own.
#[test]
fn swift_effects_on_a_continuation_line_belong_to_the_signature() {
    for effect in ["throws", "async throws", "rethrows", "async"] {
        let source = format!(
            "func load(id: Int)\n    {effect} -> Int {{\n    return id\n}}\n\nfunc after() {{}}\n"
        );
        let range = locate(&source, "Sources/A/A.swift", "load", 1).expect("load");
        assert!(
            range.end_proven && source[..range.end].ends_with("return id\n}"),
            "{effect}: {:?} proven {}",
            text(&source, &range),
            range.end_proven
        );
    }
    assert_ranges(&[
        (
            "Sources/A/P.swift",
            "protocol P {\n    func load(id: Int) throws -> Int\n    func other()\n}\n",
            "load",
            2,
            "func load(id: Int) throws -> Int",
        ),
        (
            "Sources/A/main.swift",
            "let first = make()\nasync let second = load()\n",
            "first",
            1,
            "let first = make()",
        ),
    ]);
}

// A closing bracket no opening bracket of the declaration matches closes the scope around it:
// the last member of a one-line container ends before it.
#[test]
fn the_last_member_on_a_line_never_takes_the_containers_closing_brace() {
    assert_ranges(&[
        (
            "src/a.ts",
            "export class Empty { name = '' }\n\nexport function f() {\n  return 1\n}\n",
            "name",
            1,
            "name = ''",
        ),
        (
            "src/a.ts",
            "export interface Point { x: number; y: number }\n\nexport function f() {\n  return 1\n}\n",
            "y",
            1,
            "y: number",
        ),
        (
            "src/a.js",
            "export class Empty { name = '' }\n\nexport function f() {\n  return 1\n}\n",
            "name",
            1,
            "name = ''",
        ),
        (
            "a/a.go",
            "package a\n\ntype pair struct{ A int }\n\nfunc f() int {\n\treturn 1\n}\n",
            "A",
            3,
            "A int",
        ),
        (
            "a/A.swift",
            "struct P { var x = 0 }\n\nfunc f() -> Int {\n    return 1\n}\n",
            "x",
            1,
            "var x = 0",
        ),
        (
            "src/a.ts",
            "export class Box { config = { a: 1 } }\n\nexport function f() {\n  return 1\n}\n",
            "config",
            1,
            "config = { a: 1 }",
        ),
    ]);
    let source = "class Empty { private zqLabel = '' }\n\nexport const e = new Empty()\n";
    let (safe, deletion) = readiness(
        &[PACKAGE, ("src/empty.ts", source)],
        "src/empty.ts",
        "zqLabel",
    );
    assert!(
        safe.as_bool() != Some(true) || deletion_line(&deletion, "endColumn") <= 36,
        "safe {safe:?} with a deletion that removes the class's closing brace: {deletion:?}"
    );
}

// A `{` after `:` is a type literal — an arrow function's object return type — unless that `:`
// closes a conditional expression.
#[test]
fn an_arrow_functions_object_return_type_is_not_its_body() {
    let source = "export const make = (): { a: number } => {\n  return { a: 1 }\n}\n";
    let range = locate(source, "src/make.ts", "make", 1).expect("make");
    let (open, close) = body_range(source, "src/make.ts", &range).expect("a body");
    assert_eq!(&source[open..close], "\n  return { a: 1 }\n");
    let field =
        "export class A {\n  handler = (): { ok: boolean } => {\n    return { ok: true }\n  }\n}\n";
    let range = locate(field, "src/a.ts", "handler", 2).expect("handler");
    let (open, close) = body_range(field, "src/a.ts", &range).expect("a body");
    assert_eq!(&field[open..close], "\n    return { ok: true }\n  ");
    // The object after a conditional's `:` is a value, and its braces are the initializer's.
    let conditional =
        "export const pick = flag ? a : {\n  b: 1,\n}\nexport function n() {\n  return 1\n}\n";
    let range = locate(conditional, "src/a.ts", "pick", 1).expect("pick");
    assert_eq!(
        text(conditional, &range),
        "export const pick = flag ? a : {\n  b: 1,\n}"
    );
    let (open, close) = body_range(conditional, "src/a.ts", &range).expect("a body");
    assert_eq!(&conditional[open..close], "\n  b: 1,\n");
    // A conditional type is a type: its object branch is a type literal.
    assert_ranges(&[(
        "src/a.ts",
        "export type Pick<T> = T extends string ? T : { a: T }\nexport function n() {\n  return 1\n}\n",
        "Pick",
        1,
        "export type Pick<T> = T extends string ? T : { a: T }",
    )]);
}

// GNU and BSD style put a C return type on its own line, and a C++ template header sits above
// the declaration it templates. Both are the declaration's.
#[test]
fn a_c_return_type_or_template_header_on_its_own_line_is_cut_with_the_function() {
    let source =
        "static int\ncompute(int x)\n{\n    return x;\n}\n\nint keep(void)\n{\n    return 0;\n}\n";
    let range = locate(source, "src/a.c", "compute", 2).expect("compute");
    assert_eq!(range.start, 0, "{range:?}");
    assert_eq!(
        cut(source, "src/a.c", "compute", 2),
        "int keep(void)\n{\n    return 0;\n}\n"
    );
    let qualified = "int\nCounter::bump(int x)\n{\n    return x;\n}\n";
    let range = locate(qualified, "src/a.cpp", "bump", 2).expect("bump");
    assert_eq!(range.start, 0, "{range:?}");
    let template = "template <typename T>\nT larger(T a, T b) {\n    return a > b ? a : b;\n}\n\nint keep();\n";
    let range = locate(template, "src/a.hpp", "larger", 2).expect("larger");
    assert_eq!(range.start, 0, "{range:?}");
    // A preprocessor line or a macro body above stays where it is.
    for (path, source, name, line, first) in [
        (
            "src/a.c",
            "#endif\ncompute(int x)\n{\n    return x;\n}\n",
            "compute",
            2,
            "compute(int x)",
        ),
        // The last line of a macro body is the macro's, not a return type.
        (
            "src/a.c",
            "#define RESULT \\\nint\ncompute(int x)\n{\n    return x;\n}\n",
            "compute",
            3,
            "compute(int x)",
        ),
    ] {
        let range = locate(source, path, name, line).expect("located");
        assert!(
            source[range.start..].starts_with(first),
            "{source:?}: {range:?} starts at {:?}",
            &source[range.start..]
        );
    }
}

// The parser records an enum body once, named after one constant and starting at the first
// (`GAMMA` from `ALPHA`): measured from there, one constant's range took all of them. A span that
// holds a list names no single declaration, and a range never ends before the name it is for.
#[test]
fn an_enum_constant_is_never_measured_over_its_neighbours() {
    let java = "package x;\nenum E {\n    ALPHA,\n    BETA,\n    GAMMA;\n    void m() {}\n}\n";
    let one_line = "package x;\nenum F {\n    ONE, TWO, THREE\n}\n";
    let csharp =
        "namespace X {\n    enum G {\n        Red,\n        Green = 2,\n        Blue\n    }\n}\n";
    let c = "enum h {\n    HA,\n    HB = 2,\n    HC\n};\n";
    for (path, source, name, line, neighbour) in [
        ("src/E.java", java, "GAMMA", 3, "ALPHA"),
        ("src/F.java", one_line, "THREE", 3, "ONE"),
        ("src/G.cs", csharp, "Green", 3, "Red"),
        ("src/h.c", c, "HB", 2, "HA"),
    ] {
        let proven = locate(source, path, name, line).filter(|range| range.end_proven);
        assert!(
            proven.is_none_or(|range| !text(source, &range).contains(neighbour)),
            "{path} {name}: {:?}",
            proven.map(|range| text(source, &range))
        );
    }
    // Located by its own line, each constant is itself and ends at its own `,`.
    assert_ranges(&[
        ("src/E.java", java, "BETA", 4, "BETA,"),
        ("src/E.java", java, "GAMMA", 5, "GAMMA;"),
        ("src/G.cs", csharp, "Green", 4, "Green = 2,"),
        ("src/G.cs", csharp, "Blue", 5, "Blue"),
        ("src/h.c", c, "HA", 2, "HA,"),
        (
            "src/a.rs",
            "pub enum E {\n    A = 1,\n    B = 2,\n}\n",
            "A",
            2,
            "A = 1,",
        ),
    ]);
    // A declaration a type leads still runs to its `;`.
    assert_ranges(&[(
        "src/a.c",
        "int first = 1, second = 2;\nint keep(void);\n",
        "first",
        1,
        "int first = 1, second = 2;",
    )]);
    let (safe, deletion) = readiness(&[("src/E.java", java)], "src/E.java", "GAMMA");
    assert!(
        safe.as_bool() != Some(true)
            || (deletion_line(&deletion, "startLine") == 5
                && deletion_line(&deletion, "endLine") == 5),
        "safe {safe:?} with a deletion over the other constants: {deletion:?}"
    );
}

// Two items on one line have disjoint removal spans, so both can go in one plan: the blanks
// between them belong to the first. Deleting only the second keeps the first exactly, and at most
// a trailing blank before the line break, which no language reads.
#[test]
fn deleting_the_last_item_of_a_shared_line_keeps_the_first_whole() {
    let source = "pub fn keep() -> u32 { 1 } fn gone() -> u32 { 2 }\r\npub fn other() -> u32 {\r\n    0\r\n}\r\n";
    let after = cut(source, "src/a.rs", "gone", 1);
    assert!(syn::parse_file(&after).is_ok(), "{after:?}");
    assert_eq!(
        after.replace(" \r\n", "\r\n"),
        "pub fn keep() -> u32 { 1 }\r\npub fn other() -> u32 {\r\n    0\r\n}\r\n"
    );
    let span = |name: &str| {
        removal_span(
            source,
            &locate(source, "src/a.rs", name, 1).expect("located"),
        )
        .expect("a span")
    };
    let (keep, gone) = (span("keep"), span("gone"));
    assert!(keep.1 <= gone.0, "{keep:?} {gone:?}");
    let both = format!("{}{}", &source[..keep.0], &source[gone.1..]);
    assert_eq!(both, "\r\npub fn other() -> u32 {\r\n    0\r\n}\r\n");
}
