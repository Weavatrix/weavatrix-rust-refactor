//! Adversarial checks of `move_file`: near variants of every gap the P1 change closed, each
//! planned and, where the claim is about the result, applied end to end.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-mfadv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    if !files.iter().any(|(path, _)| *path == "package.json") {
        fs::write(
            root.join("package.json"),
            "{\n  \"name\": \"fixture\",\n  \"version\": \"1.0.0\",\n  \"type\": \"module\"\n}\n",
        )
        .expect("manifest");
    }
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn call(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "move_file", arguments)
        .expect("declared tool")
}

/// Plans, previews and applies a move; returns the planning answer.
fn move_and_apply(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    let session = RefactorSession::new(true);
    let state = engine.state().clone();
    let planned = session
        .call(&state, "move_file", arguments)
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    planned
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("the file is readable")
}

/// `(file, line)` of every uncertain reference.
fn uncertain_lines(answer: &Value) -> Vec<(String, u64)> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    (
                        entry
                            .get("file")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        entry.get("line").and_then(Value::as_u64).unwrap_or(0),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

// The edit lands on the specifier in a CRLF file whose line holds astral characters before it:
// the plan's UTF-16 columns are right in both directions (own URL and importer URL).
#[test]
fn crlf_files_with_astral_characters_are_edited_exactly() {
    let root = repository(
        "crlf",
        &[
            (
                "s/t.mjs",
                "export const t = 1\r\n/* é😀 */ export const a = new URL('./asset.txt', import.meta.url)\r\n",
            ),
            ("s/asset.txt", "x\r\n"),
            (
                "s/a.mjs",
                "/* ü😀 */ import { t } from './t.mjs'\r\n/* 😀 */ export const w = new URL(\"./t.mjs\", import.meta.url)\r\n",
            ),
        ],
    );
    let planned = move_and_apply(&root, &json!({"from": "s/t.mjs", "to": "s/lib/t.mjs"}));
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        read(&root, "s/lib/t.mjs"),
        "export const t = 1\r\n/* é😀 */ export const a = new URL('../asset.txt', import.meta.url)\r\n"
    );
    assert_eq!(
        read(&root, "s/a.mjs"),
        "/* ü😀 */ import { t } from './lib/t.mjs'\r\n/* 😀 */ export const w = new URL(\"./lib/t.mjs\", import.meta.url)\r\n"
    );
}

#[test]
fn every_suffix_form_keeps_its_suffix_in_both_directions() {
    let root = repository(
        "suffix",
        &[
            (
                "s/t.mjs",
                "import raw from './dep.txt?raw'\nexport const t = raw\n",
            ),
            ("s/dep.txt", "x\n"),
            (
                "s/a.mjs",
                "import u from './t.mjs?url'\nexport const w = new URL('./t.mjs?worker', import.meta.url)\nexport const d = () => import(`./t.mjs#x`)\n",
            ),
            (
                "s/README.md",
                "See [t](./t.mjs#L1) and [t2](t.mjs?plain).\n",
            ),
        ],
    );
    let planned = move_and_apply(&root, &json!({"from": "s/t.mjs", "to": "s/lib/t.mjs"}));
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(read(&root, "s/lib/t.mjs").contains("'../dep.txt?raw'"));
    let importer = read(&root, "s/a.mjs");
    for form in [
        "'./lib/t.mjs?url'",
        "'./lib/t.mjs?worker'",
        "`./lib/t.mjs#x`",
    ] {
        assert!(importer.contains(form), "{form}: {importer}");
    }
    let readme = read(&root, "s/README.md");
    assert!(readme.contains("(./lib/t.mjs#L1)"), "{readme}");
    assert!(readme.contains("(lib/t.mjs?plain)"), "{readme}");
}

