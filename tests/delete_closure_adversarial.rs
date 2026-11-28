//! Adversarial checks for `delete_closure`, written independently of the fix they verify.
//!
//! Each case is a near variant of a P0 gap: other declaration forms and line endings for the
//! extent cut, other places a name hides from the graph for the name net, other route shapes
//! for endpoints. Every plan that is answered is applied, and the result is parsed (`syn` for
//! Rust) or checked for structure (brackets for JavaScript, blocks for Python).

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
    let root = std::env::temp_dir().join(format!("wvxr-adv-{}-{name}", std::process::id()));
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
        NodeKind::Struct
        | NodeKind::Enum
        | NodeKind::Trait
        | NodeKind::Constant
        | NodeKind::Static
        | NodeKind::TypeAlias => 1,
        _ => 9,
    }
}

/// The graph id of the declaration `name` in `file`, functions first.
fn symbol_id(state: &RepositoryState, file: &str, name: &str) -> String {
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
    let Some(node) = found.first() else {
        let seen = state
            .graph()
            .nodes()
            .iter()
            .map(|node| format!("{:?} {}", node.kind, node.label))
            .collect::<Vec<_>>();
        panic!("{file}#{name} is missing from the graph: {seen:?}");
    };
    node.id.as_str().to_owned()
}

fn endpoint_id(state: &RepositoryState, label: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| node.kind == NodeKind::Endpoint && node.label == label)
        .map_or_else(
            || panic!("endpoint {label} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

fn answer_for(state: &RepositoryState, id: &str, scope: &str) -> Value {
    RefactorSession::read_only()
        .call(
            state,
            "delete_closure",
            &json!({"symbol": id, "scope": scope}),
        )
        .expect("declared tool")
}

/// Opens the fixture and asks `delete_closure` about `name` in `file`.
fn plan_for(root: &Path, file: &str, name: &str, scope: &str) -> (Value, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = symbol_id(&state, file, name);
    (answer_for(&state, &id, scope), state)
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Previews and applies the plan; both steps must succeed.
fn apply(state: &RepositoryState, planned: &Value) {
    assert_eq!(status(planned), "PLANNED", "{planned:?}");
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

fn labels(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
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
                .is_some_and(|label| label.trim_end_matches("()") == name)
        })
        .and_then(|row| row.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
}

fn rust_parses(source: &str) -> bool {
    syn::parse_file(source).is_ok()
}

/// Brackets balance outside strings and comments, and no list or object opens with a comma.
fn js_shape_holds(source: &str) -> bool {
    let mut stack = Vec::new();
    let mut code = String::new();
    let mut chars = source.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|next| *next != '\n') {
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                for current in chars.by_ref() {
                    if previous == '*' && current == '/' {
                        break;
                    }
                    previous = current;
                }
            }
            '"' | '\'' | '`' => {
                let mut escaped = false;
                for current in chars.by_ref() {
                    if escaped {
                        escaped = false;
                    } else if current == '\\' {
                        escaped = true;
                    } else if current == character {
                        break;
                    }
                }
                code.push('s');
            }
            '(' | '[' | '{' => {
                stack.push(character);
                code.push(character);
            }
            ')' | ']' | '}' => {
                let open = match character {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if stack.pop() != Some(open) {
                    return false;
                }
                code.push(character);
            }
            other if other.is_whitespace() => {}
            other => code.push(other),
        }
    }
    stack.is_empty() && !code.contains("{,") && !code.contains(",,") && !code.contains("(,")
}

/// Python block structure: every opener has a deeper body, nothing is indented without one.
fn python_blocks_hold(source: &str) -> bool {
    let mut levels = vec![0_usize];
    let mut opener = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let current = levels.last().copied().unwrap_or(0);
        if opener {
            if indent <= current {
                return false;
            }
            levels.push(indent);
        } else if indent > current {
            return false;
        } else {
            while levels.last().is_some_and(|level| *level > indent) {
                levels.pop();
            }
            if levels.last() != Some(&indent) {
                return false;
            }
        }
        opener = trimmed.ends_with(':');
    }
    !opener
}

