//! `delete_closure` defects found by the adversarial verifier of the P0 fix, each with a control
//! that shows the fix does not refuse what it should still plan.
//!
//! Every planned answer here is applied, and the result is checked: Rust with `syn`, the rest
//! by exact text. A refusal must carry no plan.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);
const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);
const LIB: (&str, &str) = ("src/lib.rs", "pub mod a;\n");

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-regress-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn rank(kind: &NodeKind) -> u8 {
    match kind {
        NodeKind::Function | NodeKind::Method => 0,
        NodeKind::Struct | NodeKind::Enum | NodeKind::Trait | NodeKind::Constant => 1,
        _ => 9,
    }
}

fn plan_for(root: &Path, file: &str, name: &str) -> (Value, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let mut found = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| {
            node.label
                .trim_end_matches("()")
                .rsplit([':', '.', '#'])
                .next()
                == Some(name)
                && node.span.as_ref().is_some_and(|span| span.file == file)
                && !matches!(node.kind, NodeKind::Module | NodeKind::File)
        })
        .collect::<Vec<_>>();
    found.sort_by_key(|node| rank(&node.kind));
    let id = found.first().map_or_else(
        || panic!("{file}#{name} is missing from the graph"),
        |node| node.id.as_str().to_owned(),
    );
    let answer = RefactorSession::read_only()
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    (answer, state)
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn reason(value: &Value) -> &str {
    value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn assert_refused(value: &Value, wanted: &str, context: &str) {
    assert_eq!(status(value), wanted, "{context}: {value:?}");
    assert!(value.get("plan").is_none(), "{context}: {value:?}");
}

fn apply(state: &RepositoryState, planned: &Value) {
    let session = RefactorSession::new(true);
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("file")
}

fn labels(value: &Value, list: &str) -> Vec<String> {
    value
        .get(list)
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("symbol").and_then(Value::as_str))
                .map(|label| label.trim_end_matches("()").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn kept_reason(value: &Value, name: &str) -> Option<String> {
    value
        .get("kept")
        .and_then(Value::as_array)?
        .iter()
        .find(|row| {
            row.get("symbol")
                .and_then(Value::as_str)
                .is_some_and(|label| label.trim_end_matches("()").ends_with(name))
        })
        .and_then(|row| row.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
}

fn outsider_files(value: &Value) -> Vec<String> {
    value
        .get("outsiders")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("file").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Deleting an object-literal method takes its separating comma: `{\n,\n  other() {` is a
/// `SyntaxError` the bracket-balance gate passes.
#[test]
fn an_object_literal_method_is_cut_with_its_separating_comma() {
    let cases = [
        (
            "first",
            "export const api = {\n  seed() {\n    return 1\n  },\n  other() {\n    return 2\n  },\n}\n",
            "export const api = {\n  other() {\n    return 2\n  },\n}\n",
        ),
        (
            "last",
            "export const api = {\n  other() {\n    return 2\n  },\n  seed() {\n    return 1\n  }\n}\n",
            "export const api = {\n  other() {\n    return 2\n  },\n}\n",
        ),
        (
            "inline",
            "export const api = { seed() { return 1 }, other() { return 2 } }\n",
            "export const api = { other() { return 2 } }\n",
        ),
    ];
    for (name, source, expected) in cases {
        let root = fixture(&format!("object-{name}"), &[PACKAGE, ("src/a.mjs", source)]);
        let (answer, state) = plan_for(&root, "src/a.mjs", "seed");
        assert_eq!(status(&answer), "PLANNED", "{name}: {answer:?}");
        apply(&state, &answer);
        assert_eq!(read(&root, "src/a.mjs"), expected, "{name}");
    }
}

/// `abstract area(): number` has no `;` and no body, so its measured end was `describe()`'s
/// closing brace: the plan deleted `describe` too, without listing it. A line break ends it, so
/// the plan deletes that one line and nothing of `describe`.
#[test]
fn a_typescript_member_without_semicolon_is_not_measured_into_the_next_member() {
    let shape = "export abstract class Shape {\n  abstract area(): number\n  describe(): string {\n    return 'shape'\n  }\n}\n";
    let user = "import { Shape } from './c'\n\nexport function label(s: Shape): string {\n  return s.describe()\n}\n";
    let root = fixture(
        "ts-abstract",
        &[PACKAGE, ("src/c.ts", shape), ("src/d.ts", user)],
    );
    let (answer, state) = plan_for(&root, "src/c.ts", "area");
    assert_eq!(status(&answer), "PLANNED", "abstract member: {answer:?}");
    assert_eq!(labels(&answer, "deleted"), vec!["area".to_owned()]);
    apply(&state, &answer);
    assert_eq!(
        read(&root, "src/c.ts"),
        "export abstract class Shape {\n  describe(): string {\n    return 'shape'\n  }\n}\n"
    );
}

/// `declare function legacy(): void` was measured to the end of the next function, which the
/// plan then absorbed as `contained`. A line break ends it: as the selection or as a callee it
/// goes alone, and the next function is never touched.
#[test]
fn a_declare_function_without_semicolon_never_takes_the_next_function() {
    let module =
        "declare function legacy(): void\n\nexport function modern(): number {\n  return 1\n}\n";
    let user = "import { modern } from './a'\n\nexport function run(values: number[]) {\n  return values.map(modern)\n}\n";
    let root = fixture(
        "ts-declare",
        &[PACKAGE, ("src/a.ts", module), ("src/b.ts", user)],
    );
    let (answer, state) = plan_for(&root, "src/a.ts", "legacy");
    assert_eq!(
        status(&answer),
        "PLANNED",
        "declare as selection: {answer:?}"
    );
    assert_eq!(labels(&answer, "deleted"), vec!["legacy".to_owned()]);
    apply(&state, &answer);
    assert_eq!(
        read(&root, "src/a.ts"),
        "export function modern(): number {\n  return 1\n}\n"
    );

    let caller = "declare function legacy(): void\n\nexport function modern(): number {\n  return 1\n}\n\nexport function seed() {\n  legacy()\n}\n";
    let root = fixture(
        "ts-declare-callee",
        &[PACKAGE, ("src/a.ts", caller), ("src/b.ts", user)],
    );
    let (answer, state) = plan_for(&root, "src/a.ts", "seed");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        !labels(&answer, "deleted").contains(&"modern".to_owned()),
        "{answer:?}"
    );
    apply(&state, &answer);
    let after = read(&root, "src/a.ts");
    assert!(!after.contains("seed"), "{after}");
    assert!(
        after.contains("export function modern(): number {\n  return 1\n}"),
        "{after}"
    );
    assert_eq!(read(&root, "src/b.ts"), user);
}

/// A fixture name, the declaring module, the selected symbol, and the files that use it.
type DefaultCase = (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// A default export is imported under any name. Neither the graph nor the name net sees
/// `import twice from`, `import Thing from`, `m.default(...)` or `export { default as twice }`,
/// so every importer failed to link after a PLANNED plan.
#[test]
fn a_default_export_used_under_another_name_is_blocked() {
    let function = "export default function double(v) {\n  return v * 2\n}\n\nexport function keep() {\n  return 1\n}\n";
    let class = "export default class Widget {\n  render() {\n    return 1\n  }\n}\n\nexport function keep() {\n  return 1\n}\n";
    let cases: [DefaultCase; 5] = [
        (
            "default-import",
            function,
            "double",
            &[(
                "src/b.mjs",
                "import twice from './a.mjs'\n\nexport function run() {\n  return twice(2)\n}\n",
            )],
        ),
        (
            "default-class",
            class,
            "Widget",
            &[(
                "src/b.mjs",
                "import Thing from './a.mjs'\n\nexport function build() {\n  return new Thing()\n}\n",
            )],
        ),
        (
            "default-namespace",
            function,
            "double",
            &[(
                "src/b.mjs",
                "import * as m from './a.mjs'\n\nexport function run() {\n  return m.default(2)\n}\n",
            )],
        ),
        (
            "default-reexport",
            function,
            "double",
            &[
                ("src/b.mjs", "export { default as twice } from './a.mjs'\n"),
                (
                    "src/d.mjs",
                    "import { twice } from './b.mjs'\n\nexport function run() {\n  return twice(2)\n}\n",
                ),
            ],
        ),
        (
            "default-dynamic",
            function,
            "double",
            &[(
                "src/b.mjs",
                "export async function run() {\n  const loaded = await import('./a.mjs')\n  return loaded.default(2)\n}\n",
            )],
        ),
    ];
    for (name, module, symbol, users) in cases {
        let mut files = vec![PACKAGE, ("src/a.mjs", module)];
        files.extend_from_slice(users);
        let root = fixture(name, &files);
        let (answer, _) = plan_for(&root, "src/a.mjs", symbol);
        assert_refused(&answer, "BLOCKED", name);
        assert!(
            outsider_files(&answer).contains(&"src/b.mjs".to_owned()),
            "{name}: {answer:?}"
        );
    }
}

/// Named imports and namespace member access of the module's other exports do not reach its
/// default export, so they do not stop its deletion.
#[test]
fn a_default_export_nobody_imports_by_default_is_still_planned() {
    let module = "export default function double(v) {\n  return v * 2\n}\n\nexport function keep() {\n  return 1\n}\n";
    let user = "import { keep } from './a.mjs'\nimport * as m from './a.mjs'\n\nexport function run() {\n  return keep() + m.keep()\n}\n";
    let root = fixture(
        "default-unused",
        &[PACKAGE, ("src/a.mjs", module), ("src/b.mjs", user)],
    );
    let (answer, state) = plan_for(&root, "src/a.mjs", "double");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&state, &answer);
    assert_eq!(
        read(&root, "src/a.mjs"),
        "export function keep() {\n  return 1\n}\n"
    );
    assert_eq!(read(&root, "src/b.mjs"), user);
}

/// `export { double as twice } from './a.mjs'` was cut as an import of the deleted symbol, which
/// explained the only `double` while `twice` was still imported from the barrel. An alias that
/// is still used blocks; one nobody uses goes with the deletion.
#[test]
fn an_aliased_re_export_keeps_its_source_symbol_while_the_alias_is_used() {
    let module = "export function double(v) {\n  return v * 2\n}\n\nexport function keep() {\n  return 1\n}\n";
    let barrel = "export { double as twice } from './a.mjs'\n";
    let consumer =
        "import { twice } from './index.mjs'\n\nexport function run() {\n  return twice(2)\n}\n";
    let root = fixture(
        "aliased-reexport",
        &[
            PACKAGE,
            ("src/a.mjs", module),
            ("src/index.mjs", barrel),
            ("src/c.mjs", consumer),
        ],
    );
    let (answer, _) = plan_for(&root, "src/a.mjs", "double");
    assert_refused(&answer, "BLOCKED", "aliased re-export");
    assert!(
        outsider_files(&answer).contains(&"src/index.mjs".to_owned()),
        "{answer:?}"
    );

    let root = fixture(
        "aliased-reexport-unused",
        &[PACKAGE, ("src/a.mjs", module), ("src/index.mjs", barrel)],
    );
    let (answer, state) = plan_for(&root, "src/a.mjs", "double");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&state, &answer);
    assert_eq!(read(&root, "src/index.mjs"), "");
    assert_eq!(
        read(&root, "src/a.mjs"),
        "export function keep() {\n  return 1\n}\n"
    );
}

/// `impl Drop for Guard {}` without `drop` fails with E0046, but `syn` parses it. A method the
/// compiler calls through a trait is refused as the selection, like `main`; a Python dunder
/// likewise.
#[test]
fn a_method_the_language_calls_by_role_is_not_planned_away() {
    let source = "pub struct Guard;\n\nimpl Drop for Guard {\n    fn drop(&mut self) {\n        cleanup();\n    }\n}\n\nfn cleanup() {}\n\npub fn make() -> Guard {\n    Guard\n}\n";
    let root = fixture("drop-impl", &[CARGO, LIB, ("src/a.rs", source)]);
    let (answer, _) = plan_for(&root, "src/a.rs", "drop");
    assert_refused(&answer, "BLOCKED", "trait impl method");
    assert!(reason(&answer).contains("`Drop`"), "{answer:?}");
    assert_eq!(read(&root, "src/a.rs"), source);

    let python = "class Money:\n    def __init__(self, cents):\n        self.cents = cents\n\n    def __eq__(self, other):\n        return self.cents == other.cents\n";
    let root = fixture("py-dunder", &[("pkg/money.py", python)]);
    let (answer, _) = plan_for(&root, "pkg/money.py", "__eq__");
    assert_refused(&answer, "BLOCKED", "dunder");
}

/// The parser starts `pub const unsafe fn` and `extern "C" fn` at `fn`; the cut left the
/// qualifiers behind and the planner refused its own unparseable plan.
#[test]
fn qualified_rust_functions_are_cut_from_their_first_qualifier() {
    let cases = [
        (
            "const-unsafe",
            "/// cu\npub const unsafe fn seed() -> u32 {\n    1\n}\n\npub fn keep() {}\n",
        ),
        (
            "extern-c",
            "extern \"C\" fn seed() -> u32 {\n    1\n}\n\npub fn keep() {}\n",
        ),
        (
            "restricted-unsafe-extern",
            "#[inline]\npub(crate) unsafe extern \"C\" fn seed() -> u32 {\n    1\n}\n\npub fn keep() {}\n",
        ),
        (
            "const-unsafe-callee",
            "pub fn seed() -> u32 {\n    helper()\n}\n\nconst unsafe fn helper_inner() -> u32 {\n    1\n}\n\nfn helper() -> u32 {\n    unsafe { helper_inner() }\n}\n\npub fn keep() {}\n",
        ),
    ];
    for (name, source) in cases {
        let root = fixture(name, &[CARGO, LIB, ("src/a.rs", source)]);
        let (answer, state) = plan_for(&root, "src/a.rs", "seed");
        assert_eq!(status(&answer), "PLANNED", "{name}: {answer:?}");
        apply(&state, &answer);
        let after = read(&root, "src/a.rs");
        assert!(syn::parse_file(&after).is_ok(), "{name}: {after}");
        assert_eq!(after, "pub fn keep() {}\n", "{name}");
    }
}

/// TypeScript code cannot call a Python function by name, so a TypeScript namesake does not
/// make a Python deletion unproven. A string in another language still does.
#[test]
fn a_namesake_in_another_language_is_not_a_use_but_a_string_is() {
    let module = "def describe():\n    return 1\n\n\ndef keep():\n    return 2\n";
    let other = "export function describe(): number {\n  return 1\n}\n";
    let root = fixture(
        "cross-language",
        &[PACKAGE, ("pkg/a.py", module), ("src/b.ts", other)],
    );
    let (answer, state) = plan_for(&root, "pkg/a.py", "describe");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&state, &answer);
    let after = read(&root, "pkg/a.py");
    assert_eq!(after.trim_start(), "def keep():\n    return 2\n", "{after}");
    assert_eq!(read(&root, "src/b.ts"), other);

    let rpc = "export function call(rpc: (name: string) => void) {\n  rpc('describe')\n}\n";
    let root = fixture(
        "cross-language-string",
        &[PACKAGE, ("pkg/a.py", module), ("src/b.ts", rpc)],
    );
    let (answer, _) = plan_for(&root, "pkg/a.py", "describe");
    assert_refused(&answer, "UNPROVEN", "string in another language");
}

/// `@contextmanager` wraps a function and registers it nowhere: a callee only the selection
/// calls goes with it. A registering decorator still keeps its callee, and the reason no longer
/// claims nothing calls it by name.
#[test]
fn a_wrapping_decorator_does_not_keep_a_callee_and_a_registering_one_says_why() {
    let source = "from contextlib import contextmanager\n\n\ndef seed():\n    with opened() as handle:\n        return handle\n\n\n@contextmanager\ndef opened():\n    yield 1\n\n\ndef keep():\n    return 2\n";
    let root = fixture("decorated-callee", &[("pkg/a.py", source)]);
    let (answer, state) = plan_for(&root, "pkg/a.py", "seed");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(
        labels(&answer, "deleted").contains(&"opened".to_owned()),
        "{answer:?}"
    );
    apply(&state, &answer);
    let after = read(&root, "pkg/a.py");
    assert!(
        after.starts_with("from contextlib import contextmanager\n"),
        "{after}"
    );
    assert!(after.ends_with("\ndef keep():\n    return 2\n"), "{after}");
    assert!(
        !after.contains("seed") && !after.contains("opened") && !after.contains('@'),
        "{after}"
    );

    let fixture_source = "import pytest\n\n\ndef seed():\n    return helper()\n\n\n@pytest.fixture\ndef helper():\n    return 1\n";
    let root = fixture(
        "registered-callee",
        &[("pkg/conftest_like.py", fixture_source)],
    );
    let (answer, _) = plan_for(&root, "pkg/conftest_like.py", "seed");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let why = kept_reason(&answer, "helper").unwrap_or_default();
    assert!(why.contains("pytest.fixture"), "{answer:?}");
    assert!(!why.contains("nothing calls it by name"), "{why}");
}
