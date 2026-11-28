//! `remove_duplicates` against the bindings that used to fool it.
//!
//! Each case is a copy the planner deleted although something still bound it — an import that is
//! the first item of a block or sits inside a function in the kept copy's own file, a module
//! alias spelled like the kept copy's module, a Go `init` or `go test` function, a pytest test —
//! or a deletion that left a lone `,` behind, or a needless refusal because a comment sat above
//! one copy. Every plan is applied through the real write path, and the result is compiled
//! (Rust) or run (node, python, go, when installed).

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-dupbind-{}-{name}", std::process::id()));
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

fn plan(root: &Path) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "remove_duplicates", &json!({}))
        .expect("tool")
}

fn deletes(answer: &Value, file: &str, symbol: &str) -> bool {
    answer
        .get("deleted")
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            rows.iter().any(|row| {
                row.get("file").and_then(Value::as_str) == Some(file)
                    && row.get("symbol").and_then(Value::as_str) == Some(symbol)
            })
        })
}

fn kept_reason(answer: &Value, file: &str, symbol: &str) -> String {
    answer
        .get("kept")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter().find(|row| {
                row.get("file").and_then(Value::as_str) == Some(file)
                    && row.get("symbol").and_then(Value::as_str) == Some(symbol)
            })
        })
        .and_then(|row| row.get("reason").and_then(Value::as_str))
        .map_or_else(
            || panic!("{file} {symbol} is not reported as kept: {answer:?}"),
            str::to_owned,
        )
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

const KEPT_A: &str =
    "pub(crate) fn util() -> u32 {\n    9\n}\n\npub(crate) fn run_a() -> u32 {\n    util()\n}\n";
const SIDE_B: &str =
    "pub(crate) fn util() -> u32 {\n    9\n}\n\npub(crate) fn other() -> u32 {\n    1\n}\n";

/// A grouped `use` that is the first item of `mod tests {` imports the other copy, even in the
/// file that declares the kept one. It used to read as a bare name the kept copy explains: E0432.
#[test]
fn a_grouped_use_first_in_an_inline_test_module_keeps_the_copy_it_imports() {
    let side_a = format!(
        "{KEPT_A}\n#[cfg(test)]\nmod tests {{\n    use crate::side_b::{{other, util}};\n\n    #[test]\n    fn reads_b() {{\n        assert_eq!(util() + other(), 10);\n    }}\n}}\n"
    );
    let root = repository(
        "grouped-tests-mod",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> u32 {\n    side_a::run_a()\n}\n",
            ),
            ("src/side_a.rs", &side_a),
            ("src/side_b.rs", SIDE_B),
        ],
    );
    cargo_check(&root).expect("compiles before");
    let answer = plan_and_apply(&root);
    let checked = cargo_check(&root);
    assert!(
        !deletes(&answer, "src/side_b.rs", "util") && checked.is_ok(),
        "{answer:?}\n{checked:?}"
    );
    kept_reason(&answer, "src/side_b.rs", "util");
}

/// The same, with the grouped `use` as the first statement of a function body.
#[test]
fn a_grouped_use_first_in_a_fn_body_keeps_the_copy_it_imports() {
    let side_a = format!(
        "{KEPT_A}\npub(crate) fn run_b_side() -> u32 {{\n    use crate::side_b::{{other, util}};\n    util() + other()\n}}\n"
    );
    let root = repository(
        "grouped-fn-body",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_a::run_b_side()\n}\n",
            ),
            ("src/side_a.rs", &side_a),
            ("src/side_b.rs", SIDE_B),
        ],
    );
    cargo_check(&root).expect("compiles before");
    let answer = plan_and_apply(&root);
    let checked = cargo_check(&root);
    assert!(
        !deletes(&answer, "src/side_b.rs", "util") && checked.is_ok(),
        "{answer:?}\n{checked:?}"
    );
}

/// `use crate::side_b as side_a;` makes `side_a::util()` mean the copy in `side_b`; the path
/// segment alone used to be trusted as the file `side_a.rs`: E0425.
#[test]
fn a_module_alias_spelled_like_the_kept_module_keeps_the_copy() {
    let root = repository(
        "module-alias",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\nmod side_c;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_c::run_c() + side_b::other()\n}\n",
            ),
            ("src/side_a.rs", KEPT_A),
            ("src/side_b.rs", SIDE_B),
            (
                "src/side_c.rs",
                "use crate::side_b as side_a;\n\npub(crate) fn run_c() -> u32 {\n    side_a::util()\n}\n",
            ),
        ],
    );
    cargo_check(&root).expect("compiles before");
    let answer = plan_and_apply(&root);
    let checked = cargo_check(&root);
    assert!(
        !deletes(&answer, "src/side_b.rs", "util") && checked.is_ok(),
        "{answer:?}\n{checked:?}"
    );
}