fn crlf_only(source: &str) -> bool {
    source
        .match_indices('\n')
        .all(|(index, _)| index > 0 && &source[index - 1..index] == "\r")
}

// ---------------------------------------------------------------------------------------------
// Rust extents
// ---------------------------------------------------------------------------------------------

#[test]
fn crlf_rust_items_go_with_their_docs_and_attributes() {
    let source = "/// Entry.\r\n#[must_use]\r\npub fn seed() -> u32 {\r\n    helper() + 1\r\n}\r\n\r\n/// Helper docs.\r\n#[inline]\r\nfn helper() -> u32 {\r\n    2\r\n}\r\n\r\npub fn keep() -> u32 {\r\n    3\r\n}\r\n";
    let root = fixture(
        "rs-crlf",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\r\n"),
            ("src/a.rs", source),
        ],
    );
    let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
    assert!(
        labels(&planned, "deleted").contains(&"helper".to_owned()),
        "{planned:?}"
    );
    apply(&state, &planned);
    let after = read(&root, "src/a.rs");
    assert!(rust_parses(&after), "{after}");
    assert!(crlf_only(&after), "{after:?}");
    assert_eq!(after, "pub fn keep() -> u32 {\r\n    3\r\n}\r\n");
}

#[test]
fn an_impl_method_goes_with_its_docs_attribute_and_private_callee() {
    let source = "pub struct Foo;\n\nimpl Foo {\n    /// Bar docs.\n    #[inline]\n    pub fn bar(&self) -> u32 {\n        self.baz()\n    }\n\n    fn baz(&self) -> u32 {\n        1\n    }\n\n    pub fn keep(&self) -> u32 {\n        2\n    }\n}\n";
    let root = fixture("rs-method", &[CARGO, LIB, ("src/a.rs", source)]);
    let (planned, state) = plan_for(&root, "src/a.rs", "bar", "exclusive");
    apply(&state, &planned);
    let after = read(&root, "src/a.rs");
    assert!(rust_parses(&after), "{after}");
    for gone in ["Bar docs", "#[inline]", "fn bar", "fn baz"] {
        assert!(!after.contains(gone), "{gone} stayed: {after}");
    }
    assert!(after.contains("pub fn keep(&self) -> u32 {"), "{after}");
}

#[test]
fn an_item_in_an_inline_module_is_cut_whole() {
    let source = "pub mod inner {\n    /// Docs.\n    #[must_use]\n    pub fn seed() -> u32 {\n        helper()\n    }\n\n    fn helper() -> u32 {\n        2\n    }\n\n    pub fn keep() {}\n}\n";
    let root = fixture("rs-inline-mod", &[CARGO, LIB, ("src/a.rs", source)]);
    let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
    apply(&state, &planned);
    let after = read(&root, "src/a.rs");
    assert!(rust_parses(&after), "{after}");
    for gone in ["Docs.", "must_use", "seed", "helper"] {
        assert!(!after.contains(gone), "{gone} stayed: {after}");
    }
    assert!(after.contains("pub fn keep() {}"), "{after}");
}

#[test]
fn a_test_in_a_cfg_test_module_takes_its_multiline_attribute_along() {
    let source = "pub fn keep() -> u32 {\n    1\n}\n\nfn helper_only_tests() -> u32 {\n    3\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    /// A test.\n    #[test]\n    #[should_panic(\n        expected = \"boom\"\n    )]\n    fn seed() {\n        let _ = helper_only_tests();\n        panic!(\"boom\");\n    }\n\n    #[test]\n    fn other() {\n        assert_eq!(keep(), 1);\n    }\n}\n";
    let root = fixture("rs-test-mod", &[CARGO, LIB, ("src/a.rs", source)]);
    let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
    apply(&state, &planned);
    let after = read(&root, "src/a.rs");
    assert!(rust_parses(&after), "{after}");
    for gone in ["should_panic", "boom", "A test.", "helper_only_tests"] {
        assert!(!after.contains(gone), "{gone} stayed: {after}");
    }
    assert!(
        after.contains("    #[test]\n    fn other() {\n        assert_eq!(keep(), 1);\n    }\n"),
        "{after}"
    );
}

