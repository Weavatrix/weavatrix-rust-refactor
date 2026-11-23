//! `remove_duplicates` against the repositories that broke it.
//!
//! Each case is a copy the planner used to delete although something still needed it â€” a call
//! inside a macro, a callback, an `export { x }` clause, a static initializer, a `#[test]`
//! attribute, a `#[cfg]` twin â€” or a deletion that left its attributes, docs or blank lines
//! behind. A plan is applied through the real write path and, for Rust, the result is compiled.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-dupes-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    if !root.join("Cargo.toml").exists() {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    fs::write(
        root.join("package.json"),
        "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
    )
    .expect("package");
    root
}

fn status_of(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn plan(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "remove_duplicates", arguments)
        .expect("tool")
}

fn rows(answer: &Value, key: &str) -> Vec<(String, u64, String, String)> {
    answer
        .get(key)
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let text = |field: &str| {
                        row.get(field)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned()
                    };
                    (
                        text("file"),
                        row.get("line").and_then(Value::as_u64).unwrap_or_default(),
                        text("symbol"),
                        text("reason"),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn deleted(answer: &Value) -> Vec<(String, u64, String, String)> {
    rows(answer, "deleted")
}

fn kept(answer: &Value) -> Vec<(String, u64, String, String)> {
    rows(answer, "kept")
}

fn deletes(answer: &Value, file: &str, symbol: &str) -> bool {
    deleted(answer)
        .iter()
        .any(|(path, _, name, _)| path == file && name == symbol)
}

fn kept_reason(answer: &Value, file: &str, symbol: &str) -> String {
    kept(answer)
        .into_iter()
        .find(|(path, _, name, _)| path == file && name == symbol)
        .map_or_else(
            || panic!("{file} {symbol} is not reported as kept: {answer:?}"),
            |(_, _, _, reason)| reason,
        )
}

/// Previews and applies the planner's own plan through the write path.
fn apply(root: &Path, answer: &Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state: &RepositoryState = engine.state();
    let session = RefactorSession::new(true);
    let plan = answer.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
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
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).expect("file")
}

fn check_compiles(root: &Path) {
    let output = std::process::Command::new("cargo")
        .args([
            "check",
            "--offline",
            "--quiet",
            "--all-targets",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo check");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn node_id(root: &Path, kind: &NodeKind, file: &str, label: &str) -> String {
    let engine = Weavatrix::open(root).expect("repository opens");
    engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind == *kind
                && node.label.trim_end_matches("()") == label
                && node.span.as_ref().is_some_and(|span| span.file == file)
        })
        .map_or_else(
            || panic!("missing {kind:?} {label} in {file}"),
            |node| node.id.as_str().to_owned(),
        )
}

#[test]
fn a_copy_called_only_inside_a_macro_is_kept() {
    let root = repository(
        "macro",
        &[
            ("src/lib.rs", "mod one;\nmod two;\n"),
            (
                "src/one.rs",
                "fn label(n: u32) -> String {\n    format!(\"n={n}\")\n}\n\nfn vecv(n: u32) -> u32 {\n    n + 10\n}\n\nfn printv(n: u32) -> u32 {\n    n + 20\n}\n\npub(crate) fn run_one() -> usize {\n    label(1).len() + vecv(1) as usize + printv(1) as usize\n}\n",
            ),
            (
                "src/two.rs",
                "fn label(n: u32) -> String {\n    format!(\"n={n}\")\n}\n\nfn vecv(n: u32) -> u32 {\n    n + 10\n}\n\nfn printv(n: u32) -> u32 {\n    n + 20\n}\n\npub(crate) fn run_two() -> usize {\n    assert!(label(2).len() > 1);\n    let v = vec![vecv(2)];\n    println!(\"{}\", printv(2));\n    v.len()\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    for symbol in ["label", "vecv", "printv"] {
        assert!(!deletes(&answer, "src/two.rs", symbol), "{answer:?}");
        kept_reason(&answer, "src/two.rs", symbol);
    }
    if status_of(&answer) == "PLANNED" {
        apply(&root, &answer);
    }
    check_compiles(&root);
}

#[test]
fn integration_test_helpers_used_inside_assert_macros_are_kept() {
    let helper = "fn status(value: u32) -> u32 {\n    value + 1\n}\n";
    let first = format!("{helper}\n#[test]\nfn first() {{\n    assert_eq!(status(1), 2);\n}}\n");
    let second = format!("{helper}\n#[test]\nfn second() {{\n    assert_eq!(status(2), 3);\n}}\n");
    let root = repository(
        "itests",
        &[
            ("src/lib.rs", "pub fn lib() {}\n"),
            ("tests/first.rs", &first),
            ("tests/second.rs", &second),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(deleted(&answer).is_empty(), "{answer:?}");
    assert_eq!(status_of(&answer), "NO_EDITS", "{answer:?}");
    check_compiles(&root);
}

#[test]
fn attached_attributes_docs_and_decorators_leave_with_the_copy() {
    let root = repository(
        "attached",
        &[
            ("src/lib.rs", "mod side_d;\nmod side_e;\n"),
            (
                "src/side_d.rs",
                "#[inline]\nfn attr_twice(x: u32) -> u32 {\n    x * 2\n}\n\n/// Doubles x.\nfn doc_twice(x: u32) -> u32 {\n    x * 2\n}\n\npub(crate) fn keep_me() -> u32 {\n    3\n}\n",
            ),
            (
                "src/side_e.rs",
                "#[inline]\nfn attr_twice(x: u32) -> u32 {\n    x * 2\n}\n\n/// Doubles x.\nfn doc_twice(x: u32) -> u32 {\n    x * 2\n}\n\npub(crate) fn run_e() -> u32 {\n    attr_twice(1) + doc_twice(2)\n}\n",
            ),
            (
                "scripts/side_d.py",
                "import functools\n\n\n@functools.lru_cache(maxsize=None)\ndef _cached(x):\n    return x * 2\n\n\ndef run_d():\n    return _cached(2)\n",
            ),
            (
                "scripts/side_e.py",
                "import functools\n\n\n@functools.lru_cache(maxsize=None)\ndef _cached(x):\n    return x * 2\n\n\ndef _tail():\n    return 5\n\n\ndef run_e():\n    return [_tail(), hasattr(_tail, \"cache_info\")]\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(
        deletes(&answer, "src/side_d.rs", "attr_twice"),
        "{answer:?}"
    );
    assert!(deletes(&answer, "src/side_d.rs", "doc_twice"), "{answer:?}");
    assert!(
        deletes(&answer, "scripts/side_e.py", "_cached"),
        "{answer:?}"
    );
    apply(&root, &answer);
    let side_d = read(&root, "src/side_d.rs");
    assert_eq!(
        side_d, "pub(crate) fn keep_me() -> u32 {\n    3\n}\n",
        "{side_d}"
    );
    let side_e = read(&root, "scripts/side_e.py");
    assert!(!side_e.contains("lru_cache"), "{side_e}");
    assert!(side_e.contains("\n\n\ndef _tail():"), "{side_e}");
    assert!(!side_e.contains("\n\n\n\n"), "{side_e}");
    check_compiles(&root);
}

#[test]
fn cfg_gated_twins_are_not_duplicates() {
    let root = repository(
        "cfg",
        &[
            ("src/lib.rs", "mod gate;\n"),
            (
                "src/gate.rs",
                "#[cfg(windows)]\nfn sep() -> char {\n    '/'\n}\n\n#[cfg(not(windows))]\nfn sep() -> char {\n    '/'\n}\n\npub(crate) struct P;\n\npub(crate) fn use_gate() -> (char, P) {\n    (sep(), P)\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert_eq!(status_of(&answer), "NO_EDITS", "{answer:?}");
    assert!(deleted(&answer).is_empty(), "{answer:?}");
    let twins = kept(&answer)
        .into_iter()
        .filter(|(_, _, name, _)| name == "sep")
        .collect::<Vec<_>>();
    assert_eq!(twins.len(), 2, "{answer:?}");
    for (_, _, _, reason) in twins {
        assert!(reason.contains("attribute"), "{reason}");
    }
    check_compiles(&root);
}

#[test]
fn test_functions_are_never_removed() {
    let tests = "\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn doubles() {\n        assert_eq!(dbl(2), 4);\n    }\n}\n";
    let side_d = format!(
        "fn dbl(x: u32) -> u32 {{\n    x * 2\n}}\n\npub(crate) fn run_d() -> u32 {{\n    dbl(1)\n}}\n{tests}"
    );
    let side_e = format!(
        "fn dbl(x: u32) -> u32 {{\n    x + x\n}}\n\npub(crate) fn run_e() -> u32 {{\n    dbl(1)\n}}\n{tests}"
    );
    let root = repository(
        "tests-attr",
        &[
            ("src/lib.rs", "mod side_d;\nmod side_e;\n"),
            ("src/side_d.rs", &side_d),
            ("src/side_e.rs", &side_e),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(
        !deleted(&answer)
            .iter()
            .any(|(_, _, name, _)| name == "doubles"),
        "{answer:?}"
    );
    let reason = kept_reason(&answer, "src/side_e.rs", "doubles");
    assert!(reason.contains("#[test]"), "{reason}");
}

#[test]
fn entry_points_are_never_removed() {
    let main = "fn main() {\n    println!(\"hello\");\n}\n";
    let root = repository(
        "entry",
        &[
            ("src/lib.rs", "pub fn lib() {}\n"),
            ("src/bin/one.rs", main),
            ("src/bin/two.rs", main),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(deleted(&answer).is_empty(), "{answer:?}");
    let reason = kept_reason(&answer, "src/bin/two.rs", "main");
    assert!(reason.contains("entry point"), "{reason}");
}

#[test]
fn a_js_function_passed_as_a_callback_is_kept() {
    let root = repository(
        "js-callback",
        &[
            (
                "scripts/side_a.mjs",
                "function fmt(x) {\n    return `<${x}>`\n}\n\nexport function runA() {\n    return fmt(2)\n}\n",
            ),
            (
                "scripts/side_b.mjs",
                "function fmt(x) {\n    return `<${x}>`\n}\n\nexport function runB() {\n    return [1, 2].map(fmt).join(',')\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(!deletes(&answer, "scripts/side_b.mjs", "fmt"), "{answer:?}");
    kept_reason(&answer, "scripts/side_b.mjs", "fmt");
}

#[test]
fn a_js_function_exported_through_a_clause_is_kept() {
    let root = repository(
        "js-export",
        &[
            (
                "scripts/side_f.mjs",
                "function helper(x) {\n    return x * 3\n}\n\nexport { helper }\n",
            ),
            (
                "scripts/side_g.mjs",
                "function helper(x) {\n    return x * 3\n}\n\nexport function runG() {\n    return helper(1)\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(
        !deletes(&answer, "scripts/side_f.mjs", "helper"),
        "{answer:?}"
    );
    assert!(
        !deletes(&answer, "scripts/side_g.mjs", "helper"),
        "{answer:?}"
    );
}

#[test]
fn a_fn_referenced_from_a_static_initializer_is_kept() {
    let root = repository(
        "static-init",
        &[
            ("src/lib.rs", "mod side_x;\nmod side_y;\n"),
            (
                "src/side_x.rs",
                "fn hook(x: u32) -> u32 {\n    x + 5\n}\n\npub(crate) fn use_x() -> u32 {\n    hook(1)\n}\n",
            ),
            (
                "src/side_y.rs",
                "fn hook(x: u32) -> u32 {\n    x + 5\n}\n\npub(crate) static HOOK: fn(u32) -> u32 = hook;\n\npub(crate) fn use_y() -> u32 {\n    HOOK(1)\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(!deletes(&answer, "src/side_y.rs", "hook"), "{answer:?}");
    if status_of(&answer) == "PLANNED" {
        apply(&root, &answer);
    }
    check_compiles(&root);
}

#[test]
fn a_python_function_passed_as_a_key_is_kept() {
    let root = repository(
        "py-key",
        &[
            (
                "scripts/side_d.py",
                "def _rkey(x):\n    return -x\n\n\ndef run_d():\n    return _rkey(1)\n",
            ),
            (
                "scripts/side_e.py",
                "def _rkey(x):\n    return -x\n\n\ndef run_e():\n    return sorted([1, 3, 2], key=_rkey)\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(
        !deletes(&answer, "scripts/side_e.py", "_rkey"),
        "{answer:?}"
    );
}

#[test]
fn a_path_qualified_call_keeps_the_copy_it_names() {
    let root = repository(
        "qualified",
        &[
            ("src/lib.rs", "mod side_f;\nmod side_g;\n"),
            (
                "src/side_f.rs",
                "pub(crate) fn util() -> u32 {\n    9\n}\n\npub(crate) fn run_f() -> u32 {\n    util() + crate::side_g::util()\n}\n",
            ),
            ("src/side_g.rs", "pub(crate) fn util() -> u32 {\n    9\n}\n"),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(!deletes(&answer, "src/side_g.rs", "util"), "{answer:?}");
    assert!(!deletes(&answer, "src/side_f.rs", "util"), "{answer:?}");
    check_compiles(&root);
}

#[test]
fn a_use_path_through_the_kept_copys_module_lets_the_unused_copy_go() {
    let copy = "pub(crate) fn imp() -> u32 {\n    9\n}\n";
    let root = repository(
        "use-path",
        &[
            ("src/lib.rs", "mod side_x;\nmod side_y;\nmod side_z;\n"),
            ("src/side_x.rs", copy),
            ("src/side_y.rs", copy),
            (
                "src/side_z.rs",
                "use crate::side_y::imp;\n\npub(crate) fn run() -> u32 {\n    imp() + 1\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(deletes(&answer, "src/side_x.rs", "imp"), "{answer:?}");
    assert!(!deletes(&answer, "src/side_y.rs", "imp"), "{answer:?}");
    apply(&root, &answer);
    assert_eq!(read(&root, "src/side_x.rs"), "");
    check_compiles(&root);
}

#[test]
fn a_child_module_glob_keeps_its_parents_copy() {
    let copy = "fn util() -> u32 {\n    9\n}\n";
    let root = repository(
        "child-glob",
        &[
            ("src/lib.rs", "mod side_a;\nmod side_g;\n"),
            (
                "src/side_a.rs",
                &format!("{copy}\npub(crate) fn run_a() -> u32 {{\n    util()\n}}\n"),
            ),
            (
                "src/side_g.rs",
                &format!("{copy}\n#[cfg(test)]\nmod tests;\n"),
            ),
            (
                "src/side_g/tests.rs",
                "use super::*;\n\n#[test]\nfn reads() {\n    let value = util();\n    assert_eq!(value, 9);\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(!deletes(&answer, "src/side_g.rs", "util"), "{answer:?}");
    check_compiles(&root);
}

#[test]
fn a_name_in_a_string_elsewhere_keeps_the_copy() {
    let root = repository(
        "py-string",
        &[
            (
                "scripts/side_a.py",
                "def _helper(x):\n    return x * 2\n\n\ndef run_a():\n    return _helper(2)\n",
            ),
            ("scripts/side_b.py", "def _helper(x):\n    return x * 2\n"),
            (
                "scripts/loader.py",
                "import side_b\n\n\ndef load():\n    return getattr(side_b, \"_helper\")\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(
        !deletes(&answer, "scripts/side_b.py", "_helper"),
        "{answer:?}"
    );
}

#[test]
fn same_scope_duplicates_lose_one_copy() {
    let root = repository(
        "same-scope",
        &[
            ("src/lib.rs", "mod twin;\n"),
            (
                "src/twin.rs",
                "pub(crate) struct R;\n\nimpl R {\n    fn twin(&self) -> u32 {\n        7\n    }\n\n    fn twin(&self) -> u32 {\n        7\n    }\n\n    pub(crate) fn go(&self) -> u32 {\n        self.twin()\n    }\n}\n",
            ),
            (
                "scripts/twin.mjs",
                "class Box {\n    size() {\n        return 4\n    }\n\n    size() {\n        return 4\n    }\n}\n\nexport function run() {\n    return new Box().size()\n}\n",
            ),
            (
                "scripts/twin.py",
                "class Box:\n    def size(self):\n        return 4\n\n    def size(self):\n        return 4\n\n\ndef run():\n    return Box().size()\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert_eq!(status_of(&answer), "PLANNED", "{answer:?}");
    let removed = deleted(&answer);
    for (file, line) in [
        ("src/twin.rs", 8),
        ("scripts/twin.mjs", 6),
        ("scripts/twin.py", 5),
    ] {
        assert!(
            removed
                .iter()
                .any(|(path, at, _, _)| path == file && *at == line),
            "{file}:{line} {answer:?}"
        );
    }
    assert_eq!(removed.len(), 3, "{answer:?}");
    apply(&root, &answer);
    assert_eq!(
        read(&root, "src/twin.rs"),
        "pub(crate) struct R;\n\nimpl R {\n    fn twin(&self) -> u32 {\n        7\n    }\n\n    pub(crate) fn go(&self) -> u32 {\n        self.twin()\n    }\n}\n"
    );
    assert_eq!(
        read(&root, "scripts/twin.mjs"),
        "class Box {\n    size() {\n        return 4\n    }\n}\n\nexport function run() {\n    return new Box().size()\n}\n"
    );
    assert_eq!(
        read(&root, "scripts/twin.py"),
        "class Box:\n    def size(self):\n        return 4\n\n\ndef run():\n    return Box().size()\n"
    );
    check_compiles(&root);
}

#[test]
fn methods_on_different_types_are_not_interchangeable() {
    let root = repository(
        "trait-impls",
        &[
            ("src/lib.rs", "mod side_a;\nmod side_b;\n"),
            (
                "src/side_a.rs",
                "pub(crate) struct A;\n\nimpl Iterator for A {\n    type Item = u32;\n\n    fn next(&mut self) -> Option<u32> {\n        None\n    }\n}\n\npub(crate) fn count_a() -> usize {\n    A.count()\n}\n",
            ),
            (
                "src/side_b.rs",
                "pub(crate) struct B;\n\nimpl Iterator for B {\n    type Item = u32;\n\n    fn next(&mut self) -> Option<u32> {\n        None\n    }\n}\n\npub(crate) fn count_b() -> usize {\n    B.count()\n}\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(deleted(&answer).is_empty(), "{answer:?}");
    check_compiles(&root);
}

#[test]
fn a_scoped_call_reports_only_its_own_family() {
    let root = repository(
        "scoped",
        &[
            ("src/lib.rs", "mod side_a;\nmod side_b;\n"),
            (
                "src/side_a.rs",
                "fn twice(x: u32) -> u32 {\n    x * 2\n}\n\nfn inc(x: u32) -> u32 {\n    x + 1\n}\n\npub(crate) fn run_a() -> u32 {\n    twice(1) + inc(1)\n}\n",
            ),
            (
                "src/side_b.rs",
                "fn twice(x: u32) -> u32 {\n    x * 2\n}\n\nfn inc(x: u32) -> u32 {\n    x + 1\n}\n\npub(crate) fn run_b() -> u32 {\n    3\n}\n",
            ),
        ],
    );
    let id = node_id(&root, &NodeKind::Function, "src/side_a.rs", "twice");
    let answer = plan(&root, &json!({"symbol": id}));
    assert_eq!(status_of(&answer), "PLANNED", "{answer:?}");
    let removed = deleted(&answer);
    assert_eq!(removed.len(), 1, "{answer:?}");
    assert_eq!(removed[0].2, "twice", "{answer:?}");
    for (_, _, name, _) in kept(&answer) {
        assert_eq!(name, "twice", "{answer:?}");
    }
}

#[test]
fn a_deletion_leaves_no_blank_line_residue() {
    let root = repository(
        "residue",
        &[
            ("src/lib.rs", "mod side_a;\nmod side_b;\n"),
            (
                "src/side_a.rs",
                "fn dup() -> u32 {\n    1\n}\n\npub(crate) fn run_a() -> u32 {\n    dup()\n}\n",
            ),
            (
                "src/side_b.rs",
                "pub(crate) fn before() -> u32 {\n    0\n}\n\nfn dup() -> u32 {\n    1\n}\n\npub(crate) fn after() -> u32 {\n    2\n}\n",
            ),
            (
                "scripts/side_a.py",
                "def _dup():\n    return 1\n\n\ndef run_a():\n    return _dup()\n",
            ),
            (
                "scripts/side_b.py",
                "def before():\n    return 0\n\n\ndef _dup():\n    return 1\n\n\ndef after():\n    return 2\n",
            ),
        ],
    );
    let answer = plan(&root, &json!({}));
    assert!(deletes(&answer, "src/side_b.rs", "dup"), "{answer:?}");
    assert!(deletes(&answer, "scripts/side_b.py", "_dup"), "{answer:?}");
    apply(&root, &answer);
    assert_eq!(
        read(&root, "src/side_b.rs"),
        "pub(crate) fn before() -> u32 {\n    0\n}\n\npub(crate) fn after() -> u32 {\n    2\n}\n"
    );
    assert_eq!(
        read(&root, "scripts/side_b.py"),
        "def before():\n    return 0\n\n\ndef after():\n    return 2\n"
    );
    check_compiles(&root);
}
