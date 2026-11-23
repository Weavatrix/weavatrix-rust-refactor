//! Adversarial checks of `delete_readiness`, written independently of the fix's own tests.
//!
//! Each fixture is a near variant of a gap the evaluation found: another macro, another
//! callback position, another language, CRLF, nested scopes, multi-line attributes and
//! decorators. A span check deletes exactly the reported lines and compares the result with the
//! source a careful human would leave behind.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-adv-ready-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn readiness(root: &Path, symbol: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "delete_readiness",
            &json!({"symbol": symbol}),
        )
        .expect("declared tool")
}

fn text<'value>(value: &'value Value, key: &str) -> &'value str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn safe(answer: &Value) -> String {
    match answer.get("safe") {
        Some(value) if value.as_bool() == Some(true) => "true".to_owned(),
        Some(value) if value.as_bool() == Some(false) => "false".to_owned(),
        Some(value) => value.as_str().unwrap_or("?").to_owned(),
        None => "missing".to_owned(),
    }
}

fn ok(answer: &Value) {
    assert_eq!(text(answer, "status"), "OK", "{answer:?}");
    assert_eq!(text(answer, "verdict"), "REVIEW_REQUIRED", "{answer:?}");
}

fn sites(answer: &Value) -> Vec<String> {
    let mut found = Vec::new();
    let mut push = |list: Option<&Value>| {
        for item in list.and_then(Value::as_array).into_iter().flatten() {
            let line = item.get("line").and_then(Value::as_u64).unwrap_or_default();
            found.push(format!("{}:{line}", text(item, "file")));
        }
    };
    push(answer.get("knownReferences"));
    let net = answer.get("unexplainedOccurrences");
    push(net.and_then(|net| net.get("unexplainedCode")));
    push(net.and_then(|net| net.get("uncertainText")));
    found
}

fn not_safe_naming(answer: &Value, site: &str) {
    ok(answer);
    assert_ne!(safe(answer), "true", "{answer:?}");
    let named = sites(answer);
    assert!(
        named.iter().any(|item| item == site),
        "{site} must be named: {named:?} {answer:?}"
    );
}