#[test]
fn multiline_attributes_block_docs_where_clauses_and_trailing_comments_are_cut() {
    let cases = [
        (
            "rs-multiline-attr",
            "/**\n * Block docs.\n */\n#[cfg_attr(\n    test,\n    allow(dead_code)\n)]\npub fn seed() -> u32 {\n    helper()\n}\n\n#[cfg_attr(\n    test,\n    allow(dead_code)\n)]\nfn helper() -> u32 {\n    2\n}\n\npub fn keep() {}\n",
        ),
        (
            "rs-where",
            "pub fn seed<T>(f: T) -> u32\nwhere\n    T: Fn() -> u32,\n{\n    f() + helper::<u8>(&[1])\n}\n\nfn helper<X>(_: &[X]) -> u32 where X: Copy {\n    2\n}\n\npub fn keep() {}\n",
        ),
        (
            "rs-trailing-comment",
            "pub fn seed() -> u32 {\n    helper()\n} // end seed\n\nfn helper() -> u32 {\n    2\n} /* end helper */\n\npub fn keep() {}\n",
        ),
    ];
    for (name, source) in cases {
        let root = fixture(name, &[CARGO, LIB, ("src/a.rs", source)]);
        let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
        assert!(
            labels(&planned, "deleted").contains(&"helper".to_owned()),
            "{name}: {planned:?}"
        );
        apply(&state, &planned);
        let after = read(&root, "src/a.rs");
        assert_eq!(after, "pub fn keep() {}\n", "{name}");
    }
}

#[test]
fn every_rust_declaration_kind_is_cut_with_its_trivia() {
    let cases = [
        (
            "LIMIT",
            "/// Limit.\n#[allow(dead_code)]\npub const LIMIT: u32 = 3;\n\npub fn keep() {}\n",
        ),
        (
            "Thing",
            "/// Thing.\n#[derive(Debug, Clone)]\npub struct Thing {\n    x: u32,\n}\n\npub fn keep() {}\n",
        ),
        (
            "Mode",
            "/// E.\n#[derive(Debug)]\npub enum Mode {\n    A,\n    B,\n}\n\npub fn keep() {}\n",
        ),
        (
            "NAMES",
            "/// S.\npub static NAMES: [&str; 2] = [\"a\", \"b\"];\n\npub fn keep() {}\n",
        ),
        (
            "Pair",
            "/// T.\npub type Pair = (u32, u32);\n\npub fn keep() {}\n",
        ),
        (
            "seed",
            "pub async unsafe fn seed() -> u32 {\n    1\n}\n\npub fn keep() {}\n",
        ),
    ];
    for (name, source) in cases {
        let root = fixture(
            &format!("rs-kind-{name}"),
            &[CARGO, LIB, ("src/a.rs", source)],
        );
        let (planned, state) = plan_for(&root, "src/a.rs", name, "exclusive");
        apply(&state, &planned);
        assert_eq!(read(&root, "src/a.rs"), "pub fn keep() {}\n", "{name}");
    }
}

// ---------------------------------------------------------------------------------------------
// Rust name net
// ---------------------------------------------------------------------------------------------

#[test]
fn a_callee_used_from_examples_benches_or_a_build_script_is_kept() {
    let source = "pub fn seed() -> u32 {\n    helper()\n}\n\npub fn helper() -> u32 {\n    2\n}\n";
    let user = "fn main() {\n    println!(\"{}\", fixture::a::helper());\n}\n";
    for path in ["examples/demo.rs", "benches/b.rs", "build.rs"] {
        let name = format!("rs-outside-{}", path.replace(['/', '.'], "-"));
        let root = fixture(&name, &[CARGO, LIB, ("src/a.rs", source), (path, user)]);
        let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
        let reason = kept_reason(&planned, "helper").unwrap_or_default();
        assert!(reason.contains(path), "{path}: {planned:?}");
        apply(&state, &planned);
        let after = read(&root, "src/a.rs");
        assert!(rust_parses(&after), "{after}");
        assert_eq!(after, "pub fn helper() -> u32 {\n    2\n}\n", "{path}");
    }
}

