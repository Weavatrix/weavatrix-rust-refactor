//! `delete_readiness` against the gaps its own evaluation found.
//!
//! Every case here once came back `safe: true` (or a false, high-confidence "not safe") on a
//! symbol whose deletion broke the build, the test suite or the program at run time. The verdict
//! may be `UNPROVEN` or `false`; it may never be `true` while a use sits where the graph cannot
//! see it, and the deletion span it reports must remove the whole declaration.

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
    let root = std::env::temp_dir().join(format!("wvxr-readiness-{}-{name}", std::process::id()));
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

fn status(answer: &Value) -> &str {
    text(answer, "status")
}

/// The verdict as a string: `"true"`, `"false"` or `"UNPROVEN"`.
fn safe(answer: &Value) -> String {
    match answer.get("safe") {
        Some(value) if value.as_bool() == Some(true) => "true".to_owned(),
        Some(value) if value.as_bool() == Some(false) => "false".to_owned(),
        Some(value) => value.as_str().unwrap_or("?").to_owned(),
        None => "missing".to_owned(),
    }
}

fn ok(answer: &Value) {
    assert_eq!(status(answer), "OK", "{answer:?}");
    assert_eq!(text(answer, "verdict"), "REVIEW_REQUIRED", "{answer:?}");
}

/// Every `file:line` the answer names as a use: known references and unexplained occurrences.
fn named_sites(answer: &Value) -> Vec<String> {
    let mut sites = Vec::new();
    let mut push = |list: Option<&Value>| {
        for item in list.and_then(Value::as_array).into_iter().flatten() {
            let file = text(item, "file");
            let line = item.get("line").and_then(Value::as_u64).unwrap_or_default();
            sites.push(format!("{file}:{line}"));
        }
    };
    push(answer.get("knownReferences"));
    let occurrences = answer.get("unexplainedOccurrences");
    push(occurrences.and_then(|net| net.get("unexplainedCode")));
    push(occurrences.and_then(|net| net.get("uncertainText")));
    sites
}

fn deletion_lines(answer: &Value) -> (u64, u64) {
    let deletion = answer.get("deletion").expect("deletion span");
    (
        deletion
            .get("startLine")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        deletion
            .get("endLine")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
    )
}