/// The alias may be a re-export in another file: `side_y` imports `side_x::side_a`, which is
/// `side_b` under another name. No file the occurrence sits in shows the alias.
#[test]
fn a_re_exported_module_alias_keeps_the_copy() {
    let root = repository(
        "re-exported-alias",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\nmod side_x;\nmod side_y;\n\npub fn go() -> u32 {\n    side_a::run_a() + side_y::run_y() + side_b::other()\n}\n",
            ),
            ("src/side_a.rs", KEPT_A),
            ("src/side_b.rs", SIDE_B),
            ("src/side_x.rs", "pub(crate) use crate::side_b as side_a;\n"),
            (
                "src/side_y.rs",
                "use crate::side_x::side_a;\n\npub(crate) fn run_y() -> u32 {\n    side_a::util()\n}\n",
            ),
        ],
    );
    cargo_check(&root).expect("compiles before");
    let answer = plan_and_apply(&root);
    let checked = cargo_check(&root);
    assert!(
        !deletes(&answer, "src/side_b.rs", "util") && checked.is_ok(),
        "{answer:?}\n{checked:?}"
    );
}

/// `from side_b import _helper` inside a function of the kept copy's file binds `side_b`'s copy;
/// it used to read as a bare name the kept copy explains, and `run_b()` raised `ImportError`.
#[test]
fn a_python_local_import_in_the_kept_copys_file_keeps_the_imported_copy() {
    let root = repository(
        "py-local-import",
        &[
            (
                "scripts/side_a.py",
                "def _helper(x):\n    return x * 2\n\n\ndef run_a():\n    return _helper(1)\n\n\ndef run_b():\n    from side_b import _helper\n    return _helper(2)\n",
            ),
            ("scripts/side_b.py", "def _helper(x):\n    return x * 2\n"),
        ],
    );
    let answer = plan_and_apply(&root);
    if let Some(ran) = python(
        &root,
        "scripts",
        "import side_a; print(side_a.run_a(), side_a.run_b())",
    ) {
        assert!(ran.is_ok(), "{answer:?}\n{ran:?}");
    }
    assert!(
        !deletes(&answer, "scripts/side_b.py", "_helper"),
        "{answer:?}"
    );
}

/// In Python a module is a value: `import side_b as side_a`, or a parameter named `side_a` that
/// is handed `side_b`, makes `side_a._helper` the other copy.
#[test]
fn a_python_name_rebound_to_another_module_keeps_the_copy() {
    let kept = "def _helper(x):\n    return x * 2\n\n\ndef run_a():\n    return _helper(1)\n";
    let copy = "def _helper(x):\n    return x * 2\n";
    for (name, caller, call) in [
        (
            "py-alias",
            "import side_b as side_a\n\n\ndef run_c():\n    return side_a._helper(3)\n",
            "import side_c; print(side_c.run_c())",
        ),
        (
            "py-parameter",
            "def run_c(side_a):\n    return side_a._helper(3)\n",
            "import side_b, side_c; print(side_c.run_c(side_b))",
        ),
    ] {
        let root = repository(
            name,
            &[
                ("scripts/side_a.py", kept),
                ("scripts/side_b.py", copy),
                ("scripts/side_c.py", caller),
            ],
        );
        let answer = plan_and_apply(&root);
        if let Some(ran) = python(&root, "scripts", call) {
            assert!(ran.is_ok(), "{name}: {answer:?}\n{ran:?}");
        }
        assert!(
            !deletes(&answer, "scripts/side_b.py", "_helper"),
            "{name}: {answer:?}"
        );
    }
}

