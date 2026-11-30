//! A function used as a value — a callback (`xs.map(fn)`, `map(fn, xs)`), a keyword argument
//! (`key=fn`), an object or dict value, an alias (`const g = fn`), an `export { fn }` entry, a
//! component's JSX tag — is the same binding the plan renames in its declaring file and in every
//! file whose import of it the plan renames. A plan never renames that binding on one side only:
//! each such use is renamed with it (read from the file's scopes, `EXTRACTED`), a use a local
//! binding captures is left alone, and a use nothing proves refuses the whole rename.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const PACKAGE: (&str, &str) = ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n");

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-values-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn id_of(state: &RepositoryState, name: &str, file: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind != weavatrix_rust::NodeKind::File
                && node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .map_or_else(
            || panic!("{name} in {file} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

/// Previews the renames — one through `rename_symbol`, several through
/// `rename_related_symbols` — and applies the preview when it issued a token. Returns the root,
/// the preview and the apply answer (`Null` when nothing was applied).
fn rename(
    name: &str,
    files: &[(&str, &str)],
    renames: &[(&str, &str, &str)],
    batch: bool,
) -> (PathBuf, Value, Value) {
    let root = fixture(name, files);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let entries = renames
        .iter()
        .map(|(symbol, file, new_name)| {
            json!({"symbol": id_of(&state, symbol, file), "new_name": *new_name})
        })
        .collect::<Vec<_>>();
    let (tool, mut arguments) = if batch {
        ("rename_related_symbols", json!({"renames": entries}))
    } else {
        (
            "rename_symbol",
            entries.first().cloned().expect("one rename"),
        )
    };
    let preview = session.call(&state, tool, &arguments).expect("tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        return (root, preview, Value::Null);
    };
    if let Some(object) = arguments.as_object_mut() {
        object.insert("mode".to_owned(), json!("apply"));
        object.insert("confirm_token".to_owned(), json!(token));
    }
    let applied = session.call(&state, tool, &arguments).expect("tool");
    assert_eq!(text(&applied, "status"), "APPLIED", "{applied:?}");
    (root, preview, applied)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("readable")
}

/// Every edit's provenance.
fn provenances(answer: &Value) -> Vec<String> {
    answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|file| {
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .map(|edit| text(&edit, "provenance").to_owned())
        .collect()
}

fn complete(answer: &Value) {
    assert_eq!(text(answer, "completeness"), "COMPLETE", "{answer:?}");
    assert!(
        answer
            .get("uncertainReferences")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "{answer:?}"
    );
}

const JS_CORE: &str = "export function dbl(v) {\n    return v * 2\n}\n\nexport function all(xs) {\n    return xs.map(dbl)\n}\n\nexport const HANDLERS = { run: dbl }\n";
const JS_USE: &str =
    "import { dbl, all } from './core.mjs'\nconsole.log('USE', [1].map(dbl), all([2]))\n";

#[test]
fn javascript_callbacks_and_object_values_are_renamed_with_the_binding() {
    let (root, preview, applied) = rename(
        "js-values",
        &[PACKAGE, ("core.mjs", JS_CORE), ("use.mjs", JS_USE)],
        &[("dbl", "core.mjs", "twice")],
        false,
    );
    assert_eq!(text(&preview, "status"), "PLANNED", "{preview:?}");
    complete(&preview);
    assert!(
        provenances(&preview)
            .iter()
            .all(|provenance| provenance != "LEXICAL_EXACT"),
        "{preview:?}"
    );
    assert_eq!(text(&applied, "completeness"), "COMPLETE", "{applied:?}");
    assert_eq!(
        read(&root, "core.mjs"),
        JS_CORE.replace("dbl", "twice"),
        "{preview:?}"
    );
    assert_eq!(read(&root, "use.mjs"), JS_USE.replace("dbl", "twice"));
}

#[test]
fn a_batch_renames_the_same_value_uses() {
    let (root, preview, applied) = rename(
        "js-values-batch",
        &[PACKAGE, ("core.mjs", JS_CORE), ("use.mjs", JS_USE)],
        &[("dbl", "core.mjs", "twice"), ("all", "core.mjs", "every")],
        true,
    );
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    complete(&preview);
    assert_eq!(text(&applied, "completeness"), "COMPLETE", "{applied:?}");
    assert_eq!(
        read(&root, "use.mjs"),
        "import { twice, every } from './core.mjs'\nconsole.log('USE', [1].map(twice), every([2]))\n"
    );
}

const PY_CORE: &str = "def dbl(v):\n    return v * 2\n\n\ndef all_(xs):\n    return list(map(dbl, xs))\n\n\nHANDLERS = {\"run\": dbl}\nSORTED = sorted([3, 1], key=dbl)\n";
const PY_USE: &str = "from pkg.core import dbl, all_\n\nf = dbl\nprint(\"USE\", list(map(dbl, [1])), all_([2]), f(3))\n";

#[test]
fn python_map_arguments_dict_values_keywords_and_aliases_are_renamed() {
    let (root, preview, _) = rename(
        "py-values",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", PY_CORE),
            ("pkg/use.py", PY_USE),
        ],
        &[("dbl", "pkg/core.py", "twice")],
        false,
    );
    assert_eq!(text(&preview, "status"), "PLANNED", "{preview:?}");
    complete(&preview);
    assert_eq!(read(&root, "pkg/core.py"), PY_CORE.replace("dbl", "twice"));
    assert_eq!(read(&root, "pkg/use.py"), PY_USE.replace("dbl", "twice"));
}

#[test]
fn crlf_files_are_renamed_the_same_way() {
    let core = JS_CORE.replace('\n', "\r\n");
    let consumer = JS_USE.replace('\n', "\r\n");
    let py_core = PY_CORE.replace('\n', "\r\n");
    let py_use = PY_USE.replace('\n', "\r\n");
    let (root, preview, _) = rename(
        "crlf-values",
        &[
            PACKAGE,
            ("core.mjs", &core),
            ("use.mjs", &consumer),
            ("pkg/__init__.py", ""),
            ("pkg/core.py", &py_core),
            ("pkg/use.py", &py_use),
        ],
        &[
            ("dbl", "core.mjs", "twice"),
            ("dbl", "pkg/core.py", "twice"),
        ],
        true,
    );
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    assert_eq!(read(&root, "use.mjs"), consumer.replace("dbl", "twice"));
    assert_eq!(read(&root, "pkg/use.py"), py_use.replace("dbl", "twice"));
    assert_eq!(read(&root, "pkg/core.py"), py_core.replace("dbl", "twice"));
}

#[test]
fn a_local_function_passed_as_a_value_beside_its_call_is_renamed() {
    let js = "function inc(v) {\n    return v + 1\n}\n\nexport const LOCAL = [1, 2].map(inc).concat([inc(5)])\n";
    let py = "def inc(v):\n    return v + 1\n\n\nLOCAL = list(map(inc, [1, 2])) + [inc(5)]\n";
    let (root, preview, _) = rename(
        "local-values",
        &[PACKAGE, ("lib.mjs", js), ("lib.py", py)],
        &[("inc", "lib.mjs", "bump"), ("inc", "lib.py", "bump")],
        true,
    );
    complete(&preview);
    assert_eq!(read(&root, "lib.mjs"), js.replace("inc", "bump"));
    assert_eq!(read(&root, "lib.py"), py.replace("inc", "bump"));
}

#[test]
fn typescript_value_uses_are_renamed() {
    let lib = "export function cube(v: number): number {\n    return v * v * v\n}\n\nexport const T = [2].map(cube)\n";
    let app = "import { cube, T } from './tlib.ts'\nconst pick: (v: number) => number = cube\nconsole.log('TAPP', cube(2), [3].map(cube), T, pick)\n";
    let (root, preview, _) = rename(
        "ts-values",
        &[PACKAGE, ("tlib.ts", lib), ("tapp.ts", app)],
        &[("cube", "tlib.ts", "cubed")],
        false,
    );
    complete(&preview);
    assert_eq!(read(&root, "tlib.ts"), lib.replace("cube", "cubed"));
    assert_eq!(read(&root, "tapp.ts"), app.replace("cube", "cubed"));
}

#[test]
fn a_local_binding_of_the_name_keeps_its_own_uses() {
    let consumer = "import { dbl } from './core.mjs'\n\nexport function apply(dbl, xs) {\n    return xs.map(dbl)\n}\n\nexport const each = (xs) => xs.map((dbl) => dbl + 1)\nexport function block() {\n    {\n        const dbl = 3\n        console.log(dbl)\n    }\n    return [2].map(dbl)\n}\nexport const top = { run: dbl }\n";
    let expected = "import { twice } from './core.mjs'\n\nexport function apply(dbl, xs) {\n    return xs.map(dbl)\n}\n\nexport const each = (xs) => xs.map((dbl) => dbl + 1)\nexport function block() {\n    {\n        const dbl = 3\n        console.log(dbl)\n    }\n    return [2].map(twice)\n}\nexport const top = { run: twice }\n";
    let python = "from pkg.core import dbl\n\n\ndef apply(dbl, xs):\n    return list(map(dbl, xs))\n\n\ndef nested():\n    def dbl(x):\n        return x\n    return dbl(1)\n\n\nVALUES = [dbl for dbl in range(2)] + [dbl(3)]\n";
    let python_expected = "from pkg.core import twice\n\n\ndef apply(dbl, xs):\n    return list(map(dbl, xs))\n\n\ndef nested():\n    def dbl(x):\n        return x\n    return dbl(1)\n\n\nVALUES = [dbl for dbl in range(2)] + [twice(3)]\n";
    let (root, preview, _) = rename(
        "shadowed-values",
        &[
            PACKAGE,
            ("core.mjs", JS_CORE),
            ("use.mjs", consumer),
            ("pkg/__init__.py", ""),
            ("pkg/core.py", PY_CORE),
            ("pkg/shadow.py", python),
        ],
        &[
            ("dbl", "core.mjs", "twice"),
            ("dbl", "pkg/core.py", "twice"),
        ],
        true,
    );
    assert_eq!(text(&preview, "status"), "PREVIEW_OK", "{preview:?}");
    complete(&preview);
    assert_eq!(read(&root, "use.mjs"), expected);
    assert_eq!(read(&root, "pkg/shadow.py"), python_expected);
}

#[test]
fn a_python_function_local_import_of_another_module_keeps_its_calls() {
    let consumer = "from rcpkg.core import loc\n\n\ndef top():\n    return loc(1)\n\n\ndef local():\n    from rcpkg.other import loc\n\n    return loc(1)\n";
    let (root, preview, _) = rename(
        "local-import",
        &[
            ("rcpkg/__init__.py", ""),
            ("rcpkg/core.py", "def loc(x):\n    return x + 1\n"),
            ("rcpkg/other.py", "def loc(x):\n    return x + 1000\n"),
            ("rcpkg/v4_local.py", consumer),
        ],
        &[("loc", "rcpkg/core.py", "loc_core")],
        false,
    );
    assert_eq!(text(&preview, "status"), "PLANNED", "{preview:?}");
    assert_eq!(
        read(&root, "rcpkg/v4_local.py"),
        "from rcpkg.core import loc_core\n\n\ndef top():\n    return loc_core(1)\n\n\ndef local():\n    from rcpkg.other import loc\n\n    return loc(1)\n"
    );
    assert_eq!(
        read(&root, "rcpkg/other.py"),
        "def loc(x):\n    return x + 1000\n"
    );
}

#[test]
fn an_alias_and_a_local_export_list_are_renamed_and_a_re_export_follows() {
    let core = "function dbl(v) {\n    return v * 2\n}\n\nconst g = dbl\nexport { dbl, g }\n";
    let barrel = "export { dbl } from './core.mjs'\n";
    let consumer = "import { dbl } from './barrel.mjs'\nexport const r = [1].map(dbl)\n";
    let (root, preview, _) = rename(
        "alias-export",
        &[
            PACKAGE,
            ("core.mjs", core),
            ("barrel.mjs", barrel),
            ("use.mjs", consumer),
        ],
        &[("dbl", "core.mjs", "twice")],
        false,
    );
    assert_eq!(text(&preview, "status"), "PLANNED", "{preview:?}");
    assert_eq!(read(&root, "core.mjs"), core.replace("dbl", "twice"));
    assert_eq!(read(&root, "barrel.mjs"), barrel.replace("dbl", "twice"));
    assert_eq!(read(&root, "use.mjs"), consumer.replace("dbl", "twice"));
}

#[test]
fn a_python_module_namespace_member_used_as_a_value_is_renamed() {
    let lib = "def sq(v):\n    return v * v\n";
    let app = "from pkg2 import lib\nimport pkg2.lib as other\n\nprint(lib.sq(5), list(map(lib.sq, [6])), other.sq(2))\n";
    let (root, preview, _) = rename(
        "py-namespace",
        &[
            ("pkg2/__init__.py", ""),
            ("pkg2/lib.py", lib),
            ("pkg2/app.py", app),
        ],
        &[("sq", "pkg2/lib.py", "square")],
        false,
    );
    assert_eq!(text(&preview, "status"), "PLANNED", "{preview:?}");
    complete(&preview);
    assert_eq!(read(&root, "pkg2/app.py"), app.replace(".sq", ".square"));
}

#[test]
fn a_component_tag_is_renamed_with_its_import() {
    let card = "export function Card({ children }) {\n  return <div className=\"card\">{children}</div>\n}\n";
    let app = "import { Card } from './card.jsx'\n\nexport function App({ label }) {\n  return (\n    <Card title={label}>\n      <Card.Body onClick={() => Card(label)} />\n    </Card>\n  )\n}\n";
    let (root, preview, _) = rename(
        "jsx-tag",
        &[PACKAGE, ("src/card.jsx", card), ("src/app.jsx", app)],
        &[("Card", "src/card.jsx", "Panel")],
        false,
    );
    complete(&preview);
    assert_eq!(read(&root, "src/app.jsx"), app.replace("Card", "Panel"));
}

#[test]
fn a_use_no_scope_proves_refuses_the_whole_rename() {
    let consumer = "import { dbl } from './core.mjs'\n\nexport function reset(o) {\n    ({ dbl } = o)\n    return dbl\n}\nexport const r = [1].map(dbl)\n";
    for batch in [false, true] {
        let (root, preview, applied) = rename(
            &format!("unproven-{batch}"),
            &[PACKAGE, ("core.mjs", JS_CORE), ("use.mjs", consumer)],
            &[("dbl", "core.mjs", "twice")],
            batch,
        );
        assert_eq!(text(&preview, "status"), "BLOCKED", "{preview:?}");
        assert!(applied.is_null(), "{applied:?}");
        let refusal = if batch {
            preview.get("cause").cloned().unwrap_or_default()
        } else {
            preview.clone()
        };
        let listed = refusal
            .get("unrenamedUses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            listed.iter().any(|entry| text(entry, "file") == "use.mjs"
                && entry.get("line").and_then(Value::as_u64) == Some(4)),
            "{preview:?}"
        );
        assert_eq!(read(&root, "use.mjs"), consumer, "nothing is written");
        assert_eq!(read(&root, "core.mjs"), JS_CORE, "nothing is written");
    }
}

#[test]
fn a_python_name_bound_again_in_a_case_pattern_refuses_the_rename() {
    let consumer = "from pkg.core import dbl\n\n\ndef pick(value):\n    match value:\n        case dbl:\n            return dbl\n\n\nOUT = list(map(dbl, [1]))\n";
    let (root, preview, _) = rename(
        "py-case",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/core.py", PY_CORE),
            ("pkg/use.py", consumer),
        ],
        &[("dbl", "pkg/core.py", "twice")],
        false,
    );
    assert_eq!(text(&preview, "status"), "BLOCKED", "{preview:?}");
    assert_eq!(read(&root, "pkg/use.py"), consumer);
}

#[test]
fn a_label_and_its_break_and_continue_stay_while_the_function_is_renamed() {
    let core = "export function dbl(v) {\n    return v * 2\n}\n\nexport function scan() {\n    dbl: for (const i of [1]) {\n        break dbl\n    }\n    outer:\n    for (const j of [1, 2]) {\n        for (;;) { continue outer }\n    }\n    return [1].map(dbl)\n}\n";
    let (root, preview, _) = rename(
        "js-labels",
        &[PACKAGE, ("core.mjs", core)],
        &[("dbl", "core.mjs", "twice")],
        false,
    );
    complete(&preview);
    let after = read(&root, "core.mjs");
    assert!(
        after.contains("dbl: for (const i of [1]) {\n        break dbl\n"),
        "{after}"
    );
    assert!(after.contains("export function twice(v)"), "{after}");
    assert!(after.contains("[1].map(twice)"), "{after}");
}
