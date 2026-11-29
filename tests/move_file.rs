//! `move_file` on a real tree, applied end to end.
//!
//! Both directions have to be right: the moved file's own specifiers, written from its old
//! directory, and its importers' specifiers, which pointed at the old location. A test that
//! only checks one of them passes on a change that leaves the repository unbuildable.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-movefile-{}-{name}", std::process::id()));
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

fn completeness(value: &Value) -> &str {
    value
        .get("completeness")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Plans, previews and applies a move, and returns the planning answer.
fn move_and_apply(root: &std::path::Path, arguments: &Value) -> Value {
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

fn read(root: &std::path::Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("the file is readable")
}

/// The files the answer's uncertain references name.
fn uncertain_files(answer: &Value) -> Vec<String> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("file").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn call(root: &std::path::Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "move_file", arguments)
        .expect("declared tool")
}

/// `src/main.js` imports `./core.js`; `src/other.js` also imports `./core.js`.
const FILES: [(&str, &str); 3] = [
    ("src/core.js", "export const value = 1\n"),
    (
        "src/main.js",
        "import {value} from './core.js'\n\nexport const doubled = value * 2\n",
    ),
    (
        "src/other.js",
        "import {value} from './core.js'\n\nexport const tripled = value * 3\n",
    ),
];

#[test]
fn a_missing_argument_is_invalid_args() {
    let root = repository("args", &FILES);
    assert_eq!(
        status(&call(&root, &json!({"from": "src/core.js"}))),
        "INVALID_ARGS"
    );
}

#[test]
fn moving_a_file_to_its_own_path_is_no_change() {
    let root = repository("same", &FILES);
    let answer = call(&root, &json!({"from": "src/core.js", "to": "src/core.js"}));
    assert_eq!(status(&answer), "NO_CHANGE");
}

#[test]
fn a_missing_file_is_source_unavailable() {
    let root = repository("gone", &FILES);
    let answer = call(
        &root,
        &json!({"from": "src/absent.js", "to": "src/other/absent.js"}),
    );
    assert_eq!(status(&answer), "SOURCE_UNAVAILABLE");
}

#[test]
fn every_importer_of_the_moved_file_is_named_and_rewritten() {
    let root = repository("importers", &FILES);
    let answer = call(
        &root,
        &json!({"from": "src/core.js", "to": "src/deep/core.js"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let importers = answer
        .get("importers")
        .and_then(Value::as_array)
        .expect("importers");
    assert_eq!(
        importers.len(),
        2,
        "both consumers must appear: {importers:?}"
    );
    assert_eq!(
        answer.get("specifierEdits").and_then(Value::as_u64),
        Some(2)
    );
}

#[test]
fn the_rename_itself_is_declared_as_a_separate_step() {
    let root = repository("rename", &FILES);
    let answer = call(
        &root,
        &json!({"from": "src/core.js", "to": "src/deep/core.js"}),
    );
    let renames = answer
        .get("plan")
        .and_then(|plan| plan.get("renames"))
        .and_then(Value::as_array)
        .expect("renames");
    assert!(
        renames.iter().any(|rename| {
            rename.get("from").and_then(Value::as_str) == Some("src/core.js")
                && rename.get("to").and_then(Value::as_str) == Some("src/deep/core.js")
        }),
        "the plan must rename the file in the same transaction, got {renames:?}"
    );
}

#[test]
fn applying_the_plan_leaves_every_importer_pointing_at_the_new_path() {
    let root = repository("apply", &FILES);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let session = RefactorSession::new(true);
    let state = engine.state().clone();

    let planned = session
        .call(
            &state,
            "move_file",
            &json!({"from": "src/core.js", "to": "src/deep/core.js"}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED");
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

    for importer in ["src/main.js", "src/other.js"] {
        let contents = fs::read_to_string(root.join(importer)).expect("importer");
        assert!(
            contents.contains("'./deep/core.js'"),
            "{importer} must point at the new path, got {contents:?}"
        );
    }
}

#[test]
fn rolling_back_a_move_removes_the_directory_it_created() {
    let root = repository("rollback-dir", &FILES);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let session = RefactorSession::new(true);
    let state = engine.state().clone();
    let planned = session
        .call(
            &state,
            "move_file",
            &json!({"from": "src/core.js", "to": "src/deep/core.js"}),
        )
        .expect("declared tool");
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
    assert!(root.join("src/deep/core.js").is_file());

    let rolled = session
        .call(&state, "rollback_last_apply", &json!({}))
        .expect("declared tool");
    assert_eq!(status(&rolled), "ROLLED_BACK", "{rolled:?}");
    assert!(root.join("src/core.js").is_file());
    assert!(
        !root.join("src/deep").exists(),
        "rollback removes the empty directory the rename created"
    );
}

#[test]
fn the_moved_file_own_specifiers_are_rewritten_for_the_new_directory() {
    // main.js imports ./core.js from src/; moved to src/deep/ it must climb to ../core.js.
    let root = repository(
        "own",
        &[
            ("src/core.js", "export const value = 1\n"),
            (
                "src/main.js",
                "import {value} from './core.js'\n\nexport const doubled = value * 2\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let session = RefactorSession::new(true);
    let state = engine.state().clone();

    let planned = session
        .call(
            &state,
            "move_file",
            &json!({"from": "src/main.js", "to": "src/deep/main.js"}),
        )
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

    let contents = fs::read_to_string(root.join("src/deep/main.js")).expect("moved file");
    assert!(
        contents.contains("'../core.js'"),
        "the moved file must climb out of its new directory, got {contents:?}"
    );
    assert!(
        !root.join("src/main.js").exists(),
        "the old path must be gone"
    );
}

#[test]
fn module_names_are_left_alone() {
    let root = repository(
        "modules",
        &[
            ("src/core.js", "export const value = 1\n"),
            (
                "src/main.js",
                "import react from 'react'\nimport {value} from './core.js'\n",
            ),
        ],
    );
    let answer = call(
        &root,
        &json!({"from": "src/core.js", "to": "src/deep/core.js"}),
    );
    assert_eq!(status(&answer), "PLANNED");
    let edits = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| file.get("edits"))
        .and_then(Value::as_array)
        .expect("edits");
    assert_eq!(edits.len(), 1, "only the path specifier changes: {edits:?}");
    assert_eq!(
        edits[0].get("before").and_then(Value::as_str),
        Some("./core.js")
    );
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("COMPLETE"),
        "a package import that does not name the file is not an uncertain reference"
    );
}

#[test]
fn a_non_relative_import_that_names_the_moved_file_is_partial() {
    let root = repository(
        "alias",
        &[
            ("src/core.js", "export const value = 1\n"),
            ("src/main.js", "import {value} from './core.js'\n"),
            (
                "src/alias.js",
                "import {value} from '@/core'\nimport {value as bare} from 'core'\nimport {value as scoped} from '@scope/core.js'\n",
            ),
            ("src/other.js", "import react from 'react'\n"),
        ],
    );
    let answer = call(
        &root,
        &json!({"from": "src/core.js", "to": "src/deep/core.js"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{answer:?}"
    );
    let specs = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertain")
        .iter()
        .filter_map(|entry| entry.get("specifier").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(specs.contains(&"@/core"), "{specs:?}");
    assert!(specs.contains(&"core"), "{specs:?}");
    assert!(specs.contains(&"@scope/core.js"), "{specs:?}");
    assert!(!specs.contains(&"react"), "{specs:?}");
    let before = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .and_then(|files| {
            files.iter().find(|file| {
                file.get("edits")
                    .and_then(Value::as_array)
                    .is_some_and(|edits| {
                        edits.iter().any(|edit| {
                            edit.get("before").and_then(Value::as_str) == Some("./core.js")
                        })
                    })
            })
        });
    assert!(
        before.is_some(),
        "the relative importer is still rewritten: {answer:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// COMPLETE means every reference moved: the forms an import parser does not see
// ---------------------------------------------------------------------------------------------

/// `t.mjs` reads a sibling asset through `new URL`; `w.mjs` points at `t.mjs` the same way.
const URL_FIXTURE: [(&str, &str); 4] = [
    (
        "scripts/fx2/t.mjs",
        "export const t = 1\nexport const asset = new URL('./asset.txt', import.meta.url)\n",
    ),
    ("scripts/fx2/asset.txt", "asset\n"),
    (
        "scripts/fx2/a.mjs",
        "import { t } from './t.mjs'\nexport const a = t\n",
    ),
    (
        "scripts/fx2/w.mjs",
        "export const w = new URL('./t.mjs', import.meta.url)\n",
    ),
];

#[test]
fn new_url_references_to_and_from_the_moved_file_are_rebased() {
    let root = repository("new-url", &URL_FIXTURE);
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/fx2/t.mjs", "to": "scripts/fx2/lib/t.mjs"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(
        read(&root, "scripts/fx2/lib/t.mjs").contains("new URL('../asset.txt', import.meta.url)"),
        "the moved file's own URL climbs out of its new directory"
    );
    assert!(
        read(&root, "scripts/fx2/w.mjs").contains("new URL('./lib/t.mjs', import.meta.url)"),
        "a URL that pointed at the moved file follows it"
    );
    assert!(read(&root, "scripts/fx2/a.mjs").contains("'./lib/t.mjs'"));
}

#[test]
fn a_specifier_with_a_query_or_hash_suffix_is_an_importer_and_keeps_the_suffix() {
    let mut files = URL_FIXTURE.to_vec();
    files.push((
        "scripts/fx2/k.mjs",
        "import { t } from './t.mjs?v=2'\nexport const k = t\n",
    ));
    files.push((
        "scripts/fx2/h.mjs",
        "export const h = () => import('./t.mjs#fresh')\n",
    ));
    let root = repository("suffix", &files);
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/fx2/t.mjs", "to": "scripts/fx2/lib/t.mjs"}),
    );
    let importers = format!("{:?}", planned.get("importers"));
    assert!(importers.contains("scripts/fx2/k.mjs"), "{importers}");
    assert!(importers.contains("scripts/fx2/h.mjs"), "{importers}");
    assert!(read(&root, "scripts/fx2/k.mjs").contains("'./lib/t.mjs?v=2'"));
    assert!(read(&root, "scripts/fx2/h.mjs").contains("'./lib/t.mjs#fresh'"));
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
}

#[test]
fn a_js_specifier_that_names_a_ts_file_is_rewritten_keeping_the_js_extension() {
    let root = repository(
        "nodenext",
        &[
            ("scripts/tsfx/core.ts", "export const core = 1\n"),
            (
                "scripts/tsfx/esm.ts",
                "import { core } from './core.js'\nexport const esm = core\n",
            ),
            (
                "scripts/tsfx/caller.ts",
                "import { core } from './core'\nexport const caller = core\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/tsfx/core.ts", "to": "scripts/tsfx/lib/core.ts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(read(&root, "scripts/tsfx/esm.ts").contains("from './lib/core.js'"));
    assert!(read(&root, "scripts/tsfx/caller.ts").contains("from './lib/core'"));
}

#[test]
fn plain_require_and_require_resolve_are_rewritten() {
    let root = repository(
        "require",
        &[
            ("scripts/fx/util.mjs", "export const u = 1\n"),
            (
                "scripts/fx/e.cjs",
                "const u = require('./util.mjs')\nconst where = require.resolve(\"./util.mjs\")\nmodule.exports = { u, where }\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/fx/util.mjs", "to": "scripts/fx/core/util.mjs"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    let consumer = read(&root, "scripts/fx/e.cjs");
    assert!(
        consumer.contains("require('./core/util.mjs')"),
        "{consumer}"
    );
    assert!(
        consumer.contains("require.resolve(\"./core/util.mjs\")"),
        "{consumer}"
    );
}

#[test]
fn vi_mock_and_import_meta_resolve_paths_follow_the_moved_file() {
    let root = repository(
        "mocks",
        &[
            ("scripts/fx4/m4.mjs", "export const m4 = 1\n"),
            (
                "scripts/fx4/m4.test.mjs",
                "import { vi } from 'vitest'\nvi.mock('./m4.mjs')\nimport { m4 } from './m4.mjs'\nexport const r = import.meta.resolve('./m4.mjs')\nexport const actual = await vi.importActual('./m4.mjs')\nexport const v = m4\njest.requireActual('./m4.mjs')\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/fx4/m4.mjs", "to": "scripts/fx4/src/m4.mjs"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    let test = read(&root, "scripts/fx4/m4.test.mjs");
    assert!(
        !test.contains("'./m4.mjs'"),
        "no stale path is left: {test}"
    );
    for form in [
        "vi.mock('./src/m4.mjs')",
        "from './src/m4.mjs'",
        "import.meta.resolve('./src/m4.mjs')",
        "vi.importActual('./src/m4.mjs')",
        "jest.requireActual('./src/m4.mjs')",
    ] {
        assert!(test.contains(form), "{form} missing from {test}");
    }
}

#[test]
fn a_directory_import_of_a_moved_index_file_is_rewritten() {
    let root = repository(
        "index",
        &[
            ("src/lib/index.js", "export const lib = 1\n"),
            (
                "src/main.js",
                "import { lib } from './lib'\nexport const main = lib\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/lib/index.js", "to": "src/core/index.js"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert!(read(&root, "src/main.js").contains("from './core'"));
}

#[test]
fn location_relative_code_in_the_moved_file_keeps_the_plan_partial() {
    let root = repository(
        "location",
        &[
            (
                "src/paths.cjs",
                "const path = require('path')\nmodule.exports = path.join(__dirname, 'data.json')\n",
            ),
            (
                "src/lazy.mjs",
                "export const load = (name) => import(`./locales/${name}.mjs`)\n",
            ),
        ],
    );
    for (from, to) in [
        ("src/paths.cjs", "src/deep/paths.cjs"),
        ("src/lazy.mjs", "src/deep/lazy.mjs"),
    ] {
        let answer = call(&root, &json!({"from": from, "to": to}));
        assert_eq!(status(&answer), "PLANNED", "{answer:?}");
        assert_eq!(
            completeness(&answer),
            "PARTIAL",
            "{from} resolves something relative to its own location: {answer:?}"
        );
        assert!(
            uncertain_files(&answer).contains(&from.to_owned()),
            "{answer:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Sources whose module system needs declaration changes are refused
// ---------------------------------------------------------------------------------------------

#[test]
fn rust_and_python_sources_are_not_supported() {
    let root = repository(
        "languages",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
            ),
            ("src/lib.rs", "pub mod lexical;\n"),
            ("src/lexical.rs", "pub fn scan() {}\n"),
            ("py/src/core.py", "def core():\n    return 1\n"),
            ("py/src/user.py", "from src.core import core\n"),
        ],
    );
    for (from, to) in [
        ("src/lexical.rs", "src/text/lexical.rs"),
        ("py/src/core.py", "py/src/pkg/core.py"),
    ] {
        let answer = call(&root, &json!({"from": from, "to": to}));
        assert_eq!(status(&answer), "NOT_SUPPORTED", "{from}: {answer:?}");
        assert!(answer.get("plan").is_none(), "{answer:?}");
        assert!(
            answer
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty()),
            "{answer:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Paths written as text in CI, scripts and docs are surfaced
// ---------------------------------------------------------------------------------------------

#[test]
fn path_references_in_ci_scripts_and_docs_are_reported() {
    let root = repository(
        "text-refs",
        &[
            ("scripts/npm-pack-json.mjs", "export const pack = 1\n"),
            (
                ".github/workflows/ci.yml",
                "jobs:\n  pack:\n    steps:\n      - run: node scripts/npm-pack-json.mjs\n",
            ),
            (
                "package.json",
                "{\n  \"name\": \"fixture\",\n  \"type\": \"module\",\n  \"scripts\": { \"pack\": \"node ./scripts/npm-pack-json.mjs\" }\n}\n",
            ),
            ("tools/release.ps1", "node .\\scripts\\npm-pack-json.mjs\n"),
            (
                "docs/usage.md",
                "Run [the packer](../scripts/npm-pack-json.mjs).\n",
            ),
            (
                "docs/notes.md",
                "Packing runs `node scripts/npm-pack-json.mjs`.\n",
            ),
            (
                "Dockerfile",
                "COPY scripts/npm-pack-json.mjs /app/pack.mjs\n",
            ),
            (
                "scripts/other-npm-pack-json.mjs.txt",
                "unrelated: other/scripts/npm-pack-json.mjs.bak ../../scripts/npm-pack-json.mjs\n",
            ),
        ],
    );
    let answer = call(
        &root,
        &json!({"from": "scripts/npm-pack-json.mjs", "to": "scripts/lib/npm-pack-json.mjs"}),
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let files = uncertain_files(&answer);
    for file in [
        ".github/workflows/ci.yml",
        "package.json",
        "tools/release.ps1",
        "docs/notes.md",
        "Dockerfile",
    ] {
        assert!(
            files.contains(&file.to_owned()),
            "{file} not reported: {answer:?}"
        );
    }
    assert!(
        !files.contains(&"scripts/other-npm-pack-json.mjs.txt".to_owned()),
        "a longer path that only contains the old one is not a reference: {answer:?}"
    );
    // A Markdown link is a structured relative reference, rewritten like an import.
    let importers = format!("{:?}", answer.get("importers"));
    assert!(importers.contains("docs/usage.md"), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// The destination is validated before anything is planned
// ---------------------------------------------------------------------------------------------

const DESTINATIONS: [(&str, &str); 4] = [
    ("scripts/fx/a.mjs", "export const a = 1\n"),
    (
        "scripts/fx/b.mjs",
        "import { a } from './a.mjs'\nexport const b = a\n",
    ),
    ("scripts/fx2/t.mjs", "export const t = 1\n"),
    (
        "scripts/fx2/u.mjs",
        "import { t } from './t.mjs'\nexport const u = t\n",
    ),
];

#[test]
fn an_existing_destination_is_a_conflict() {
    let root = repository("dest-exists", &DESTINATIONS);
    let answer = call(
        &root,
        &json!({"from": "scripts/fx/a.mjs", "to": "scripts/fx/b.mjs"}),
    );
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(answer.get("plan").is_none());
}

#[test]
fn a_destination_outside_the_repository_is_invalid() {
    let root = repository("dest-outside", &DESTINATIONS);
    for to in [
        "../../evil.mjs",
        "/tmp/evil.mjs",
        "C:/evil.mjs",
        "scripts/../../evil.mjs",
    ] {
        let answer = call(&root, &json!({"from": "scripts/fx/a.mjs", "to": to}));
        assert_eq!(status(&answer), "INVALID_ARGS", "{to}: {answer:?}");
    }
    let answer = call(
        &root,
        &json!({"from": "../outside.mjs", "to": "scripts/outside.mjs"}),
    );
    assert_eq!(status(&answer), "INVALID_ARGS", "{answer:?}");
}

#[test]
fn a_directory_destination_keeps_the_file_name() {
    let root = repository("dest-dir", &DESTINATIONS);
    for to in ["scripts/fx2/lib/", "scripts/fx"] {
        let answer = call(&root, &json!({"from": "scripts/fx2/t.mjs", "to": to}));
        assert_eq!(status(&answer), "PLANNED", "{to}: {answer:?}");
        let expected = format!("{}/t.mjs", to.trim_end_matches('/'));
        assert_eq!(
            answer
                .get("move")
                .and_then(|planned| planned.get("to"))
                .and_then(Value::as_str),
            Some(expected.as_str()),
            "{answer:?}"
        );
    }
    move_and_apply(
        &root,
        &json!({"from": "scripts/fx2/t.mjs", "to": "scripts/fx2/lib/"}),
    );
    assert!(root.join("scripts/fx2/lib/t.mjs").is_file());
    assert!(read(&root, "scripts/fx2/u.mjs").contains("'./lib/t.mjs'"));
}

#[test]
fn backslash_separators_are_normalized() {
    let root = repository("dest-backslash", &DESTINATIONS);
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts\\fx2\\t.mjs", "to": "scripts\\fx2\\lib\\t.mjs"}),
    );
    assert_eq!(
        planned
            .get("importers")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "{planned:?}"
    );
    assert!(root.join("scripts/fx2/lib/t.mjs").is_file());
    assert!(read(&root, "scripts/fx2/u.mjs").contains("'./lib/t.mjs'"));
}

#[test]
fn a_case_only_rename_is_not_planned_as_one_step() {
    let root = repository(
        "dest-case",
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
    assert!(answer.get("plan").is_none());
    let steps = answer
        .get("steps")
        .and_then(Value::as_array)
        .expect("steps");
    assert_eq!(steps.len(), 2, "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// The evaluation's adversarial seed, end to end
// ---------------------------------------------------------------------------------------------

#[test]
fn every_form_in_the_adversarial_seed_is_rewritten_or_reported() {
    let root = repository("seed", &SEED);
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/fx/util.mjs", "to": "scripts/fx/core/util.mjs"}),
    );
    // The prose in h and the computed import in o are left and named. The JSDoc type import in
    // g is a path `tsc --checkJs` resolves, so it is rewritten like an import.
    assert_eq!(completeness(&planned), "PARTIAL", "{planned:?}");
    let reported = uncertain_files(&planned);
    for file in ["scripts/fx/h.mjs", "scripts/fx/o.mjs"] {
        assert!(reported.contains(&file.to_owned()), "{file}: {planned:?}");
    }
    let moved = read(&root, "scripts/fx/core/util.mjs");
    assert!(
        !moved.contains("'./dep.mjs'") && !moved.contains("\"./dep.mjs\""),
        "{moved}"
    );
    assert!(!moved.contains("'./data.json'"), "{moved}");
    assert_eq!(moved.matches("../dep.mjs").count(), 4, "{moved}");
    assert_eq!(moved.matches("'../data.json'").count(), 2, "{moved}");
    for (file, expected) in [
        ("scripts/fx/a.mjs", "'./core/util.mjs'"),
        ("scripts/fx/b.mjs", "import('./core/util.mjs')"),
        ("scripts/fx/c.mjs", "\"./core/util.mjs\""),
        ("scripts/fx/d.mjs", "import './core/util.mjs'"),
        ("scripts/fx/e.cjs", "require('./core/util.mjs')"),
        ("scripts/fx/f.mjs", "import(`./core/util.mjs`)"),
        ("scripts/fx/sub/i.mjs", "'../core/util.mjs'"),
        ("scripts/fx/k.mjs", "'./core/util.mjs?v=1'"),
        (
            "scripts/fx/m.mjs",
            "new URL('./core/util.mjs', import.meta.url)",
        ),
        ("scripts/fx/p.ts", "'./core/util.mjs'"),
        ("scripts/fx/q.mjs", "} from './core/util.mjs'"),
        ("scripts/fx/g.mjs", "{import('./core/util.mjs').x}"),
    ] {
        let text = read(&root, file);
        assert!(text.contains(expected), "{file} lacks {expected}: {text}");
    }
    assert!(read(&root, "scripts/fx/c.mjs").starts_with("export * from './core/util.mjs'"));
    assert!(read(&root, "scripts/fx/n.mjs").contains("'./other/util.mjs'"));
}

/// The evaluation's `move_file` seed (`seed.ps1`): every way a script can name `util.mjs`.
const SEED: [(&str, &str); 19] = [
    (
        "scripts/fx/util.mjs",
        "import { dep } from './dep.mjs'\nimport cfg from './data.json' with { type: 'json' }\nexport * from './dep.mjs'\nexport { dep as depAlias } from \"./dep.mjs\"\nexport const x = 1\nexport const name = cfg.name\nexport const dataUrl = new URL('./data.json', import.meta.url)\nexport async function lazy() { return (await import('./dep.mjs')).dep }\nexport function useDep() { return dep }\n",
    ),
    ("scripts/fx/dep.mjs", "export const dep = 'dep'\n"),
    ("scripts/fx/data.json", "{ \"name\": \"fx\" }\n"),
    (
        "scripts/fx/a.mjs",
        "import { x } from './util.mjs'\nexport const a = x\n",
    ),
    (
        "scripts/fx/b.mjs",
        "export async function b() { const m = await import('./util.mjs'); return m.x }\n",
    ),
    (
        "scripts/fx/c.mjs",
        "export * from './util.mjs'\nexport { x as y } from \"./util.mjs\"\n",
    ),
    (
        "scripts/fx/d.mjs",
        "import './util.mjs'\nexport const d = 1\n",
    ),
    (
        "scripts/fx/e.cjs",
        "const u = require('./util.mjs')\nmodule.exports = { e: u.x }\n",
    ),
    (
        "scripts/fx/f.mjs",
        "export async function f() { return (await import(`./util.mjs`)).x }\n",
    ),
    (
        "scripts/fx/g.mjs",
        "/** @typedef {import('./util.mjs').x} X */\nexport const g = 1\n",
    ),
    (
        "scripts/fx/h.mjs",
        "// util.mjs lives at ./util.mjs\nexport const h = 'see ./util.mjs'\n",
    ),
    (
        "scripts/fx/sub/i.mjs",
        "import { x } from '../util.mjs'\nexport const i = x\n",
    ),
    (
        "scripts/fx/k.mjs",
        "import { x } from './util.mjs?v=1'\nexport const k = x\n",
    ),
    (
        "scripts/fx/m.mjs",
        "export const workerUrl = new URL('./util.mjs', import.meta.url)\n",
    ),
    (
        "scripts/fx/n.mjs",
        "import { other } from './other/util.mjs'\nexport const n = other\n",
    ),
    ("scripts/fx/other/util.mjs", "export const other = 1\n"),
    (
        "scripts/fx/o.mjs",
        "export async function o(name) { return import('./' + name + '.mjs') }\n",
    ),
    (
        "scripts/fx/p.ts",
        "import { x } from './util.mjs'\nexport const p: number = x\n",
    ),
    (
        "scripts/fx/q.mjs",
        "import * as U from './util.mjs'\nimport {\n  x,\n  name,\n} from './util.mjs'\nexport const q = [U.x, x, name]\n",
    ),
];

#[test]
fn every_typescript_form_in_the_seed_follows_the_moved_file() {
    let root = repository(
        "seed-ts",
        &[
            (
                "scripts/tsfx/core.ts",
                "export function core(s: string): string { return s.trim() }\nexport type Core = { s: string }\n",
            ),
            (
                "scripts/tsfx/caller.ts",
                "import { core } from './core'\nexport const caller = core(' a ')\n",
            ),
            (
                "scripts/tsfx/esm.ts",
                "import { core } from './core.js'\nexport const esm = core(' b ')\n",
            ),
            (
                "scripts/tsfx/typed.ts",
                "import type { Core } from './core'\nexport type { Core as C2 } from './core'\nexport const typed: Core = { s: 'c' }\n",
            ),
            (
                "scripts/tsfx/explicit.ts",
                "import { core } from './core.ts'\nexport const explicit = core(' d ')\n",
            ),
            (
                "scripts/tsfx/nested/deep.ts",
                "import { core } from '../core'\nexport const deep = core(' e ')\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "scripts/tsfx/core.ts", "to": "scripts/tsfx/lib/core.ts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        planned.get("specifierEdits").and_then(Value::as_u64),
        Some(6),
        "{planned:?}"
    );
    assert!(read(&root, "scripts/tsfx/caller.ts").contains("'./lib/core'"));
    assert!(read(&root, "scripts/tsfx/esm.ts").contains("'./lib/core.js'"));
    assert_eq!(
        read(&root, "scripts/tsfx/typed.ts")
            .matches("'./lib/core'")
            .count(),
        2
    );
    assert!(read(&root, "scripts/tsfx/explicit.ts").contains("'./lib/core.ts'"));
    assert!(read(&root, "scripts/tsfx/nested/deep.ts").contains("'../lib/core'"));
}