#[test]
fn mjs_and_jsx_aliases_follow_mts_and_tsx_files() {
    let root = repository(
        "aliases",
        &[
            ("s/core.mts", "export const core = 1\n"),
            (
                "s/a.mts",
                "import { core } from './core.mjs'\nexport * from './core.mjs'\nexport const a = core\n",
            ),
            ("s/b.cts", "const c = require('./core.mjs')\n"),
            ("s/c.ts", "export type T = typeof import('./core.mjs')\n"),
            (
                "s/Comp.tsx",
                "import { dep } from './dep.js'\nexport const Comp = () => dep\n",
            ),
            ("s/dep.ts", "export const dep = 1\n"),
            (
                "s/App.tsx",
                "import { Comp } from './Comp.js'\nimport { Comp as C2 } from './Comp.jsx'\nexport const App = [Comp, C2]\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "s/core.mts", "to": "s/lib/core.mts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        read(&root, "s/a.mts").matches("'./lib/core.mjs'").count(),
        2
    );
    assert!(read(&root, "s/b.cts").contains("'./lib/core.mjs'"));
    assert!(read(&root, "s/c.ts").contains("import('./lib/core.mjs')"));

    let planned = move_and_apply(&root, &json!({"from": "s/Comp.tsx", "to": "s/ui/Comp.tsx"}));
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    let app = read(&root, "s/App.tsx");
    assert!(app.contains("'./ui/Comp.js'"), "{app}");
    assert!(app.contains("'./ui/Comp.jsx'"), "{app}");
    assert!(read(&root, "s/ui/Comp.tsx").contains("'../dep.js'"));
}

#[test]
fn module_languages_are_refused_and_path_addressed_files_are_planned() {
    let root = repository(
        "languages",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            ("src/a.rs", "pub fn a() {}\n"),
            ("py/core.pyi", "def f() -> int: ...\n"),
            ("go/x.go", "package x\n"),
            ("tools/run.sh", "echo hi\n"),
            ("Makefile", "all:\n\techo\n"),
            ("data/x.json", "{}\n"),
        ],
    );
    for (from, to, expected) in [
        ("src/a.rs", "src/b/a.rs", "NOT_SUPPORTED"),
        ("py/core.pyi", "py/pkg/core.pyi", "NOT_SUPPORTED"),
        ("go/x.go", "go/y/x.go", "NOT_SUPPORTED"),
        ("tools/run.sh", "tools/sub/run.sh", "PLANNED"),
        ("Makefile", "build/Makefile", "PLANNED"),
        ("data/x.json", "data/y/x.json", "PLANNED"),
    ] {
        let answer = call(&root, &json!({"from": from, "to": to}));
        assert_eq!(status(&answer), expected, "{from}: {answer:?}");
        if expected == "NOT_SUPPORTED" {
            assert!(answer.get("plan").is_none(), "{answer:?}");
        }
    }
}

#[test]
fn require_forms_are_rewritten_in_both_directions() {
    let root = repository(
        "require",
        &[
            (
                "s/util.cjs",
                "const dep = require('./dep.cjs')\nmodule.exports = { dep, where: require.resolve('./dep.cjs') }\n",
            ),
            ("s/dep.cjs", "module.exports = 1\n"),
            (
                "s/e.cjs",
                "const u = require(\"./util\")\nconst { dep } = require('./util.cjs').dep\nconst r = require.resolve('./util.cjs', { paths: [__dirname] })\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "s/util.cjs", "to": "s/core/util.cjs"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    let consumer = read(&root, "s/e.cjs");
    for form in [
        "require(\"./core/util\")",
        "require('./core/util.cjs').dep",
        "require.resolve('./core/util.cjs'",
    ] {
        assert!(consumer.contains(form), "{form}: {consumer}");
    }
    assert_eq!(
        read(&root, "s/core/util.cjs")
            .matches("'../dep.cjs'")
            .count(),
        2
    );
}

#[test]
fn destination_variants_are_settled_before_planning() {
    let root = repository(
        "destinations",
        &[
            ("scripts/fx/a.mjs", "export const a = 1\n"),
            ("scripts/fx/b.mjs", "import { a } from './a.mjs'\n"),
        ],
    );
    for (to, expected, resolved) in [
        ("scripts/fx/con.mjs", "INVALID_ARGS", None),
        ("scripts/fx/a:b.mjs", "INVALID_ARGS", None),
        ("scripts/fx/trail.mjs.", "INVALID_ARGS", None),
        ("scripts/fx/b.mjs/", "CONFLICT", None),
        ("scripts/fx/b.mjs/x.mjs", "CONFLICT", None),
        ("scripts/fx/B.mjs", "CONFLICT", None),
        ("scripts\\fx/lib\\", "PLANNED", Some("scripts/fx/lib/a.mjs")),
        (
            "scripts/./fx/../fx/c.mjs",
            "PLANNED",
            Some("scripts/fx/c.mjs"),
        ),
    ] {
        let answer = call(&root, &json!({"from": "scripts/fx/a.mjs", "to": to}));
        assert_eq!(status(&answer), expected, "{to}: {answer:?}");
        if let Some(resolved) = resolved {
            assert_eq!(
                answer
                    .get("move")
                    .and_then(|planned| planned.get("to"))
                    .and_then(Value::as_str),
                Some(resolved),
                "{answer:?}"
            );
        } else {
            assert!(answer.get("plan").is_none(), "{answer:?}");
        }
    }
}

#[test]
fn runner_mock_forms_follow_an_extensionless_typescript_module() {
    let root = repository(
        "mocks",
        &[
            ("s/m4.ts", "export const m4 = 1\n"),
            (
                "s/m4.test.ts",
                "import { vi } from 'vitest'\nvi.mock('./m4')\nvi.doMock('./m4.js', () => ({}))\ndescribe('x', () => { jest.mock(\"./m4\") })\nimport { m4 } from './m4'\nexport const v = m4\n",
            ),
        ],
    );
    let planned = move_and_apply(&root, &json!({"from": "s/m4.ts", "to": "s/src/m4.ts"}));
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    let test = read(&root, "s/m4.test.ts");
    for form in [
        "vi.mock('./src/m4')",
        "vi.doMock('./src/m4.js'",
        "jest.mock(\"./src/m4\")",
        "from './src/m4'",
    ] {
        assert!(test.contains(form), "{form}: {test}");
    }
}

// The two staging steps a case-only rename answers with each apply, and together they land the
// new case with the importer following.
#[test]
fn the_case_only_staging_steps_apply_one_after_the_other() {
    let root = repository(
        "case-steps",
        &[
            ("scripts/fx4/Case.mjs", "export const cs = 1\n"),
            ("scripts/fx4/cuser.mjs", "import { cs } from './Case.mjs'\n"),
        ],
    );
    let answer = call(
        &root,
        &json!({"from": "scripts/fx4/Case.mjs", "to": "scripts/fx4/case.mjs"}),
    );
    assert_eq!(status(&answer), "NOT_SUPPORTED", "{answer:?}");
    let steps = answer
        .get("steps")
        .and_then(Value::as_array)
        .expect("steps")
        .clone();
    for step in &steps {
        let planned = move_and_apply(&root, step);
        assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    }
    let names = fs::read_dir(root.join("scripts/fx4"))
        .expect("directory")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(names.contains(&"case.mjs".to_owned()), "{names:?}");
    assert!(!names.contains(&"Case.mjs".to_owned()), "{names:?}");
    assert!(read(&root, "scripts/fx4/cuser.mjs").contains("'./case.mjs'"));
}

#[test]
fn a_regex_literal_with_a_quote_does_not_hide_a_later_import() {
    let root = repository(
        "regex",
        &[
            ("src/core.js", "export const c = 1\n"),
            (
                "src/a.js",
                "const re = /'/g\nexport const load = () => import('./core')\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/core.js", "to": "src/lib/core.js"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(read(&root, "src/a.js").contains("import('./lib/core')"));
}

#[test]
fn single_file_components_and_pages_follow_the_moved_module() {
    let root = repository(
        "sfc",
        &[
            ("src/core.ts", "export const c = 1\n"),
            (
                "src/App.vue",
                "<template><p>x</p></template>\n<script setup lang=\"ts\">\nimport { c } from './core'\n</script>\n",
            ),
            (
                "public/index.html",
                "<script type=\"module\" src=\"../src/core.ts\"></script>\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/core.ts", "to": "src/lib/core.ts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(read(&root, "src/App.vue").contains("'./lib/core'"));
    assert!(read(&root, "public/index.html").contains("\"../src/lib/core.ts\""));
}

#[test]
fn a_moved_document_rebases_its_links() {
    let root = repository(
        "document",
        &[
            ("src/core.js", "export const c = 1\n"),
            ("docs/other.md", "# other\n"),
            (
                "docs/guide.md",
                "See [core](../src/core.js#L1), [other](other.md) and [again](./other.md).\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "docs/guide.md", "to": "docs/sub/guide.md"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        read(&root, "docs/sub/guide.md"),
        "See [core](../../src/core.js#L1), [other](../other.md) and [again](../other.md).\n"
    );
}

// The host's own CI lines (ci.yml:88, release.yml:141 and :150) shape, with a sibling test file
// whose name extends the moved one and must not be reported.
#[test]
fn the_host_ci_lines_are_each_reported_once() {
    let root = repository(
        "host-ci",
        &[
            ("scripts/npm-pack-json.mjs", "export const pack = 1\n"),
            (
                "scripts/npm-pack-json.test.mjs",
                "import { pack } from './npm-pack-json.mjs'\nexport const t = pack\n",
            ),
            (
                ".github/workflows/ci.yml",
                "jobs:\n  a:\n    steps:\n      - run: |\n            node scripts/npm-pack-json.mjs require-files README.md\n          node --test scripts/npm-pack-json.test.mjs scripts/plugin-manifests.test.mjs\n",
            ),
            (
                ".github/workflows/release.yml",
                "jobs:\n  a:\n    steps:\n      - run: |\n            node scripts/npm-pack-json.mjs require-files README.md\n      - run: |\n          PACKAGE=\"$(npm pack ./npm/dist/weavatrix-refactor --json | node scripts/npm-pack-json.mjs filename)\"\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/npm-pack-json.mjs", "to": "scripts/lib/npm-pack-json.mjs"}),
    );
    assert_eq!(completeness(&planned), "PARTIAL", "{planned:?}");
    let mut lines = uncertain_lines(&planned);
    lines.sort();
    assert_eq!(
        lines,
        [
            (".github/workflows/ci.yml".to_owned(), 5),
            (".github/workflows/release.yml".to_owned(), 5),
            (".github/workflows/release.yml".to_owned(), 7),
        ],
        "{planned:?}"
    );
    assert!(read(&root, "scripts/npm-pack-json.test.mjs").contains("'./lib/npm-pack-json.mjs'"));
}

#[test]
fn package_scripts_editor_configs_and_manifests_are_reported() {
    let root = repository(
        "text-misc",
        &[
            ("packages/app/scripts/build.mjs", "export const b = 1\n"),
            (
                "packages/app/package.json",
                "{ \"scripts\": { \"build\": \"node scripts/build.mjs\" } }\n",
            ),
            (
                ".vscode/launch.json",
                "{ \"program\": \"${workspaceFolder}/packages/app/scripts/build.mjs\" }\n",
            ),
            (
                "tsconfig.json",
                "{ \"files\": [\"packages/app/scripts/build.mjs\"] }\n",
            ),
            (
                "Dockerfile",
                "CMD [\"node\", \"packages/app/scripts/build.mjs\"]\n",
            ),
        ],
    );
    let answer = call(
        &root,
        &json!({"from": "packages/app/scripts/build.mjs", "to": "packages/app/tools/build.mjs"}),
    );
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let files = uncertain_lines(&answer)
        .into_iter()
        .map(|(file, _)| file)
        .collect::<Vec<_>>();
    for file in [
        "packages/app/package.json",
        ".vscode/launch.json",
        "tsconfig.json",
        "Dockerfile",
    ] {
        assert!(files.contains(&file.to_owned()), "{file}: {answer:?}");
    }
}

#[test]
fn a_json_module_follows_in_both_import_and_require_forms() {
    let root = repository(
        "json",
        &[
            ("src/data.json", "{}\n"),
            (
                "src/a.mjs",
                "import data from './data.json' with { type: 'json' }\nexport const d = data\n",
            ),
            (
                "src/b.cjs",
                "const d = require('./data')\nmodule.exports = d\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/data.json", "to": "src/fixtures/data.json"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(read(&root, "src/a.mjs").contains("'./fixtures/data.json'"));
    assert!(read(&root, "src/b.cjs").contains("'./fixtures/data'"));
}

// `createRequire(import.meta.url)` keeps the plan partial (the base moves), yet the literal
// `require` it feeds is still rebased.
#[test]
fn create_require_is_reported_and_its_literal_require_is_rebased() {
    let root = repository(
        "create-require",
        &[
            ("s/dep.cjs", "module.exports = 1\n"),
            (
                "s/t.mjs",
                "import { createRequire } from 'node:module'\nconst require = createRequire(import.meta.url)\nexport const d = require('./dep.cjs')\n",
            ),
        ],
    );
    let answer = call(&root, &json!({"from": "s/t.mjs", "to": "s/lib/t.mjs"}));
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert_eq!(
        uncertain_lines(&answer),
        [("s/t.mjs".to_owned(), 2)],
        "{answer:?}"
    );
    assert!(format!("{:?}", answer.get("plan")).contains("../dep.cjs"));
}

#[test]
fn every_form_of_importing_a_renamed_index_file_follows_it() {
    let root = repository(
        "index-forms",
        &[
            ("src/lib/index.ts", "export const lib = 1\n"),
            (
                "src/a.ts",
                "import { lib } from './lib'\nimport { lib as l2 } from './lib/'\nimport { lib as l3 } from './lib/index'\nimport { lib as l4 } from './lib/index.js'\nexport const a = [lib, l2, l3, l4]\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/lib/index.ts", "to": "src/core/main.ts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        read(&root, "src/a.ts"),
        "import { lib } from './core/main'\nimport { lib as l2 } from './core/main'\nimport { lib as l3 } from './core/main'\nimport { lib as l4 } from './core/main.js'\nexport const a = [lib, l2, l3, l4]\n"
    );
}

#[test]
fn re_exports_type_imports_and_type_queries_follow_the_moved_file() {
    let root = repository(
        "re-exports",
        &[
            ("src/core.ts", "export type T = 1\nexport const c = 1\n"),
            (
                "src/barrel.ts",
                "export * from './core'\nexport { c as default } from \"./core\"\nexport type { T } from './core.js'\nimport type { T as T2 } from './core'\ndeclare const x: typeof import('./core')\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/core.ts", "to": "src/impl/core.ts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        read(&root, "src/barrel.ts"),
        "export * from './impl/core'\nexport { c as default } from \"./impl/core\"\nexport type { T } from './impl/core.js'\nimport type { T as T2 } from './impl/core'\ndeclare const x: typeof import('./impl/core')\n"
    );
}