fn assert_not_safe_and_names(answer: &Value, site: &str) {
    ok(answer);
    assert_ne!(safe(answer), "true", "{answer:?}");
    let sites = named_sites(answer);
    assert!(
        sites.iter().any(|named| named == site),
        "the use at {site} must be named: {sites:?} {answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Uses the graph has no edge for
// ---------------------------------------------------------------------------------------------

#[test]
fn a_call_inside_a_macro_argument_is_not_safe() {
    let root = repository(
        "macro",
        &[
            MANIFEST,
            ("src/lib.rs", "mod a;\npub use a::{run, report};\n"),
            (
                "src/a.rs",
                "fn span() -> u32 {\n    1\n}\n\npub fn run() -> String {\n    format!(\"{}\", span())\n}\n\nfn deletion_span(x: u32) -> u32 {\n    x\n}\n\npub fn report() -> String {\n    json!({\"deletion\": deletion_span(2)}).to_string()\n}\n",
            ),
        ],
    );
    // The engine may or may not draw an edge into a macro argument; either way the call site is
    // named and the verdict is not `true`.
    let answer = readiness(&root, "span");
    assert_not_safe_and_names(&answer, "src/a.rs:6");
    let answer = readiness(&root, "deletion_span");
    assert_not_safe_and_names(&answer, "src/a.rs:14");
}

#[test]
fn a_constant_used_only_through_a_format_capture_is_unproven() {
    let root = repository(
        "capture",
        &[
            MANIFEST,
            ("src/lib.rs", "mod a;\npub use a::say;\n"),
            (
                "src/a.rs",
                "const MAX_PATTERN_BYTES: usize = 3;\n\npub fn say(pattern: &str) -> String {\n    if pattern.len() > 1_000 {\n        return format!(\"over {MAX_PATTERN_BYTES}\");\n    }\n    String::new()\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "MAX_PATTERN_BYTES");
    assert_not_safe_and_names(&answer, "src/a.rs:5");
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
}

#[test]
fn a_javascript_function_passed_as_a_callback_is_not_safe() {
    let root = repository(
        "callback",
        &[
            PACKAGE,
            (
                "src/summary.mjs",
                "function isGraded(run) {\n  return Boolean(run.grade)\n}\n\nexport function graded(runs) {\n  return runs.filter(isGraded)\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "isGraded");
    assert_not_safe_and_names(&answer, "src/summary.mjs:6");
}

#[test]
fn a_python_name_looked_up_with_getattr_in_another_file_is_unproven() {
    let root = repository(
        "getattr",
        &[
            (
                "src/core.py",
                "def _normalize(selector):\n    return selector.strip().lower()\n",
            ),
            (
                "src/caller.py",
                "import src.core as core_module\n\n\ndef normalize(value):\n    return getattr(core_module, \"_normalize\")(value)\n",
            ),
        ],
    );
    let answer = readiness(&root, "_normalize");
    assert_not_safe_and_names(&answer, "src/caller.py:5");
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
}

#[test]
fn a_method_is_not_used_by_its_own_type_and_its_call_sites_are_named() {
    let root = repository(
        "method",
        &[
            MANIFEST,
            (
                "src/lib.rs",
                "mod source;\npub use source::{Source, use_it};\n",
            ),
            (
                "src/source.rs",
                "pub struct Source {\n    tokens: Vec<u32>,\n}\n\nimpl Source {\n    fn token_total(&self) -> usize {\n        self.tokens.len()\n    }\n\n    pub fn code(&self) -> u32 {\n        1\n    }\n}\n\npub fn use_it(source: &Source) -> u32 {\n    source.code() + 1\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "token_total");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
    assert!(
        !text(&answer, "reason").contains("known reference"),
        "the owning type is not a use: {answer:?}"
    );
    let answer = readiness(&root, "code");
    assert_not_safe_and_names(&answer, "src/source.rs:16");
    let references = answer
        .get("knownReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        references
            .iter()
            .all(|reference| text(reference, "relation") != "method"),
        "a method edge is structure, not a use: {answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// False alarms
// ---------------------------------------------------------------------------------------------

#[test]
fn risk_patterns_inside_string_literals_are_not_dynamic_loading() {
    let root = repository(
        "patterns",
        &[
            MANIFEST,
            ("src/lib.rs", "mod evidence;\npub use evidence::patterns;\n"),
            (
                "src/evidence.rs",
                "const PATTERNS: [&str; 3] = [\"require(\", \"getattr(\", \"import(\"];\n\npub fn patterns() -> usize {\n    PATTERNS.len()\n}\n\nfn dead_helper() -> u32 {\n    0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn graph_edges_are_the_exact_reference_check() {\n        assert_eq!(super::patterns(), 3);\n    }\n}\n",
            ),
        ],
    );
    for symbol in ["dead_helper", "graph_edges_are_the_exact_reference_check"] {
        let answer = readiness(&root, symbol);
        ok(&answer);
        let reason = text(&answer, "reason");
        assert!(
            !reason.contains("DYNAMIC_LOADING") && !reason.contains("REFLECTION"),
            "{symbol}: {answer:?}"
        );
        let signals = answer
            .get("unknownDynamicUsages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            signals
                .iter()
                .all(|signal| text(signal, "status") != "PRESENT"),
            "{symbol}: a pattern inside a string literal is not code: {answer:?}"
        );
    }
    assert_eq!(safe(&readiness(&root, "dead_helper")), "true");
}

#[test]
fn an_exported_symbol_without_references_is_unproven_not_false() {
    let root = repository(
        "exported",
        &[
            PACKAGE,
            (
                "src/caller.ts",
                "export function describe(value: string): string {\n  return value\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "describe");
    ok(&answer);
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
}

#[test]
fn an_ambiguous_bare_name_lists_its_candidates() {
    let root = repository(
        "ambiguous",
        &[
            MANIFEST,
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", "fn drop_nested() {}\n"),
            ("src/b.rs", "fn drop_nested() {}\n"),
        ],
    );
    let answer = readiness(&root, "drop_nested");
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    let candidates = answer
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(candidates.len(), 2, "{answer:?}");
    assert!(
        answer
            .get("candidateCount")
            .and_then(Value::as_u64)
            .is_some_and(|count| count > 1),
        "{answer:?}"
    );
    assert!(
        text(&answer, "reason").contains("more than one"),
        "the reason must not claim the name is absent: {answer:?}"
    );
    let first = candidates[0].as_str().expect("candidate id");
    assert_eq!(status(&readiness(&root, first)), "OK");
}

// ---------------------------------------------------------------------------------------------
// Bindings nothing calls by name
// ---------------------------------------------------------------------------------------------

#[test]
fn the_main_of_a_binary_target_is_not_safe() {
    let root = repository(
        "binary",
        &[
            MANIFEST,
            ("src/lib.rs", "pub fn lib() {}\n"),
            (
                "src/bin/probe.rs",
                "fn main() { println!(\"{}\", banner()); }\nfn banner() -> &'static str { \"probe\" }\n",
            ),
        ],
    );
    let answer = readiness(&root, "src/bin/probe.rs#main");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    assert!(
        text(&answer, "reason").contains("entry point"),
        "{answer:?}"
    );
    let answer = readiness(&root, "banner");
    assert_not_safe_and_names(&answer, "src/bin/probe.rs:1");
}

#[test]
fn a_rust_test_is_bound_and_its_span_takes_the_attribute_and_docs() {
    let source = "fn keep() {}\n\n/// Docs.\n#[test]\nfn told_apart() {\n    assert!(true);\n}\n\nfn after() {}\n";
    let crlf = source.replace('\n', "\r\n");
    for (name, source) in [("test-lf", source.to_owned()), ("test-crlf", crlf)] {
        let root = repository(
            name,
            &[
                MANIFEST,
                ("src/lib.rs", "mod checks;\n"),
                ("src/checks.rs", &source),
            ],
        );
        let answer = readiness(&root, "told_apart");
        ok(&answer);
        assert_eq!(safe(&answer), "false", "{name}: {answer:?}");
        assert!(text(&answer, "reason").contains("#[test]"), "{answer:?}");
        let (start, end) = deletion_lines(&answer);
        assert_eq!(
            start, 3,
            "{name}: the doc comment is removed too: {answer:?}"
        );
        assert!(
            (7..=8).contains(&end),
            "{name}: the closing brace: {answer:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Dispatch: called, but never by name
// ---------------------------------------------------------------------------------------------

#[test]
fn a_method_of_a_trait_impl_is_not_safe() {
    let root = repository(
        "trait-impl",
        &[
            MANIFEST,
            ("src/lib.rs", "mod guard;\npub use guard::Guard;\n"),
            (
                "src/guard.rs",
                "pub struct Guard;\n\nimpl Drop for Guard {\n    fn drop(&mut self) {\n        cleanup_files();\n    }\n}\n\nfn cleanup_files() {}\n",
            ),
        ],
    );
    let answer = readiness(&root, "drop");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    assert!(text(&answer, "reason").contains("Drop"), "{answer:?}");
}

#[test]
fn a_python_special_method_is_not_safe_and_a_subclass_member_is_unproven() {
    let root = repository(
        "special",
        &[(
            "src/model.py",
            "class Model(Base):\n    def __str__(self):\n        return \"m\"\n\n    def on_saved(self):\n        return 1\n",
        )],
    );
    let answer = readiness(&root, "__str__");
    ok(&answer);
    assert_eq!(safe(&answer), "false", "{answer:?}");
    let answer = readiness(&root, "on_saved");
    ok(&answer);
    assert_eq!(safe(&answer), "UNPROVEN", "{answer:?}");
    assert!(
        text(&answer, "reason").contains("Model(Base)"),
        "{answer:?}"
    );
}

#[test]
fn a_framework_hook_of_a_javascript_subclass_is_unproven() {
    let root = repository(
        "subclass",
        &[
            PACKAGE,
            (
                "src/view.mjs",
                "import { Component } from './base.mjs'\n\nexport class View extends Component {\n  componentDidMount() {\n    return 1\n  }\n}\n",
            ),
            ("src/base.mjs", "export class Component {}\n"),
        ],
    );
    let answer = readiness(&root, "componentDidMount");
    ok(&answer);
    assert_ne!(safe(&answer), "true", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// What the verdict and the span are measured against
// ---------------------------------------------------------------------------------------------

#[test]
fn a_recursive_call_inside_the_body_is_not_a_use() {
    let root = repository(
        "recursive",
        &[
            MANIFEST,
            ("src/lib.rs", "mod math;\n"),
            (
                "src/math.rs",
                "fn fact(n: u64) -> u64 {\n    if n == 0 { 1 } else { n * fact(n - 1) }\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "fact");
    ok(&answer);
    assert_eq!(safe(&answer), "true", "{answer:?}");
}

#[test]
fn the_span_belongs_to_the_selected_one_of_two_same_named_declarations() {
    let source = "pub struct A;\npub struct B;\n\nimpl A {\n    fn build() -> Self {\n        A\n    }\n}\n\nimpl B {\n    fn build() -> Self {\n        B\n    }\n}\n";
    let root = repository(
        "same-name",
        &[
            MANIFEST,
            ("src/lib.rs", "mod two;\n"),
            ("src/two.rs", source),
        ],
    );
    let answer = readiness(&root, "src/two.rs#build@11");
    if status(&answer) == "NOT_FOUND" {
        // The graph labels methods by owner; select the second one by its id.
        let id = answer
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| {
                candidates
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|id| id.contains("@11"))
                    .map(str::to_owned)
            })
            .expect("a candidate on line 11");
        let answer = readiness(&root, &id);
        ok(&answer);
        assert_eq!(deletion_lines(&answer).0, 11, "{answer:?}");
        return;
    }
    ok(&answer);
    let (start, end) = deletion_lines(&answer);
    assert_eq!(start, 11, "{answer:?}");
    assert!((13..=14).contains(&end), "{answer:?}");
}

#[test]
fn deleting_the_only_method_of_a_python_class_says_what_keeps_the_class_valid() {
    let root = repository(
        "only-method",
        &[(
            "src/only.py",
            "class Holder:\n    def gone(self):\n        return 1\n\n\nVALUE = 1\n",
        )],
    );
    let answer = readiness(&root, "gone");
    ok(&answer);
    let deletion = answer.get("deletion").expect("deletion");
    assert_eq!(
        deletion.get("replacement").and_then(Value::as_str),
        Some("    pass"),
        "{answer:?}"
    );
}

#[test]
fn a_python_span_takes_the_whole_body() {
    let root = repository(
        "python-span",
        &[(
            "src/shadow.py",
            "def keep():\n    return 0\n\n\n@cache\ndef resolve_target(x):\n    y = x + 1\n    return y\n\n\ndef after():\n    return 2\n",
        )],
    );
    let answer = readiness(&root, "resolve_target");
    ok(&answer);
    let (start, end) = deletion_lines(&answer);
    assert_eq!(start, 5, "the decorator is removed too: {answer:?}");
    assert!(end >= 8, "the whole body is removed: {answer:?}");
    assert_eq!(
        answer
            .get("deletion")
            .and_then(|deletion| deletion.get("includesAttachedTrivia"))
            .and_then(Value::as_bool),
        Some(true),
        "{answer:?}"
    );
}