#[test]
fn a_callee_used_as_a_value_in_a_static_or_a_macro_rules_body_is_kept() {
    let cases = [
        (
            "rs-static-value",
            "pub fn seed() -> u32 {\n    helper(1)\n}\n\nfn helper(x: u32) -> u32 {\n    x + 5\n}\n\npub(crate) static HOOK: fn(u32) -> u32 = helper;\n\npub fn run() -> u32 {\n    HOOK(1)\n}\n",
        ),
        (
            "rs-macro-rules",
            "pub fn seed() -> u32 {\n    helper(1)\n}\n\npub fn helper(x: u32) -> u32 {\n    x\n}\n\n#[macro_export]\nmacro_rules! call_helper {\n    () => {\n        $crate::a::helper(1)\n    };\n}\n",
        ),
    ];
    for (name, source) in cases {
        let root = fixture(name, &[CARGO, LIB, ("src/a.rs", source)]);
        let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
        assert!(
            kept_reason(&planned, "helper").is_some(),
            "{name}: {planned:?}"
        );
        apply(&state, &planned);
        let after = read(&root, "src/a.rs");
        assert!(rust_parses(&after), "{after}");
        assert!(!after.contains("fn seed"), "{after}");
        assert!(after.contains("fn helper(x: u32) -> u32 {"), "{after}");
    }
}

#[test]
fn a_rust_selection_imported_under_an_alias_is_unproven() {
    let root = fixture(
        "rs-use-alias",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn seed() -> u32 {\n    1\n}\n"),
            (
                "src/b.rs",
                "use crate::a::seed as first;\n\npub fn run() -> u32 {\n    first()\n}\n",
            ),
        ],
    );
    let (answer, _) = plan_for(&root, "src/a.rs", "seed", "exclusive");
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// JavaScript
// ---------------------------------------------------------------------------------------------

#[test]
fn a_const_arrow_function_goes_with_export_const_and_its_jsdoc() {
    let source = "/** seed */\nexport const seed = () => {\n  return helper(1)\n}\n\nconst helper = (v) => {\n  return v + 1\n}\n\nexport function keep() {\n  return 1\n}\n";
    let root = fixture("js-arrow", &[PACKAGE, ("src/a.mjs", source)]);
    let (planned, state) = plan_for(&root, "src/a.mjs", "seed", "exclusive");
    apply(&state, &planned);
    assert_eq!(
        read(&root, "src/a.mjs"),
        "export function keep() {\n  return 1\n}\n"
    );
}

#[test]
fn crlf_jsdoc_and_line_comments_go_with_their_functions() {
    let source = "/**\r\n * Seed.\r\n */\r\nexport function seed() {\r\n  return helper()\r\n}\r\n\r\n// helper comment\r\nfunction helper() {\r\n  return 1\r\n}\r\n\r\nexport function keep() {\r\n  return 1\r\n}\r\n";
    let root = fixture("js-crlf", &[PACKAGE, ("src/a.mjs", source)]);
    let (planned, state) = plan_for(&root, "src/a.mjs", "seed", "exclusive");
    apply(&state, &planned);
    assert_eq!(
        read(&root, "src/a.mjs"),
        "export function keep() {\r\n  return 1\r\n}\r\n"
    );
}

#[test]
fn an_aliased_import_blocks_inside_a_function_and_at_module_level() {
    let source = "export function double(v) {\n  return v * 2\n}\n\nexport function keep() {\n  return 1\n}\n";
    let users = [
        (
            "src/b.mjs",
            "import { double as twice } from './a.mjs'\n\nexport function run() {\n  return twice(2)\n}\n",
        ),
        (
            "src/c.mjs",
            "import { double as twice } from './a.mjs'\n\nconsole.log(twice(2))\n",
        ),
    ];
    for (path, user) in users {
        let name = format!("js-alias-{}", path.replace(['/', '.'], "-"));
        let root = fixture(&name, &[PACKAGE, ("src/a.mjs", source), (path, user)]);
        let (answer, _) = plan_for(&root, "src/a.mjs", "double", "exclusive");
        assert_eq!(status(&answer), "BLOCKED", "{path}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{answer:?}");
        assert!(format!("{answer:?}").contains(path), "{answer:?}");
    }
}