/// Go runs every `func init()` of a package, several per file included, and `go test` runs
/// `TestX` by name; nothing in the repository names them. Deleting one used to compile and print
/// `1 0` instead of `2 1`.
#[test]
fn go_init_and_test_functions_are_entry_points_and_are_never_removed() {
    let a = "package a\n\nvar N int\n\nfunc init() {\n\tN++\n}\n\nfunc init() {\n\tN++\n}\n";
    let b = "package b\n\nvar N int\n\nfunc init() {\n\tN++\n}\n";
    let test = |package: &str| {
        format!(
            "package {package}\n\nimport \"testing\"\n\nfunc TestRuns(t *testing.T) {{\n\tif N == 0 {{\n\t\tt.Fatal(N)\n\t}}\n}}\n"
        )
    };
    let main = "package main\n\nimport (\n\t\"example.com/fx/a\"\n\t\"example.com/fx/b\"\n\t\"fmt\"\n)\n\nfunc main() {\n\tfmt.Println(a.N, b.N)\n}\n";
    let root = repository(
        "go-init",
        &[
            ("go.mod", "module example.com/fx\n\ngo 1.22\n"),
            ("a/a.go", a),
            ("a/a_test.go", &test("a")),
            ("b/b.go", b),
            ("b/b_test.go", &test("b")),
            ("cmd/main.go", main),
        ],
    );
    let go = program(&["go"], "version");
    let before = go.map(|go| run(&root, ".", go, &["run", "./cmd"]));
    let answer = plan_and_apply(&root);
    if let (Some(go), Some(before)) = (go, before) {
        assert_eq!(before, run(&root, ".", go, &["run", "./cmd"]), "{answer:?}");
    }
    assert!(!deletes(&answer, "a/a.go", "init"), "{answer:?}");
    assert!(!deletes(&answer, "b/b.go", "init"), "{answer:?}");
    assert!(!deletes(&answer, "a/a_test.go", "TestRuns"), "{answer:?}");
    assert!(!deletes(&answer, "b/b_test.go", "TestRuns"), "{answer:?}");
    assert!(kept_reason(&answer, "b/b.go", "init").contains("never removed"));
}

/// pytest collects `test_*` functions by name, so an identical test in two modules is two tests.
#[test]
fn pytest_functions_are_never_removed() {
    let test = "def test_twice():\n    assert 2 * 2 == 4\n";
    let root = repository(
        "pytest",
        &[("tests/test_a.py", test), ("tests/test_b.py", test)],
    );
    let answer = plan(&root);
    assert_eq!(status_of(&answer), "NO_EDITS", "{answer:?}");
    assert!(kept_reason(&answer, "tests/test_b.py", "test_twice").contains("pytest"));
}

/// A twin in a JavaScript object literal ends at its `}`; the `,` after it used to stay behind as
/// a line of its own, which the bracket-balancing gate accepted and node rejects.
#[test]
fn a_js_object_literal_twin_is_removed_with_its_comma() {
    let js = "const box = {\n    size() {\n        return 4\n    },\n    size() {\n        return 4\n    },\n    other: 1,\n}\n\nexport function run() {\n    return box.size() + box.other\n}\n";
    let root = repository("js-object-literal", &[("scripts/obj.mjs", js)]);
    let answer = plan_and_apply(&root);
    let left = fs::read_to_string(root.join("scripts/obj.mjs")).expect("file");
    if let Some(node) = program(&["node"], "--version") {
        let checked = run(&root, "scripts", node, &["--check", "obj.mjs"]);
        assert!(checked.is_ok(), "{answer:?}\n{checked:?}\n{left}");
    }
    assert_eq!(
        left,
        "const box = {\n    size() {\n        return 4\n    },\n    other: 1,\n}\n\nexport function run() {\n    return box.size() + box.other\n}\n",
        "{answer:?}"
    );
}

/// A `//` comment or a doc comment above one copy does not make it a different item the way
/// `#[cfg]` or a decorator does; the unused copies go, each with its own comment.
#[test]
fn a_comment_or_doc_difference_does_not_make_a_different_item() {
    let root = repository(
        "comment-split",
        &[
            (
                "src/lib.rs",
                "mod side_a;\nmod side_b;\nmod side_c;\n\npub fn go() -> u32 {\n    side_a::run_a()\n}\n",
            ),
            (
                "src/side_a.rs",
                "/// Nine.\nfn util() -> u32 {\n    9\n}\n\npub(crate) fn run_a() -> u32 {\n    util()\n}\n",
            ),
            ("src/side_b.rs", "fn util() -> u32 {\n    9\n}\n"),
            (
                "src/side_c.rs",
                "// Same helper as side_a.\nfn util() -> u32 {\n    9\n}\n",
            ),
        ],
    );
    let answer = plan_and_apply(&root);
    assert!(deletes(&answer, "src/side_b.rs", "util"), "{answer:?}");
    assert!(deletes(&answer, "src/side_c.rs", "util"), "{answer:?}");
    assert!(!deletes(&answer, "src/side_a.rs", "util"), "{answer:?}");
    assert_eq!(
        fs::read_to_string(root.join("src/side_c.rs")).expect("file"),
        ""
    );
    let checked = cargo_check(&root);
    assert!(checked.is_ok(), "{answer:?}\n{checked:?}");
}
