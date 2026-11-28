//! Adversarial checks for `remove_duplicates`, written independently of the fix.
//!
//! Every case re-creates one of the evaluation's gaps with a fixture of its own (other macros,
//! other callback shapes, CRLF, same-line attributes, multi-line decorators, Go, `CommonJS`) and
//! runs the result: Rust through `cargo check`, and — where the interpreter is installed —
//! JavaScript through `node`, Python through `python -I`, Go through `go build`. A plan is always
//! applied through the real write path before it is judged.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-dupadv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    if !root.join("Cargo.toml").exists() {
        fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    }
    if !root.join("package.json").exists() {
        fs::write(root.join("package.json"), "{\"type\":\"module\"}\n").expect("package");
    }
    root
}

fn status_of(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn call(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "remove_duplicates", arguments)
        .expect("tool")
}

fn plan(root: &Path) -> Value {
    call(root, &json!({}))
}

fn rows(answer: &Value, key: &str) -> Vec<(String, String, String)> {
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
                    (text("file"), text("symbol"), text("reason"))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn deletes(answer: &Value, file: &str, symbol: &str) -> bool {
    rows(answer, "deleted")
        .iter()
        .any(|(path, name, _)| path == file && name == symbol)
}

fn kept_reason(answer: &Value, file: &str, symbol: &str) -> Option<String> {
    rows(answer, "kept")
        .into_iter()
        .find(|(path, name, _)| path == file && name == symbol)
        .map(|(_, _, reason)| reason)
}

fn apply(root: &Path, answer: &Value) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let session = RefactorSession::new(true);
    let plan = answer.get("plan").expect("plan").clone();
    let preview = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan.clone()}),
        )
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
}

/// Applies whatever the planner planned and returns its answer.
fn plan_and_apply(root: &Path) -> Value {
    let answer = plan(root);
    if status_of(&answer) == "PLANNED" {
        apply(root, &answer);
    }
    answer
}

fn run(root: &Path, dir: &str, program: &str, args: &[&str]) -> Result<String, String> {
    let mut command = std::process::Command::new(program);
    command.args(args).current_dir(root.join(dir));
    if program == "cargo" {
        command.env("CARGO_TARGET_DIR", root.join("target"));
    }
    let output = command.output().expect("tool runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() {
        Ok(text.replace("\r\n", "\n"))
    } else {
        Err(text)
    }
}

fn cargo_check(root: &Path) -> Result<String, String> {
    run(
        root,
        ".",
        "cargo",
        &["check", "--offline", "--quiet", "--all-targets"],
    )
}