#[test]
fn a_callee_used_in_a_template_literal_elsewhere_is_kept_with_its_import() {
    let user = "import { helper } from './a.mjs'\n\nexport const text = `value ${helper()}`\n";
    let root = fixture(
        "js-template",
        &[
            PACKAGE,
            (
                "src/a.mjs",
                "export function seed() {\n  return helper()\n}\n\nexport function helper() {\n  return 1\n}\n",
            ),
            ("src/b.mjs", user),
        ],
    );
    let (planned, state) = plan_for(&root, "src/a.mjs", "seed", "exclusive");
    assert!(kept_reason(&planned, "helper").is_some(), "{planned:?}");
    apply(&state, &planned);
    assert_eq!(
        read(&root, "src/a.mjs"),
        "export function helper() {\n  return 1\n}\n"
    );
    assert_eq!(read(&root, "src/b.mjs"), user);
}

#[test]
fn a_commonjs_export_list_makes_the_selection_unproven() {
    let root = fixture(
        "js-cjs",
        &[
            ("package.json", "{\"name\":\"f\"}\n"),
            (
                "src/a.js",
                "function double(v) {\n  return v * 2\n}\n\nfunction keep() {\n  return 1\n}\n\nmodule.exports = { double, keep }\n",
            ),
        ],
    );
    let (answer, _) = plan_for(&root, "src/a.js", "double", "exclusive");
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
}

const ROUTES: &str = concat!(
    "const app = {\n",
    "  get(path, handler) {\n",
    "    return handler\n",
    "  },\n",
    "}\n",
    "\n",
    "/** Health. */\n",
    "function health() {\n",
    "  return 1\n",
    "}\n",
    "\n",
    "export function metrics() {\n",
    "  return 2\n",
    "}\n",
    "\n",
    "app.get(\n",
    "  '/health',\n",
    "  health,\n",
    ")\n",
    "app.get('/metrics', metrics)\n",
);

#[test]
fn a_multiline_route_registration_and_jsdoc_go_with_the_handler() {
    let root = fixture("js-multiline-route", &[PACKAGE, ("src/routes.mjs", ROUTES)]);
    let (planned, state) = plan_for(&root, "src/routes.mjs", "health", "exclusive");
    apply(&state, &planned);
    let after = read(&root, "src/routes.mjs");
    assert!(js_shape_holds(&after), "{after}");
    assert_eq!(
        after,
        concat!(
            "const app = {\n",
            "  get(path, handler) {\n",
            "    return handler\n",
            "  },\n",
            "}\n",
            "\n",
            "export function metrics() {\n",
            "  return 2\n",
            "}\n",
            "\n",
            "app.get('/metrics', metrics)\n",
        )
    );
}

#[test]
fn a_handler_also_used_as_a_value_stays_when_its_route_goes() {
    let source = "const app = {\n  get(path, handler) {\n    return handler\n  },\n}\n\nfunction health() {\n  return 1\n}\n\nexport const handlers = [health]\n\napp.get('/health', health)\n";
    let root = fixture("js-handler-value", &[PACKAGE, ("src/a.mjs", source)]);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let state = engine.state().clone();
    let id = endpoint_id(&state, "GET /health");
    let planned = answer_for(&state, &id, "exclusive");
    assert!(kept_reason(&planned, "health").is_some(), "{planned:?}");
    apply(&state, &planned);
    let after = read(&root, "src/a.mjs");
    assert!(js_shape_holds(&after), "{after}");
    assert!(after.contains("function health() {"), "{after}");
    assert!(
        after.contains("export const handlers = [health]"),
        "{after}"
    );
    assert!(!after.contains("app.get('/health'"), "{after}");
}

