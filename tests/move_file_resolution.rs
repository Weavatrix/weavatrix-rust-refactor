//! `move_file` names a reference only when a resolver would find the moved file for it, and
//! never calls a plan `COMPLETE` over a reference it could not read.
//!
//! Each test is one way the adversarial verification of the first `move_file` repair found a
//! plan labelled `COMPLETE` that broke the tree, or a needless or wrong label: a sibling that
//! answers a specifier first, a `.js` file beside its `.ts`, a `from` in another case, a JSX
//! apostrophe, a Sass partial, a Latin-1 importer, a generic runner call, script-relative paths
//! in shell scripts, a bare `path.join(__dirname, ...)` name, a UTF-16 script, a self-relative
//! URL, a `JSDoc` type import, Windows-invalid names, string operations on `'.'`, and `NO_CHANGE`
//! for a missing file.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-mfres-{}-{name}", std::process::id()));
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

fn importers(value: &Value) -> Vec<String> {
    value
        .get("importers")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The files the answer's uncertain references name.
fn uncertain_files(value: &Value) -> Vec<String> {
    value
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

fn call(root: &Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "move_file", arguments)
        .expect("declared tool")
}

/// Plans, previews and applies a move, and returns the planning answer.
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
    fs::read_to_string(root.join(path)).unwrap_or_default()
}