/// The first of `names` that runs here, or `None`: a runtime check is skipped on a machine
/// without that interpreter, while the planner's verdicts are still asserted.
fn program(names: &[&'static str], probe: &str) -> Option<&'static str> {
    names.iter().copied().find(|name| {
        std::process::Command::new(name)
            .arg(probe)
            .output()
            .is_ok_and(|output| output.status.success())
    })
}

fn python(root: &Path, dir: &str, code: &str) -> Option<Result<String, String>> {
    let python = program(&["python3", "python"], "--version")?;
    let code = format!("import sys; sys.path.insert(0, '.'); {code}");
    Some(run(root, dir, python, &["-I", "-c", &code]))
}

fn node(root: &Path, dir: &str, code: &str) -> Option<Result<String, String>> {
    let node = program(&["node"], "--version")?;
    Some(run(root, dir, node, &["--input-type=module", "-e", code]))
}

fn go(root: &Path, args: &[&str]) -> Option<Result<String, String>> {
    let go = program(&["go"], "version")?;
    Some(run(root, ".", go, args))
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).expect("file")
}

#[test]
fn copies_used_only_inside_any_macro_stay_and_the_build_survives() {
    let helpers = "fn in_assert(n: u32) -> u32 {\n    n + 1\n}\n\nfn in_vec(n: u32) -> u32 {\n    n + 2\n}\n\nfn in_format(n: u32) -> u32 {\n    n + 3\n}\n\nfn in_matches(n: u32) -> u32 {\n    n + 4\n}\n\nfn in_write(n: u32) -> u32 {\n    n + 5\n}\n";
    let side_a = format!(
        "{helpers}\npub(crate) fn run_a() -> u32 {{\n    in_assert(1) + in_vec(1) + in_format(1) + in_matches(1) + in_write(1)\n}}\n"
    );
    let side_b = format!(
        "use std::fmt::Write as _;\n\n{helpers}\npub(crate) fn run_b() -> usize {{\n    assert_ne!(in_assert(2), 0);\n    let v = vec![in_vec(2)];\n    let s = format!(\"{{}}\", in_format(2));\n    let m = matches!(in_matches(2), 6);\n    let mut out = String::new();\n    let _ = write!(out, \"{{}}\", in_write(2));\n    v.len() + s.len() + usize::from(m) + out.len()\n}}\n"
    );
    let test_helper = "fn status(value: u32) -> u32 {\n    value + 1\n}\n";
    let root = repository(
        "macros",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> usize {\n    side_a::run_a() as usize + side_b::run_b()\n}\n",
            ),
            ("src/side_a.rs", &side_a),
            ("src/side_b.rs", &side_b),
            (
                "tests/one.rs",
                &format!(
                    "{test_helper}\n#[test]\nfn one() {{\n    assert_eq!(status(1), 2);\n}}\n"
                ),
            ),
            (
                "tests/two.rs",
                &format!(
                    "{test_helper}\n#[test]\nfn two() {{\n    debug_assert!(status(2) == 3);\n}}\n"
                ),
            ),
        ],
    );
    cargo_check(&root).expect("compiles before");
    let answer = plan_and_apply(&root);
    for symbol in ["in_assert", "in_vec", "in_format", "in_matches", "in_write"] {
        assert!(!deletes(&answer, "src/side_b.rs", symbol), "{answer:?}");
    }
    assert!(!deletes(&answer, "tests/two.rs", "status"), "{answer:?}");
    assert!(!deletes(&answer, "tests/one.rs", "status"), "{answer:?}");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn multi_line_attributes_docs_and_decorators_go_with_the_copy() {
    let rust_copy = "/// Doubles.\n///\n/// Twice.\n#[allow(\n    clippy::all,\n)]\n#[must_use]\nfn twice(x: u32) -> u32 {\n    x * 2\n}\n";
    let py_copy = "@functools.lru_cache(\n    maxsize=None,\n)\ndef _twice(x):\n    return x * 2\n";
    let root = repository(
        "attached",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_b::after()\n}\n",
            ),
            (
                "src/side_a.rs",
                &format!("{rust_copy}\npub(crate) fn run_a() -> u32 {{\n    twice(1)\n}}\n"),
            ),
            (
                "src/side_b.rs",
                &format!("{rust_copy}\npub(crate) fn after() -> u32 {{\n    2\n}}\n"),
            ),
            (
                "scripts/side_a.py",
                &format!("import functools\n\n\n{py_copy}\n\ndef run_a():\n    return _twice(2)\n"),
            ),
            (
                "scripts/side_b.py",
                &format!(
                    "import functools\n\n\n{py_copy}\n\ndef _after():\n    return 2\n\n\ndef run_b():\n    return hasattr(_after, \"cache_info\")\n"
                ),
            ),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(deletes(&answer, "src/side_b.rs", "twice"), "{answer:?}");
    assert!(
        deletes(&answer, "scripts/side_b.py", "_twice"),
        "{answer:?}"
    );
    assert_eq!(
        read(&root, "src/side_b.rs"),
        "pub(crate) fn after() -> u32 {\n    2\n}\n"
    );
    assert_eq!(
        read(&root, "scripts/side_b.py"),
        "import functools\n\n\ndef _after():\n    return 2\n\n\ndef run_b():\n    return hasattr(_after, \"cache_info\")\n"
    );
    if let Some(ran) = python(&root, "scripts", "import side_b; print(side_b.run_b())") {
        assert_eq!(ran.as_deref(), Ok("False\n"));
    }
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn crlf_files_lose_the_copy_with_its_trivia_and_nothing_else() {
    let rust_a = "#[inline]\r\n/// Doubles.\r\nfn dbl(x: u32) -> u32 {\r\n    x * 2\r\n}\r\n\r\npub(crate) fn run_a() -> u32 {\r\n    dbl(1)\r\n}\r\n";
    let rust_b = "pub(crate) fn before() -> u32 {\r\n    0\r\n}\r\n\r\n#[inline]\r\n/// Doubles.\r\nfn dbl(x: u32) -> u32 {\r\n    x * 2\r\n}\r\n\r\npub(crate) fn after() -> u32 {\r\n    2\r\n}\r\n";
    let py_a = "import functools\r\n\r\n\r\n@functools.lru_cache(maxsize=None)\r\ndef _cached(x):\r\n    return x * 2\r\n\r\n\r\ndef run_a():\r\n    return _cached(2)\r\n";
    let py_b = "import functools\r\n\r\n\r\n@functools.lru_cache(maxsize=None)\r\ndef _cached(x):\r\n    return x * 2\r\n\r\n\r\ndef _tail():\r\n    return 5\r\n\r\n\r\ndef run_b():\r\n    return [_tail(), hasattr(_tail, \"cache_info\")]\r\n";
    let root = repository(
        "crlf",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_b::before() + side_b::after()\n}\n",
            ),
            ("src/side_a.rs", rust_a),
            ("src/side_b.rs", rust_b),
            ("scripts/side_a.py", py_a),
            ("scripts/side_b.py", py_b),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(deletes(&answer, "src/side_b.rs", "dbl"), "{answer:?}");
    assert!(
        deletes(&answer, "scripts/side_b.py", "_cached"),
        "{answer:?}"
    );
    assert_eq!(
        read(&root, "src/side_b.rs"),
        "pub(crate) fn before() -> u32 {\r\n    0\r\n}\r\n\r\npub(crate) fn after() -> u32 {\r\n    2\r\n}\r\n"
    );
    assert_eq!(
        read(&root, "scripts/side_b.py"),
        "import functools\r\n\r\n\r\ndef _tail():\r\n    return 5\r\n\r\n\r\ndef run_b():\r\n    return [_tail(), hasattr(_tail, \"cache_info\")]\r\n"
    );
    if let Some(ran) = python(&root, "scripts", "import side_b; print(side_b.run_b())") {
        assert_eq!(ran.as_deref(), Ok("[5, False]\n"));
    }
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn cfg_twins_written_on_one_line_or_through_cfg_attr_are_not_duplicates() {
    let gate = "#[cfg(windows)] fn sep() -> char {\n    '/'\n}\n\n#[cfg(not(windows))] fn sep() -> char {\n    '/'\n}\n\n#[cfg_attr(windows, inline)]\nfn tag() -> u8 {\n    1\n}\n\nfn tag2() -> u8 {\n    1\n}\n\npub(crate) struct P;\n\npub(crate) fn use_gate() -> (char, P, u8) {\n    (sep(), P, tag() + tag2())\n}\n";
    let other = "#[cfg(unix)]\nmod imp {\n    pub(crate) fn sep() -> char {\n        '/'\n    }\n}\n\n#[cfg(not(unix))]\nmod imp {\n    pub(crate) fn sep() -> char {\n        '/'\n    }\n}\n\npub(crate) fn use_imp() -> char {\n    imp::sep()\n}\n";
    let root = repository(
        "cfg",
        &[
            (
                "src/lib.rs",
                "mod gate;\nmod other;\n\npub fn go() -> char {\n    let _ = gate::use_gate();\n    other::use_imp()\n}\n",
            ),
            ("src/gate.rs", gate),
            ("src/other.rs", other),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(!deletes(&answer, "src/gate.rs", "sep"), "{answer:?}");
    assert!(!deletes(&answer, "src/other.rs", "sep"), "{answer:?}");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn test_functions_and_entry_points_are_never_removed() {
    let tests = "\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    #[should_panic(expected = \"x\")]\n    fn panics() {\n        if dbl(1) > 0 {\n            panic!(\"x\");\n        }\n    }\n\n    #[test]\n    fn doubles() {\n        assert_eq!(dbl(2), 4);\n    }\n}\n";
    let root = repository(
        "bound",
        &[
            (
                "src/lib.rs",
                "mod side_d;\nmod side_e;\n\npub fn go() -> u32 {\n    side_d::run_d() + side_e::run_e()\n}\n",
            ),
            (
                "src/side_d.rs",
                &format!(
                    "fn dbl(x: u32) -> u32 {{\n    x * 2\n}}\n\npub(crate) fn run_d() -> u32 {{\n    dbl(1)\n}}\n{tests}"
                ),
            ),
            (
                "src/side_e.rs",
                &format!(
                    "fn dbl(x: u32) -> u32 {{\n    x + x\n}}\n\npub(crate) fn run_e() -> u32 {{\n    dbl(1)\n}}\n{tests}"
                ),
            ),
            ("src/bin/one.rs", "fn main() {\n    println!(\"hi\");\n}\n"),
            ("src/bin/two.rs", "fn main() {\n    println!(\"hi\");\n}\n"),
            (
                "examples/three.rs",
                "fn main() {\n    println!(\"hi\");\n}\n",
            ),
            ("scripts/a.py", "def main():\n    return 1\n"),
            ("scripts/b.py", "def main():\n    return 1\n"),
            (
                "tests/test_a.py",
                "def dbl(x):\n    return x * 2\n\n\ndef test_doubles():\n    assert dbl(2) == 4\n",
            ),
            (
                "tests/test_b.py",
                "def dbl(x):\n    return x + x\n\n\ndef test_doubles():\n    assert dbl(2) == 4\n",
            ),
        ],
    );
    let answer = plan_and_apply(&root);
    for (file, symbol) in [
        ("src/side_d.rs", "panics"),
        ("src/side_e.rs", "panics"),
        ("src/side_d.rs", "doubles"),
        ("src/side_e.rs", "doubles"),
        ("src/bin/one.rs", "main"),
        ("src/bin/two.rs", "main"),
        ("examples/three.rs", "main"),
        ("scripts/a.py", "main"),
        ("scripts/b.py", "main"),
        ("tests/test_a.py", "test_doubles"),
        ("tests/test_b.py", "test_doubles"),
    ] {
        assert!(
            !deletes(&answer, file, symbol),
            "{file} {symbol} {answer:?}"
        );
    }
    let reason = kept_reason(&answer, "src/side_e.rs", "doubles").unwrap_or_default();
    assert!(reason.contains("#[test]"), "{answer:?}");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn javascript_value_uses_and_export_shapes_keep_their_copy() {
    let copy = |name: &str| format!("function {name}(x) {{\n    return `<${{x}}>`\n}}\n");
    let caller = format!(
        "{}{}{}{}{}\nexport function runA() {{\n    return [cbMap(1), cbTimer(1), cbShort(1), cbClause(1), cbAlias(1)].join('')\n}}\n",
        copy("cbMap"),
        copy("cbTimer"),
        copy("cbShort"),
        copy("cbClause"),
        copy("cbAlias")
    );
    let root = repository(
        "js",
        &[
            ("scripts/side_a.mjs", &caller),
            (
                "scripts/side_b.mjs",
                &format!(
                    "{}{}{}\nexport function runB() {{\n    setTimeout(cbTimer, 0)\n    const table = {{ cbShort }}\n    return [1, 2].map(cbMap).join(',') + table.cbShort(3)\n}}\n",
                    copy("cbMap"),
                    copy("cbTimer"),
                    copy("cbShort")
                ),
            ),
            (
                "scripts/side_c.mjs",
                &format!(
                    "{}{}\nexport {{ cbClause, cbAlias as aliased }}\n",
                    copy("cbClause"),
                    copy("cbAlias")
                ),
            ),
            (
                "scripts/side_d.cjs",
                &format!("{}\nmodule.exports = {{ cbClause }}\n", copy("cbClause")),
            ),
        ],
    );
    let answer = plan_and_apply(&root);
    for (file, symbol) in [
        ("scripts/side_b.mjs", "cbMap"),
        ("scripts/side_b.mjs", "cbTimer"),
        ("scripts/side_b.mjs", "cbShort"),
        ("scripts/side_c.mjs", "cbClause"),
        ("scripts/side_c.mjs", "cbAlias"),
        ("scripts/side_d.cjs", "cbClause"),
    ] {
        assert!(
            !deletes(&answer, file, symbol),
            "{file} {symbol} {answer:?}"
        );
    }
    let ran = node(
        &root,
        "scripts",
        "const b = await import('./side_b.mjs'); const c = await import('./side_c.mjs'); console.log(b.runB(), c.cbClause(1), c.aliased(2))",
    );
    if let Some(ran) = ran {
        assert!(ran.is_ok(), "{answer:?}\n{ran:?}");
    }
}

#[test]
fn rust_and_python_value_uses_keep_their_copy() {
    let hook = "fn hook(x: u32) -> u32 {\n    x + 5\n}\n";
    let rkey = "def _rkey(x):\n    return -x\n";
    let root = repository(
        "values",
        &[
            (
                "src/lib.rs",
                "mod side_x;\nmod side_y;\nmod side_z;\n\npub fn go() -> u32 {\n    side_x::use_x() + side_y::use_y() + side_z::use_z()\n}\n",
            ),
            (
                "src/side_x.rs",
                &format!("{hook}\npub(crate) fn use_x() -> u32 {{\n    hook(1)\n}}\n"),
            ),
            (
                "src/side_y.rs",
                &format!(
                    "{hook}\npub(crate) const HOOKS: [fn(u32) -> u32; 1] = [hook];\n\npub(crate) fn use_y() -> u32 {{\n    HOOKS[0](1)\n}}\n"
                ),
            ),
            (
                "src/side_z.rs",
                &format!(
                    "{hook}\npub(crate) struct Hooks {{\n    pub(crate) f: fn(u32) -> u32,\n}}\n\npub(crate) static TABLE: Hooks = Hooks {{ f: hook }};\n\npub(crate) fn use_z() -> u32 {{\n    (TABLE.f)(1)\n}}\n"
                ),
            ),
            (
                "scripts/side_d.py",
                &format!("{rkey}\n\ndef run_d():\n    return _rkey(1)\n"),
            ),
            (
                "scripts/side_e.py",
                &format!("{rkey}\n\ndef run_e():\n    return sorted([1, 3, 2], key=_rkey)\n"),
            ),
            (
                "scripts/side_f.py",
                &format!(
                    "{rkey}\n\nTABLE = {{\"k\": _rkey}}\n\n\ndef run_f():\n    return list(map(TABLE[\"k\"], [1, 2]))\n"
                ),
            ),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(!deletes(&answer, "src/side_y.rs", "hook"), "{answer:?}");
    assert!(!deletes(&answer, "src/side_z.rs", "hook"), "{answer:?}");
    assert!(
        !deletes(&answer, "scripts/side_e.py", "_rkey"),
        "{answer:?}"
    );
    assert!(
        !deletes(&answer, "scripts/side_f.py", "_rkey"),
        "{answer:?}"
    );
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
    let ran = python(
        &root,
        "scripts",
        "import side_d, side_e, side_f; print(side_d.run_d(), side_e.run_e(), side_f.run_f())",
    );
    if let Some(ran) = ran {
        assert!(ran.is_ok(), "{answer:?}\n{ran:?}");
    }
}

#[test]
fn imports_of_the_other_copy_from_a_third_file_keep_it() {
    let copy = "pub(crate) fn util() -> u32 {\n    9\n}\n";
    let py = "def _helper(x):\n    return x * 2\n";
    let root = repository(
        "imports",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\nmod side_c;\nmod side_d;\nmod side_e;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_c::run_c() + side_d::run_d() + side_e::run_e()\n}\n",
            ),
            (
                "src/side_a.rs",
                &format!("{copy}\npub(crate) fn run_a() -> u32 {{\n    util()\n}}\n"),
            ),
            (
                "src/side_b.rs",
                &format!("{copy}\npub(crate) fn other() -> u32 {{\n    1\n}}\n"),
            ),
            (
                "src/side_c.rs",
                "use crate::{side_a::{run_a}, side_b::{other, util}};\n\npub(crate) fn run_c() -> u32 {\n    run_a() + util() + other()\n}\n",
            ),
            (
                "src/side_d.rs",
                "#![allow(clippy::all)]\nuse crate::side_b::{other, util};\n\npub(crate) fn run_d() -> u32 {\n    util() + other()\n}\n",
            ),
            (
                "src/side_e.rs",
                "pub(crate) fn run_e() -> u32 {\n    super::side_b::util() + crate::side_b::util()\n}\n",
            ),
            (
                "scripts/side_a.py",
                &format!("{py}\n\ndef run_a():\n    return _helper(1)\n"),
            ),
            (
                "scripts/side_b.py",
                &format!("{py}\n\ndef _other():\n    return 1\n"),
            ),
            (
                "scripts/side_c.py",
                "from side_b import (\n    _helper,\n    _other,\n)\n\n\ndef run_c():\n    return _helper(3) + _other()\n",
            ),
            (
                "scripts/side_d.py",
                "import side_b as side_a\n\n\ndef run_d():\n    return side_a._helper(3)\n",
            ),
        ],
    );
    cargo_check(&root).expect("compiles before");
    let answer = plan_and_apply(&root);
    assert!(!deletes(&answer, "src/side_b.rs", "util"), "{answer:?}");
    assert!(
        !deletes(&answer, "scripts/side_b.py", "_helper"),
        "{answer:?}"
    );
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
    let ran = python(
        &root,
        "scripts",
        "import side_c, side_d; print(side_c.run_c(), side_d.run_d())",
    );
    if let Some(ran) = ran {
        assert!(ran.is_ok(), "{answer:?}\n{ran:?}");
    }
}

#[test]
fn braces_in_literals_never_merge_two_impls_or_classes_into_one_scope() {
    let rust = "pub(crate) struct A;\npub(crate) struct B;\n\nimpl A {\n    fn twin(&self) -> u32 {\n        7\n    }\n\n    fn open(&self) -> char {\n        '{'\n    }\n}\n\nimpl B {\n    fn close(&self) -> char {\n        '}'\n    }\n\n    fn twin(&self) -> u32 {\n        7\n    }\n}\n\npub(crate) fn run() -> u32 {\n    let _ = (A.open(), B.close());\n    A.twin() + B.twin()\n}\n";
    let regex = "class A {\n    size() {\n        return 4\n    }\n\n    static open = /{/\n}\n\nclass B {\n    static close = /}/\n\n    size() {\n        return 4\n    }\n}\n\nexport function run() {\n    return new A().size() + new B().size()\n}\n";
    let template = "class A {\n    size() {\n        return 4\n    }\n\n    static open = `${'{'}`\n}\n\nclass B {\n    static close = `${'}'}`\n\n    size() {\n        return 4\n    }\n}\n\nexport function run() {\n    return new A().size() + new B().size()\n}\n";
    let python_source = "class A:\n    def size(self):\n        return 4\n\n    OPEN = \"\"\"\n    class B:\n\"\"\"\n\n\nclass B:\n    def size(self):\n        return 4\n\n\ndef run():\n    return A().size() + B().size()\n";
    let root = repository(
        "literals",
        &[
            (
                "src/lib.rs",
                "mod twin;\n\npub fn go() -> u32 {\n    twin::run()\n}\n",
            ),
            ("src/twin.rs", rust),
            ("scripts/regex.mjs", regex),
            ("scripts/template.mjs", template),
            ("scripts/twin.py", python_source),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(rows(&answer, "deleted").is_empty(), "{answer:?}");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn merge_conflict_twins_in_one_scope_lose_one_copy_and_still_run() {
    let rust = "pub(crate) struct R;\n\nimpl R {\n    /// Seven.\n    fn twin(&self) -> u32 {\n        7\n    }\n\n    /// Seven.\n    fn twin(&self) -> u32 {\n        7\n    }\n}\n\nfn helper_twice() -> u32 {\n    1\n}\n\nfn helper_twice() -> u32 {\n    1\n}\n\npub(crate) fn use_c() -> u32 {\n    helper_twice() + R.twin()\n}\n";
    let js = "class Box {\n    size() {\n        return 4\n    }\n\n    size() {\n        return 4\n    }\n}\n\nfunction pad() {\n    return 1\n}\n\nfunction pad() {\n    return 1\n}\n\nexport function run() {\n    return new Box().size() + pad()\n}\n";
    let py = "class Box:\n    def size(self):\n        return 4\n\n    def size(self):\n        return 4\n\n\ndef _pad():\n    return 1\n\n\ndef _pad():\n    return 1\n\n\ndef run():\n    return Box().size() + _pad()\n";
    let root = repository(
        "conflict",
        &[
            (
                "src/lib.rs",
                "mod twin;\n\npub fn go() -> u32 {\n    twin::use_c()\n}\n",
            ),
            ("src/twin.rs", rust),
            ("scripts/twin.mjs", js),
            ("scripts/twin.py", py),
        ],
    );
    assert!(cargo_check(&root).is_err(), "the fixture starts broken");
    let answer = plan_and_apply(&root);
    assert_eq!(rows(&answer, "deleted").len(), 6, "{answer:?}");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
    if let Some(ran) = node(
        &root,
        "scripts",
        "const m = await import('./twin.mjs'); console.log(m.run())",
    ) {
        assert_eq!(ran.as_deref(), Ok("5\n"));
    }
    if let Some(ran) = python(&root, "scripts", "import twin; print(twin.run())") {
        assert_eq!(ran.as_deref(), Ok("5\n"));
    }
    let left = read(&root, "scripts/twin.py");
    assert!(!left.contains("\n\n\n\n"), "{left}");
    assert!(
        !left
            .lines()
            .any(|line| !line.is_empty() && line.trim().is_empty()),
        "{left}"
    );
}

#[test]
fn methods_on_other_types_or_in_other_blocks_stay() {
    let rust = "pub(crate) struct R;\n\nimpl R {\n    fn twin(&self) -> u32 {\n        7\n    }\n}\n\nimpl R {\n    fn other(&self) -> u32 {\n        self.twin()\n    }\n}\n\npub(crate) struct Q;\n\nimpl Q {\n    fn twin(&self) -> u32 {\n        7\n    }\n}\n\npub(crate) fn run() -> u32 {\n    R.other() + Q.twin()\n}\n";
    let py = "class Base:\n    def size(self):\n        return 4\n\n\nclass Child(Base):\n    def size(self):\n        return 4\n\n\ndef run():\n    return Child().size()\n";
    let root = repository(
        "methods",
        &[
            (
                "src/lib.rs",
                "mod twin;\n\npub fn go() -> u32 {\n    twin::run()\n}\n",
            ),
            ("src/twin.rs", rust),
            ("scripts/twin.py", py),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(rows(&answer, "deleted").is_empty(), "{answer:?}");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn a_scoped_call_by_name_or_id_reports_only_its_family() {
    let side = "fn twice(x: u32) -> u32 {\n    x * 2\n}\n\nfn inc(x: u32) -> u32 {\n    x + 1\n}\n";
    let root = repository(
        "scoped",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> u32 {\n    side_a::run_a()\n}\n",
            ),
            (
                "src/side_a.rs",
                &format!("{side}\npub(crate) fn run_a() -> u32 {{\n    twice(1) + inc(1)\n}}\n"),
            ),
            ("src/side_b.rs", side),
        ],
    );
    let id = {
        let engine = Weavatrix::open(&root).expect("open");
        engine
            .state()
            .graph()
            .nodes()
            .iter()
            .find(|node| {
                node.kind == NodeKind::Function
                    && node.label.trim_end_matches("()") == "inc"
                    && node
                        .span
                        .as_ref()
                        .is_some_and(|span| span.file == "src/side_b.rs")
            })
            .map(|node| node.id.as_str().to_owned())
            .expect("inc in side_b")
    };
    let answer = call(&root, &json!({"symbol": id}));
    let all = [rows(&answer, "deleted"), rows(&answer, "kept")].concat();
    assert!(!all.is_empty(), "{answer:?}");
    assert!(all.iter().all(|(_, name, _)| name == "inc"), "{answer:?}");
    assert!(
        all.iter().all(|(_, _, reason)| !reason.is_empty()),
        "{answer:?}"
    );
    // An ambiguous name lists its candidates instead of guessing.
    let ambiguous = call(&root, &json!({"symbol": "inc"}));
    assert_eq!(status_of(&ambiguous), "NOT_FOUND", "{ambiguous:?}");
    assert!(ambiguous.get("candidates").is_some(), "{ambiguous:?}");
    // A unique name without a twin answers for itself alone.
    let alone = call(&root, &json!({"symbol": "run_a"}));
    assert_eq!(status_of(&alone), "NO_EDITS", "{alone:?}");
    assert!(rows(&alone, "kept").is_empty(), "{alone:?}");
}

#[test]
fn deletions_next_to_brackets_and_file_edges_leave_no_blank_residue() {
    let root = repository(
        "residue",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_b::inner::after()\n}\n",
            ),
            (
                "src/side_a.rs",
                "fn first() -> u32 {\n    1\n}\n\nfn last() -> u32 {\n    2\n}\n\npub(crate) fn run_a() -> u32 {\n    first() + last()\n}\n",
            ),
            (
                "src/side_b.rs",
                "fn first() -> u32 {\n    1\n}\n\npub(crate) mod inner {\n    pub(crate) fn after() -> u32 {\n        2\n    }\n}\n\nfn last() -> u32 {\n    2\n}\n",
            ),
            (
                "scripts/side_a.py",
                "def _first():\n    return 1\n\n\ndef run_a():\n    return _first()\n",
            ),
            (
                "scripts/side_b.py",
                "import os\n\n\ndef _first():\n    return 1\n",
            ),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(deletes(&answer, "src/side_b.rs", "first"), "{answer:?}");
    assert!(deletes(&answer, "src/side_b.rs", "last"), "{answer:?}");
    assert!(
        deletes(&answer, "scripts/side_b.py", "_first"),
        "{answer:?}"
    );
    assert_eq!(
        read(&root, "src/side_b.rs"),
        "pub(crate) mod inner {\n    pub(crate) fn after() -> u32 {\n        2\n    }\n}\n"
    );
    assert_eq!(read(&root, "scripts/side_b.py"), "import os\n");
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}

#[test]
fn go_sibling_files_of_one_package_keep_the_copy_they_call() {
    let root = repository(
        "go-siblings",
        &[
            ("go.mod", "module example.com/fx\n\ngo 1.22\n"),
            (
                "a/a.go",
                "package a\n\nfunc helper() int {\n\treturn 1\n}\n\nfunc RunA() int {\n\treturn helper()\n}\n",
            ),
            (
                "b/b1.go",
                "package b\n\nfunc helper() int {\n\treturn 1\n}\n",
            ),
            (
                "b/b2.go",
                "package b\n\nfunc RunB() int {\n\treturn helper() + 1\n}\n",
            ),
        ],
    );
    if let Some(built) = go(&root, &["build", "./..."]) {
        built.expect("builds before");
    }
    let answer = plan_and_apply(&root);
    assert!(!deletes(&answer, "b/b1.go", "helper"), "{answer:?}");
    if let Some(built) = go(&root, &["build", "./..."]) {
        assert!(built.is_ok(), "{answer:?}\n{built:?}");
    }
}