#[test]
fn a_bare_route_path_served_by_two_methods_lists_both() {
    let source = "const app = {\n  get(path, handler) {\n    return handler\n  },\n  post(path, handler) {\n    return handler\n  },\n}\n\nexport function users() {\n  return 2\n}\n\nexport function create() {\n  return 3\n}\n\napp.get('/users/:id', users)\napp.post('/users/:id', create)\n";
    let root = fixture("js-bare-two", &[PACKAGE, ("src/routes.mjs", source)]);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "delete_closure",
            &json!({"symbol": "/users/:id"}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert_eq!(
        answer.get("candidateCount").and_then(Value::as_u64),
        Some(2),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------------------------

#[test]
fn a_crlf_decorated_python_function_is_cut_whole() {
    let source = "def traced(fn):\r\n    return fn\r\n\r\n\r\ndef helper(v):\r\n    return v + 1\r\n\r\n\r\n@traced\r\ndef seed(v):\r\n    return helper(v)\r\n\r\n\r\ndef keep():\r\n    return 1\r\n";
    let root = fixture("py-crlf", &[("pkg/a.py", source)]);
    let (planned, state) = plan_for(&root, "pkg/a.py", "seed", "exclusive");
    apply(&state, &planned);
    let after = read(&root, "pkg/a.py");
    assert!(python_blocks_hold(&after), "{after}");
    assert!(crlf_only(&after), "{after:?}");
    for gone in ["@traced", "def seed", "def helper", "helper(v)"] {
        assert!(!after.contains(gone), "{gone} stayed: {after}");
    }
    assert!(
        after.starts_with("def traced(fn):\r\n    return fn\r\n"),
        "{after}"
    );
    assert!(after.contains("def keep():\r\n    return 1\r\n"), "{after}");
}

#[test]
fn python_methods_async_functions_one_liners_and_multiline_decorators_are_cut_whole() {
    let cases = [
        (
            "py-static",
            "class Holder:\n    @staticmethod\n    def seed():\n        return Holder._helper()\n\n    @staticmethod\n    def _helper():\n        return 1\n\n    def keep(self):\n        return 2\n",
            "def keep(self):\n        return 2\n",
        ),
        (
            "py-async",
            "async def seed():\n    \"\"\"Docs\nat column zero\n\"\"\"\n    return await helper()\n\n\nasync def helper():\n    return 1\n\n\ndef keep():\n    return 2\n",
            "def keep():\n    return 2\n",
        ),
        (
            "py-one-line",
            "def keep():\n    return 2\n\n\ndef seed(): return helper()\ndef helper(): return 1",
            "def keep():\n    return 2\n",
        ),
        (
            "py-multiline-decorator",
            "def route(path, **kw):\n    def wrap(fn):\n        return fn\n    return wrap\n\n\n@route(\n    \"/x\",\n    methods=[\"GET\"],\n)\ndef seed():\n    return helper()\n\n\ndef helper():\n    return 1\n\n\ndef keep():\n    return 2\n",
            "def keep():\n    return 2\n",
        ),
    ];
    for (name, source, stays) in cases {
        let root = fixture(name, &[("pkg/a.py", source)]);
        let (planned, state) = plan_for(&root, "pkg/a.py", "seed", "exclusive");
        apply(&state, &planned);
        let after = read(&root, "pkg/a.py");
        assert!(python_blocks_hold(&after), "{name}: {after}");
        for gone in ["seed", "helper", "column zero", "methods=", "\"/x\""] {
            assert!(!after.contains(gone), "{name}: {gone} stayed: {after}");
        }
        assert!(after.contains(stays), "{name}: {after}");
    }
}

#[test]
fn a_getattr_string_keeps_a_callee_and_makes_a_selection_unproven() {
    let module = "def seed():\n    return helper(1)\n\n\ndef helper(v):\n    return v\n";
    let user = "from pkg import a\n\n\ndef run():\n    return getattr(a, \"helper\")(2)\n";
    let root = fixture(
        "py-getattr",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/a.py", module),
            ("pkg/b.py", user),
        ],
    );
    let (planned, state) = plan_for(&root, "pkg/a.py", "seed", "exclusive");
    let reason = kept_reason(&planned, "helper").unwrap_or_default();
    assert!(reason.contains("string"), "{planned:?}");
    apply(&state, &planned);
    let after = read(&root, "pkg/a.py");
    assert!(python_blocks_hold(&after), "{after}");
    assert!(after.contains("def helper(v):\n    return v\n"), "{after}");

    let lone = fixture(
        "py-getattr-lone",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/a.py",
                "def helper(v):\n    return v\n\n\ndef keep():\n    return 1\n",
            ),
            ("pkg/b.py", user),
        ],
    );
    let (answer, _) = plan_for(&lone, "pkg/a.py", "helper", "exclusive");
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
}