/// `./Button` names `Button.jsx`, which a resolver finds first, not the `Button.css` beside it;
/// `./lib` names `lib.js` before `lib/index.js`.
#[test]
fn a_sibling_found_first_is_what_the_specifier_names() {
    let root = repository(
        "stem-sibling",
        &[
            (
                "src/Button.jsx",
                "import './Button.css'\nexport const Button = () => null\n",
            ),
            ("src/Button.css", ".b { color: red }\n"),
            (
                "src/App.jsx",
                "import { Button } from './Button'\nexport const App = Button\n",
            ),
            ("src/lib.js", "export const x = 'file'\n"),
            ("src/lib/index.js", "export const x = 'dir'\n"),
            ("src/main.cjs", "const { x } = require('./lib')\n"),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/Button.css", "to": "src/styles/Button.css"}),
    );
    assert_eq!(importers(&planned), ["src/Button.jsx"], "{planned:?}");
    assert!(read(&root, "src/App.jsx").contains("from './Button'"));
    assert!(read(&root, "src/Button.jsx").contains("import './styles/Button.css'"));
    let answer = call(
        &root,
        &json!({"from": "src/lib/index.js", "to": "src/core/index.js"}),
    );
    assert!(
        !importers(&answer).contains(&"src/main.cjs".to_owned()),
        "'./lib' resolves to lib.js, not lib/index.js: {answer:?}"
    );
    move_and_apply(
        &root,
        &json!({"from": "src/lib.js", "to": "src/util/lib.js"}),
    );
    assert!(read(&root, "src/main.cjs").contains("require('./util/lib')"));
}

/// `./core.js` beside both `core.js` and `core.ts` names `core.js` at run time and `core.ts` for
/// TypeScript: neither reading is proven, so it is reported.
#[test]
fn a_js_specifier_with_both_files_present_is_reported() {
    let root = repository(
        "alias-existing",
        &[
            ("s/core.ts", "export const core = 1\n"),
            ("s/core.js", "export const core = 2\n"),
            (
                "s/a.js",
                "import { core } from './core.js'\nexport const a = core\n",
            ),
        ],
    );
    let answer = call(&root, &json!({"from": "s/core.ts", "to": "s/lib/core.ts"}));
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(importers(&answer).is_empty(), "{answer:?}");
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(uncertain_files(&answer).contains(&"s/a.js".to_owned()));
}

/// A rewritten path is checked against the tree after the move: `./lib/core` would find a
/// `lib/core.js` that is already there.
#[test]
fn a_rewrite_that_another_file_would_answer_is_reported() {
    let root = repository(
        "shadowed",
        &[
            ("s/core.ts", "export const core = 1\n"),
            ("s/lib/core.js", "export const core = 2\n"),
            (
                "s/a.ts",
                "import { core } from './core'\nexport const a = core\n",
            ),
        ],
    );
    let answer = call(&root, &json!({"from": "s/core.ts", "to": "s/lib/core.ts"}));
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(uncertain_files(&answer).contains(&"s/a.ts".to_owned()));
}

/// On a case-insensitive file system `Scripts/FX2/T.mjs` opens `scripts/fx2/t.mjs`; the move
/// reads it as that, so its importer is found and rewritten.
#[cfg(windows)]
#[test]
fn a_from_written_in_another_case_takes_its_case_on_disk() {
    let root = repository(
        "from-case",
        &[
            ("scripts/fx2/t.mjs", "export const t = 1\n"),
            (
                "scripts/fx2/u.mjs",
                "import { t } from './t.mjs'\nexport const u = t\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "Scripts/FX2/T.mjs", "to": "SCRIPTS/fx2/lib/t.mjs"}),
    );
    assert_eq!(importers(&planned), ["scripts/fx2/u.mjs"], "{planned:?}");
    assert_eq!(
        planned
            .get("move")
            .and_then(|moved| moved.get("to"))
            .and_then(Value::as_str),
        Some("scripts/fx2/lib/t.mjs"),
        "an existing directory keeps its case on disk: {planned:?}"
    );
    assert!(read(&root, "scripts/fx2/u.mjs").contains("'./lib/t.mjs'"));
    assert!(root.join("scripts/fx2/lib/t.mjs").is_file());
}

/// An apostrophe in JSX text is no string: the lazy import after it is still read.
#[test]
fn a_jsx_apostrophe_does_not_hide_a_later_import() {
    let root = repository(
        "jsx-quote",
        &[
            (
                "src/Core.jsx",
                "export default function Core() { return null }\n",
            ),
            (
                "src/App.jsx",
                "import { lazy } from 'react'\nexport const Note = () => <p>Don't panic</p>\nexport const Core = lazy(() => import('./Core'))\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/Core.jsx", "to": "src/lib/Core.jsx"}),
    );
    assert_eq!(importers(&planned), ["src/App.jsx"], "{planned:?}");
    assert!(read(&root, "src/App.jsx").contains("import('./lib/Core')"));
    assert!(read(&root, "src/App.jsx").contains("<p>Don't panic</p>"));
}

/// `@use 'variables'` names the partial `_variables.scss`; the rewrite keeps that form.
#[test]
fn a_sass_partial_follows_in_the_form_it_was_written() {
    let root = repository(
        "sass-partial",
        &[
            ("styles/_variables.scss", "$red: red;\n"),
            (
                "styles/main.scss",
                "@use 'variables';\n@import 'variables.scss';\n.a { color: variables.$red; }\n",
            ),
            ("styles/theme.scss", "@use 'abstracts/variables';\n"),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "styles/_variables.scss", "to": "styles/base/_variables.scss"}),
    );
    assert_eq!(importers(&planned), ["styles/main.scss"], "{planned:?}");
    let main = read(&root, "styles/main.scss");
    assert!(main.contains("@use 'base/variables';"), "{main}");
    assert!(main.contains("@import 'base/variables.scss';"), "{main}");
    // `abstracts/variables` resolves to nothing beside it: a load path may give it the partial.
    assert_eq!(completeness(&planned), "PARTIAL", "{planned:?}");
    assert!(uncertain_files(&planned).contains(&"styles/theme.scss".to_owned()));
}

/// A Latin-1 importer cannot be edited, but its reference is read and reported.
#[test]
fn a_non_utf8_importer_is_reported() {
    let root = repository("latin1", &[("src/core.js", "export const v = 1\n")]);
    let mut bytes = b"// \xA9 2020 legacy\n".to_vec();
    bytes.extend_from_slice(b"import { v } from './core'\nexport const w = v\n");
    fs::write(root.join("src/legacy.js"), bytes).expect("latin1 importer");
    let answer = call(
        &root,
        &json!({"from": "src/core.js", "to": "src/lib/core.js"}),
    );
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(
        uncertain_files(&answer).contains(&"src/legacy.js".to_owned()),
        "{answer:?}"
    );
    assert!(importers(&answer).is_empty(), "{answer:?}");
}

/// `vi.importActual<T>('./dep')` is a runner call: both its type query and its runtime path are
/// rebased when the test file moves.
#[test]
fn a_generic_runner_call_in_the_moved_file_is_rebased() {
    let root = repository(
        "generic-runner",
        &[
            ("s/dep.ts", "export const dep = 1\n"),
            (
                "s/a.test.ts",
                "import { vi } from 'vitest'\nexport const actual = await vi.importActual<typeof import('./dep')>('./dep')\nexport const other = jest.requireActual<Map<string, Array<number>>>('./dep')\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "s/a.test.ts", "to": "s/deep/a.test.ts"}),
    );
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    let moved = read(&root, "s/deep/a.test.ts");
    assert_eq!(moved.matches("'../dep'").count(), 3, "{moved}");
    assert!(!moved.contains("'./dep'"), "{moved}");
}

/// `$PSScriptRoot\..\scripts\pack.mjs` and `$(dirname "$0")/../scripts/pack.mjs` name the moved
/// file relative to the script.
#[test]
fn script_directory_relative_paths_are_reported() {
    for (name, script, text) in [
        (
            "ps1",
            "tools/release.ps1",
            "node \"$PSScriptRoot\\..\\scripts\\pack.mjs\"\n",
        ),
        (
            "sh",
            "tools/release.sh",
            "#!/bin/sh\nnode \"$(dirname \"$0\")/../scripts/pack.mjs\"\n",
        ),
        (
            "cmd",
            "tools/release.cmd",
            "@echo off\r\nnode %~dp0..\\scripts\\pack.mjs\r\n",
        ),
    ] {
        let root = repository(
            &format!("script-dir-{name}"),
            &[("scripts/pack.mjs", "export const p = 1\n"), (script, text)],
        );
        let answer = call(
            &root,
            &json!({"from": "scripts/pack.mjs", "to": "scripts/lib/pack.mjs"}),
        );
        assert_eq!(completeness(&answer), "PARTIAL", "{script}: {answer:?}");
        assert!(
            uncertain_files(&answer).contains(&script.to_owned()),
            "{script}: {answer:?}"
        );
    }
}

/// `path.join(__dirname, 'worker.js')` beside the moved file names it by its bare name.
#[test]
fn a_bare_name_beside_the_moved_file_is_reported() {
    let root = repository(
        "path-join",
        &[
            ("src/worker.js", "export const w = 1\n"),
            (
                "src/pool.cjs",
                "const path = require('path')\nconst { Worker } = require('worker_threads')\nmodule.exports = new Worker(path.join(__dirname, 'worker.js'))\n",
            ),
            (
                "src/spawn.cjs",
                "module.exports = () => require('child_process').fork(__dirname + '/worker.js')\n",
            ),
        ],
    );
    let answer = call(
        &root,
        &json!({"from": "src/worker.js", "to": "src/lib/worker.js"}),
    );
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    let files = uncertain_files(&answer);
    for file in ["src/pool.cjs", "src/spawn.cjs"] {
        assert!(files.contains(&file.to_owned()), "{file}: {answer:?}");
    }
}

/// A UTF-16 script (Windows `PowerShell` 5.1's default encoding) is searched, not skipped as
/// binary.
#[test]
fn a_utf16_text_file_is_searched() {
    let root = repository("utf16", &[("scripts/pack.mjs", "export const p = 1\n")]);
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "node scripts\\pack.mjs\r\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::create_dir_all(root.join("tools")).expect("tools");
    fs::write(root.join("tools/release.ps1"), bytes).expect("utf16 script");
    let answer = call(
        &root,
        &json!({"from": "scripts/pack.mjs", "to": "scripts/lib/pack.mjs"}),
    );
    assert_eq!(completeness(&answer), "PARTIAL", "{answer:?}");
    assert!(uncertain_files(&answer).contains(&"tools/release.ps1".to_owned()));
}

/// `new URL('#main', import.meta.url)` names the file itself, wherever it is.
#[test]
fn a_self_relative_url_is_left_alone() {
    let root = repository(
        "self-url",
        &[(
            "s/t.mjs",
            "export const self = new URL('#main', import.meta.url)\nexport const q = new URL('?v=1', import.meta.url)\n",
        )],
    );
    let planned = move_and_apply(&root, &json!({"from": "s/t.mjs", "to": "s/lib/t.mjs"}));
    assert_eq!(completeness(&planned), "COMPLETE", "{planned:?}");
    assert_eq!(
        planned.get("specifierEdits").and_then(Value::as_u64),
        Some(0)
    );
    let moved = read(&root, "s/lib/t.mjs");
    assert!(
        moved.contains("new URL('#main', import.meta.url)")
            && moved.contains("new URL('?v=1', import.meta.url)"),
        "{moved}"
    );
}

/// A `JSDoc` type import and a triple-slash reference are paths `tsc` resolves: both follow the
/// moved file, extensionless included.
#[test]
fn type_imports_in_comments_follow_the_moved_file() {
    let root = repository(
        "jsdoc",
        &[
            ("src/core.js", "export const v = 1\n"),
            (
                "src/a.js",
                "/** @type {import('./core').V} */\nexport const a = 1\n",
            ),
            ("src/types.d.ts", "declare const g: number\n"),
            (
                "src/b.ts",
                "/// <reference path=\"./types.d.ts\" />\nexport const b = 1\n",
            ),
        ],
    );
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/core.js", "to": "src/lib/core.js"}),
    );
    assert_eq!(importers(&planned), ["src/a.js"], "{planned:?}");
    assert!(read(&root, "src/a.js").contains("{import('./lib/core').V}"));
    let planned = move_and_apply(
        &root,
        &json!({"from": "src/types.d.ts", "to": "src/lib/types.d.ts"}),
    );
    assert_eq!(importers(&planned), ["src/b.ts"], "{planned:?}");
    assert!(read(&root, "src/b.ts").contains("path=\"./lib/types.d.ts\""));
}

/// A name Windows refuses is refused before planning, not after preview.
#[test]
fn windows_invalid_characters_are_refused_up_front() {
    let root = repository("bad-chars", &[("scripts/fx/a.mjs", "export const a = 1\n")]);
    for to in [
        "scripts/fx/a<b.mjs",
        "scripts/fx/a>b.mjs",
        "scripts/fx/a?.mjs",
        "scripts/fx/a*.mjs",
        "scripts/fx/a|b.mjs",
        "scripts/fx/a\"b.mjs",
    ] {
        let answer = call(&root, &json!({"from": "scripts/fx/a.mjs", "to": to}));
        assert_eq!(status(&answer), "INVALID_ARGS", "{to}: {answer:?}");
    }
}

/// `n.split('.')` and `p.startsWith('./')` in the moved file are string operations, not paths.
#[test]
fn dot_strings_in_the_moved_file_are_not_paths() {
    let root = repository(
        "dot-strings",
        &[(
            "s/t.mjs",
            "export const ext = (n) => n.split('.').pop()\nexport const rel = (p) => p.startsWith('./') || p.startsWith('../')\n",
        )],
    );
    let answer = call(&root, &json!({"from": "s/t.mjs", "to": "s/lib/t.mjs"}));
    assert_eq!(completeness(&answer), "COMPLETE", "{answer:?}");
}

/// A path that does not exist is unavailable, even when `from` and `to` are the same.
#[test]
fn a_missing_file_is_unavailable_even_when_it_would_not_move() {
    let root = repository("no-change", &[("src/a.js", "export const a = 1\n")]);
    let answer = call(
        &root,
        &json!({"from": "src/absent.js", "to": "src/absent.js"}),
    );
    assert_eq!(status(&answer), "SOURCE_UNAVAILABLE", "{answer:?}");
    let answer = call(&root, &json!({"from": "src/a.js", "to": "src/a.js"}));
    assert_eq!(status(&answer), "NO_CHANGE", "{answer:?}");
}