/// The file after deleting exactly the reported lines and inserting any replacement there.
fn after_deletion(root: &Path, answer: &Value, file: &str) -> String {
    let deletion = answer.get("deletion").expect("deletion");
    assert_eq!(
        deletion.get("endProven").and_then(Value::as_bool),
        Some(true),
        "{answer:?}"
    );
    let line = |key: &str| {
        usize::try_from(deletion.get(key).and_then(Value::as_u64).expect(key)).expect("line")
    };
    let (start, end) = (line("startLine"), line("endLine"));
    let replacement = deletion.get("replacement").and_then(Value::as_str);
    let source = fs::read_to_string(root.join(file)).expect("read");
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::new();
    for (index, row) in source.split_inclusive('\n').enumerate() {
        let number = index + 1;
        if number == start
            && let Some(filler) = replacement
        {
            out.push_str(filler);
            out.push_str(newline);
        }
        if (start..=end).contains(&number) {
            continue;
        }
        out.push_str(row);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Uses the graph has no edge for, in other positions than the fix's own tests
// ---------------------------------------------------------------------------------------------

#[test]
fn rust_uses_in_test_asserts_macro_rules_bodies_and_format_specs_are_not_safe() {
    let root = repository(
        "rust-macros",
        &[
            MANIFEST,
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
            (
                "src/a.rs",
                "fn only_tested() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(super::only_tested(), 1);\n    }\n}\n",
            ),
            ("src/b.rs", "pub(crate) fn listed() -> u32 {\n    1\n}\n"),
            (
                "src/c.rs",
                "macro_rules! twice {\n    () => {\n        crate::b::listed() * 2\n    };\n}\n\npub fn v() -> Vec<u32> {\n    vec![twice!()]\n}\n\nconst LIMIT: usize = 4;\n\npub fn w() -> String {\n    format!(\"{LIMIT:>5}\")\n}\n",
            ),
        ],
    );
    not_safe_naming(&readiness(&root, "only_tested"), "src/a.rs:9");
    not_safe_naming(&readiness(&root, "listed"), "src/c.rs:3");
    let answer = readiness(&root, "LIMIT");
    not_safe_naming(&answer, "src/c.rs:14");
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
}

#[test]
fn javascript_value_uses_in_other_positions_are_not_safe() {
    let root = repository(
        "js-values",
        &[
            PACKAGE,
            (
                "src/ui.ts",
                "function fmt(value: number): string {\n  return String(value)\n}\n\nfunction onClick(): void {}\n\nfunction handler(): number {\n  return 1\n}\n\nfunction label(): string {\n  return 'x'\n}\n\nexport function wire(el: { addEventListener(k: string, f: () => void): void }, xs: number[]) {\n  el.addEventListener('click', onClick)\n  return { list: xs.map(fmt), handler, text: `${label()}!` }\n}\n",
            ),
        ],
    );
    not_safe_naming(&readiness(&root, "fmt"), "src/ui.ts:17");
    not_safe_naming(&readiness(&root, "onClick"), "src/ui.ts:16");
    not_safe_naming(&readiness(&root, "handler"), "src/ui.ts:17");
    not_safe_naming(&readiness(&root, "label"), "src/ui.ts:17");
}

#[test]
fn python_value_uses_text_lookups_and_nested_projects_are_not_safe() {
    let root = repository(
        "py-values",
        &[
            MANIFEST,
            ("src/lib.rs", "pub fn x() {}\n"),
            (
                "tools/py/pyproject.toml",
                "[project]\nname = \"t\"\nversion = \"0\"\n",
            ),
            (
                "tools/py/src/core.py",
                "__all__ = [\"_exported_by_name\"]\n\n\ndef _normalize(selector):\n    return selector.strip()\n\n\ndef _exported_by_name():\n    return 1\n\n\ndef _rkey(x):\n    return -x\n\n\ndef _shown(x):\n    return str(x)\n",
            ),
            (
                "tools/py/src/caller.py",
                "from src import core\n\n\ndef run(v):\n    return getattr(core, \"_normalize\")(v)\n\n\ndef order(xs):\n    return sorted(xs, key=core._rkey)\n\n\ndef show(x):\n    return f\"<{core._shown(x)}>\"\n",
            ),
        ],
    );
    let answer = readiness(&root, "_normalize");
    not_safe_naming(&answer, "tools/py/src/caller.py:5");
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
    not_safe_naming(
        &readiness(&root, "_exported_by_name"),
        "tools/py/src/core.py:1",
    );
    not_safe_naming(&readiness(&root, "_rkey"), "tools/py/src/caller.py:9");
    not_safe_naming(&readiness(&root, "_shown"), "tools/py/src/caller.py:13");
}

// ---------------------------------------------------------------------------------------------
// Deletion spans, checked by applying them
// ---------------------------------------------------------------------------------------------

#[test]
fn a_crlf_rust_span_takes_docs_and_a_multi_line_cfg_attr_and_leaves_clean_neighbours() {
    let source = "fn keep_before() {}\n\n/// Docs line one.\n/// Docs line two.\n#[cfg_attr(\n    feature = \"x\",\n    inline\n)]\n#[allow(dead_code)]\nfn target_fn() -> u32 {\n    1\n}\n\n/// Next docs.\n#[inline]\nfn keep_after() {}\n"
        .replace('\n', "\r\n");
    let root = repository(
        "span-crlf",
        &[MANIFEST, ("src/lib.rs", "mod s;\n"), ("src/s.rs", &source)],
    );
    let answer = readiness(&root, "target_fn");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    assert_eq!(
        after_deletion(&root, &answer, "src/s.rs"),
        "fn keep_before() {}\r\n\r\n/// Next docs.\r\n#[inline]\r\nfn keep_after() {}\r\n"
    );
}

#[test]
fn rust_spans_at_the_edges_of_a_file_remove_the_whole_item() {
    let first = "/// First.\nfn first_item() -> u32 {\n    1\n}\n\nfn second() {}\n";
    let root = repository(
        "span-first",
        &[MANIFEST, ("src/lib.rs", "mod s;\n"), ("src/s.rs", first)],
    );
    let answer = readiness(&root, "first_item");
    ok(&answer);
    assert_eq!(
        after_deletion(&root, &answer, "src/s.rs"),
        "fn second() {}\n"
    );

    let last = "fn keep() {}\n\n/// Last.\nfn last_item() -> u32 {\n    1\n}";
    let root = repository(
        "span-last",
        &[MANIFEST, ("src/lib.rs", "mod s;\n"), ("src/s.rs", last)],
    );
    let answer = readiness(&root, "last_item");
    ok(&answer);
    let left = after_deletion(&root, &answer, "src/s.rs");
    assert_eq!(left.trim_end(), "fn keep() {}", "{left:?}");
}

#[test]
fn a_crlf_python_method_span_takes_its_decorators_comment_and_multi_line_string() {
    let source = "class Holder(object):\n    @decorate(\n        a=1,\n        b=2,\n    )\n    def first(self):\n        return 1\n\n    # comment about middle\n    @staticmethod\n    def _middle():\n        text = \"\"\"\nleft edge\n\"\"\"\n        return text\n\n    @property\n    def last(self):\n        return 3\n"
        .replace('\n', "\r\n");
    let root = repository("span-py-crlf", &[("pkg/holder.py", &source)]);
    let answer = readiness(&root, "_middle");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    assert_eq!(
        after_deletion(&root, &answer, "pkg/holder.py"),
        "class Holder(object):\n    @decorate(\n        a=1,\n        b=2,\n    )\n    def first(self):\n        return 1\n\n    @property\n    def last(self):\n        return 3\n"
            .replace('\n', "\r\n")
    );
    let answer = readiness(&root, "first");
    ok(&answer);
    let left = after_deletion(&root, &answer, "pkg/holder.py");
    assert!(
        !left.contains("@decorate") && !left.contains("a=1") && !left.contains("return 1"),
        "the multi-line decorator and the body go with the method: {left:?}"
    );
    assert!(left.contains("    # comment about middle\r\n    @staticmethod\r\n"));
}

#[test]
fn python_spans_do_not_eat_an_adjacent_decorated_sibling() {
    let source = "class A:\n    @staticmethod\n    def _gone():\n        return 1\n    @staticmethod\n    def kept():\n        return 2\n\n\ndef _one(): return 1\ndef _two():\n    return 2\n\n\ndef _tail():\n    return 3";
    let root = repository("span-py-adjacent", &[("pkg/a.py", source)]);
    let answer = readiness(&root, "_gone");
    ok(&answer);
    assert_eq!(
        after_deletion(&root, &answer, "pkg/a.py"),
        "class A:\n    @staticmethod\n    def kept():\n        return 2\n\n\ndef _one(): return 1\ndef _two():\n    return 2\n\n\ndef _tail():\n    return 3"
    );
    let answer = readiness(&root, "_one");
    ok(&answer);
    assert_eq!(
        after_deletion(&root, &answer, "pkg/a.py"),
        "class A:\n    @staticmethod\n    def _gone():\n        return 1\n    @staticmethod\n    def kept():\n        return 2\n\n\ndef _two():\n    return 2\n\n\ndef _tail():\n    return 3"
    );
    let answer = readiness(&root, "_tail");
    ok(&answer);
    let left = after_deletion(&root, &answer, "pkg/a.py");
    assert!(
        left.trim_end().ends_with("def _two():\n    return 2"),
        "{left:?}"
    );
}

#[test]
fn javascript_and_typescript_spans_take_jsdoc_and_multi_line_decorators() {
    let js = "/**\n * Helper docs.\n * @returns {number}\n */\nfunction helper() {\n  return 1\n}\n\nexport function other() {\n  return 2\n}\n";
    let ts = "export class Comp {\n  @Input({\n    required: true,\n  })\n  value = 1\n\n  @HostListener(\n    'click',\n  )\n  private onClickUnused(): void {\n    return\n  }\n\n  other(): number {\n    return 2\n  }\n}\n";
    let root = repository(
        "span-js",
        &[PACKAGE, ("src/a.mjs", js), ("src/comp.ts", ts)],
    );
    let answer = readiness(&root, "helper");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    assert_eq!(
        after_deletion(&root, &answer, "src/a.mjs"),
        "export function other() {\n  return 2\n}\n"
    );
    let answer = readiness(&root, "onClickUnused");
    ok(&answer);
    assert_ne!(
        safe(&answer),
        "true",
        "a host listener is bound: {answer:?}"
    );
    assert_eq!(
        after_deletion(&root, &answer, "src/comp.ts"),
        "export class Comp {\n  @Input({\n    required: true,\n  })\n  value = 1\n\n  other(): number {\n    return 2\n  }\n}\n"
    );
}

#[test]
fn an_unprovable_extent_is_never_safe() {
    let root = repository(
        "unclosed",
        &[
            PACKAGE,
            (
                "src/u.mjs",
                "export function keep() {\n  return 0\n}\n\nfunction dead() {\n  return 1\n",
            ),
        ],
    );
    let answer = readiness(&root, "dead");
    ok(&answer);
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
    assert_eq!(
        answer
            .get("deletion")
            .and_then(|deletion| deletion.get("endProven"))
            .and_then(Value::as_bool),
        Some(false),
        "{answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Methods, risk patterns, exports, ambiguity, entry points, dispatch, recursion
// ---------------------------------------------------------------------------------------------

#[test]
fn python_methods_are_judged_by_their_calls_not_their_class() {
    let root = repository(
        "py-methods",
        &[(
            "pkg/svc.py",
            "class Service:\n    def _unused(self):\n        return 1\n\n    def _used(self):\n        return 2\n\n    def run(self):\n        return self._used()\n",
        )],
    );
    let answer = readiness(&root, "_unused");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    not_safe_naming(&readiness(&root, "_used"), "pkg/svc.py:9");
}

#[test]
fn risk_patterns_count_only_in_code() {
    let root = repository(
        "js-risk",
        &[
            PACKAGE,
            (
                "src/r.mjs",
                "// we never require( anything here, nor eval( it\nconst HELP = `use require( or import( at your own risk`\n\nfunction dead() {\n  return 1\n}\n\nexport function help() {\n  return HELP\n}\n",
            ),
            (
                "src/d.mjs",
                "function deadToo() {\n  return 1\n}\n\nexport function load(name) {\n  return import(`./${name}.mjs`)\n}\n",
            ),
            (
                "pkg/p.py",
                "class W:\n    def _on_click(self):\n        return 1\n\n    def fire(self, event):\n        return getattr(self, \"_on_\" + event)()\n",
            ),
        ],
    );
    let answer = readiness(&root, "dead");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    let answer = readiness(&root, "deadToo");
    ok(&answer);
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
    assert!(text(&answer, "reason").contains("DYNAMIC_LOADING"));
    let answer = readiness(&root, "_on_click");
    ok(&answer);
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
    assert!(text(&answer, "reason").contains("REFLECTION"));
}

#[test]
fn exported_symbols_are_unproven_without_uses_and_false_with_one() {
    let root = repository(
        "exported",
        &[
            MANIFEST,
            ("src/lib.rs", "pub mod e;\n"),
            (
                "src/e.rs",
                "pub fn unused_pub() {}\n\npub fn used_pub() {}\n\npub fn caller() {\n    used_pub();\n}\n",
            ),
            PACKAGE,
            (
                "src/d.mjs",
                "export default function unusedDefault() {\n  return 1\n}\n",
            ),
        ],
    );
    for symbol in ["unused_pub", "unusedDefault"] {
        let answer = readiness(&root, symbol);
        ok(&answer);
        assert_eq!(safe(&answer), "UNPROVEN", "{symbol}: {answer:?}");
    }
    let answer = readiness(&root, "used_pub");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    assert!(sites(&answer).iter().any(|site| site == "src/e.rs:6"));
}

#[test]
fn ambiguous_names_list_candidates_and_each_candidate_has_its_own_span() {
    let root = repository(
        "ambiguous",
        &[
            ("a/stats.py", "def median(xs):\n    return xs[0]\n"),
            ("b/stats.py", "def median(xs):\n    return xs[1]\n"),
            MANIFEST,
            ("src/lib.rs", "mod p;\npub use p::run;\n"),
            (
                "src/p.rs",
                "#[cfg(unix)]\nfn platform() -> u32 {\n    1\n}\n\n#[cfg(windows)]\nfn platform() -> u32 {\n    2\n}\n\npub fn run() -> u32 {\n    platform()\n}\n",
            ),
        ],
    );
    for (name, count) in [("median", 2), ("platform", 2)] {
        let answer = readiness(&root, name);
        assert_eq!(text(&answer, "status"), "NOT_FOUND", "{answer:?}");
        assert!(
            text(&answer, "reason").contains("more than one"),
            "{answer:?}"
        );
        let candidates = answer
            .get("candidates")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(candidates.len(), count, "{answer:?}");
        for candidate in candidates.iter().filter_map(Value::as_str) {
            ok(&readiness(&root, candidate));
        }
    }
    let unix = readiness(&root, "src/p.rs#platform@2");
    ok(&unix);
    assert_ne!(
        safe(&unix),
        "true",
        "the call in run may be this twin's: {unix:?}"
    );
    let windows = readiness(&root, "src/p.rs#platform@7");
    ok(&windows);
    assert_ne!(safe(&windows), "true", "{windows:?}");
    let left = after_deletion(&root, &windows, "src/p.rs");
    assert_eq!(
        left,
        "#[cfg(unix)]\nfn platform() -> u32 {\n    1\n}\n\npub fn run() -> u32 {\n    platform()\n}\n"
    );
}

#[test]
fn entry_points_of_binaries_examples_and_async_runtimes_are_not_safe() {
    let root = repository(
        "mains",
        &[
            MANIFEST,
            ("src/lib.rs", "pub fn lib() {}\n"),
            ("src/main.rs", "fn main() {\n    println!(\"x\");\n}\n"),
            (
                "examples/demo.rs",
                "#[tokio::main]\nasync fn main() {\n    run().await;\n}\n\nasync fn run() {}\n",
            ),
            ("go.mod", "module x\n\ngo 1.22\n"),
            ("cmd/main.go", "package main\n\nfunc main() {\n}\n"),
        ],
    );
    for id in [
        "src/main.rs#main",
        "examples/demo.rs#main",
        "cmd/main.go#main",
    ] {
        let answer = readiness(&root, id);
        ok(&answer);
        assert_eq!(safe(&answer), "false", "{id}: {answer:?}");
    }
    not_safe_naming(&readiness(&root, "run"), "examples/demo.rs:3");
}

#[test]
fn every_method_of_a_trait_impl_is_dispatched_even_in_a_nested_module() {
    let root = repository(
        "dispatch",
        &[
            MANIFEST,
            ("src/lib.rs", "mod it;\npub use it::inner::Counter;\n"),
            (
                "src/it.rs",
                "pub mod inner {\n    pub struct Counter(pub u32);\n\n    #[cfg(not(test))]\n    impl Iterator for Counter {\n        type Item = char;\n        fn next(&mut self) -> Option<char> {\n            Some('{')\n        }\n        fn size_hint(&self) -> (usize, Option<usize>) {\n            (0, None)\n        }\n    }\n}\n",
            ),
        ],
    );
    for name in ["next", "size_hint"] {
        let answer = readiness(&root, name);
        ok(&answer);
        assert_eq!(safe(&answer), "false", "{name}: {answer:?}");
        assert!(text(&answer, "reason").contains("Iterator"), "{answer:?}");
    }
}

#[test]
fn self_recursion_is_not_a_use_and_mutual_recursion_is() {
    let root = repository(
        "recursion",
        &[
            MANIFEST,
            ("src/lib.rs", "mod m;\n"),
            (
                "src/m.rs",
                "fn ping(n: u32) -> u32 {\n    if n == 0 { 0 } else { pong(n - 1) }\n}\n\nfn pong(n: u32) -> u32 {\n    if n == 0 { 1 } else { ping(n - 1) }\n}\n",
            ),
            (
                "pkg/r.py",
                "def _walk(n):\n    return 0 if n == 0 else _walk(n - 1)\n",
            ),
            PACKAGE,
            (
                "src/k.mjs",
                "function walk(n) {\n  return n === 0 ? 0 : walk(n - 1)\n}\n",
            ),
        ],
    );
    for name in ["_walk", "walk"] {
        let answer = readiness(&root, name);
        ok(&answer);
        assert_eq!(safe(&answer), "true", "{name}: {answer:?}");
    }
    not_safe_naming(&readiness(&root, "ping"), "src/m.rs:6");
}