#[test]
fn a_sort_key_value_keeps_the_callee_and_a_dunder_all_entry_is_unproven() {
    let module = "def seed(xs):\n    return _rkey(xs[0])\n\n\ndef _rkey(x):\n    return -x\n\n\ndef run(xs):\n    return sorted(xs, key=_rkey)\n";
    let root = fixture("py-sort-key", &[("pkg/a.py", module)]);
    let (planned, state) = plan_for(&root, "pkg/a.py", "seed", "exclusive");
    assert!(kept_reason(&planned, "_rkey").is_some(), "{planned:?}");
    apply(&state, &planned);
    let after = read(&root, "pkg/a.py");
    assert!(python_blocks_hold(&after), "{after}");
    assert!(after.contains("def _rkey(x):\n    return -x\n"), "{after}");

    let listed = fixture(
        "py-dunder-all",
        &[(
            "pkg/b.py",
            "__all__ = [\"helper\"]\n\n\ndef helper():\n    return 1\n",
        )],
    );
    let (answer, _) = plan_for(&listed, "pkg/b.py", "helper", "exclusive");
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");

    let stored = fixture(
        "py-dict-value",
        &[(
            "pkg/c.py",
            "def seed():\n    return 1\n\n\nHANDLERS = {\"seed\": seed}\n",
        )],
    );
    let (answer, _) = plan_for(&stored, "pkg/c.py", "seed", "exclusive");
    assert_eq!(status(&answer), "UNPROVEN", "{answer:?}");
}

#[test]
fn a_relative_aliased_python_import_blocks() {
    let module = "def bump(v):\n    return v + 1\n\n\ndef keep():\n    return 1\n";
    let users = [
        (
            "pkg/b.py",
            "from .a import bump as b2\n\n\ndef run():\n    return b2(1)\n",
        ),
        ("pkg/c.py", "from .a import bump as b2\n\nVALUE = b2(1)\n"),
    ];
    for (path, user) in users {
        let name = format!("py-alias-{}", path.replace(['/', '.'], "-"));
        let root = fixture(
            &name,
            &[("pkg/__init__.py", ""), ("pkg/a.py", module), (path, user)],
        );
        let (answer, _) = plan_for(&root, "pkg/a.py", "bump", "exclusive");
        assert_eq!(status(&answer), "BLOCKED", "{path}: {answer:?}");
        assert!(format!("{answer:?}").contains(path), "{answer:?}");
    }
}

#[test]
fn a_flask_route_sharing_its_handler_removes_only_its_decorator() {
    let source = "from flask import Flask\n\napp = Flask(__name__)\n\n\n@app.route(\"/a\")\n@app.route(\"/b\")\ndef shared():\n    return \"ok\"\n\n\n@app.route(\"/c\")\ndef other():\n    return \"c\"\n";
    let root = fixture("py-flask-shared", &[("app/main.py", source)]);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let state = engine.state().clone();
    let id = endpoint_id(&state, "ANY /a");
    let planned = answer_for(&state, &id, "exclusive");
    apply(&state, &planned);
    let after = read(&root, "app/main.py");
    assert!(python_blocks_hold(&after), "{after}");
    assert!(!after.contains("\"/a\""), "{after}");
    assert!(
        after.contains("@app.route(\"/b\")\ndef shared():\n    return \"ok\"\n"),
        "{after}"
    );
    assert!(
        after.contains("@app.route(\"/c\")\ndef other():"),
        "{after}"
    );
}
