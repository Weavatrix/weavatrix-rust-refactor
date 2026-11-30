//! `this.name(..)` in the class that declares the JavaScript or TypeScript method `name` has the
//! owner as its receiver: inside one of the class's non-static methods or field initializers,
//! through arrow functions and blocks, it is the method, proven by the syntax (`EXTRACTED`), as
//! `self.name()` is in Python and Rust. A `function`, an object-literal method, another class or
//! a static member in between binds `this` to something else, and a subclass's override can
//! answer to it, so those stay unproven.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const PACKAGE: (&str, &str) = ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n");

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-owner-this-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn rename(root: &Path, file: &str, name: &str, new_name: &str) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    let state = engine.state().clone();
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind == weavatrix_rust::NodeKind::Method
                && node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .map_or_else(
            || panic!("{name} in {file} is missing"),
            |node| node.id.as_str().to_owned(),
        );
    RefactorSession::read_only()
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": new_name}),
        )
        .expect("tool")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Each edit as `line:provenance`.
fn edits(answer: &Value) -> Vec<String> {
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
        .map(|edit| {
            format!(
                "{}:{}",
                edit.get("startLine").and_then(Value::as_u64).unwrap_or(0),
                text(&edit, "provenance")
            )
        })
        .collect()
}

#[test]
fn this_calls_inside_the_owning_class_are_proven_and_the_plan_is_complete() {
    let root = fixture(
        "counter",
        &[
            PACKAGE,
            (
                "counter.mjs",
                "export class Counter {\n    tickOnce() {\n        return 1\n    }\n\n    twice() {\n        return this.tickOnce() + this.tickOnce()\n    }\n}\n\nexport const T = new Counter().twice()\n",
            ),
        ],
    );
    let answer = rename(&root, "counter.mjs", "tickOnce", "tick");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(text(&answer, "completeness"), "COMPLETE", "{answer:?}");
    assert_eq!(
        edits(&answer),
        ["2:EXTRACTED", "7:EXTRACTED", "7:EXTRACTED"],
        "{answer:?}"
    );
}

#[test]
fn a_standard_name_called_only_on_this_in_its_class_is_renamed() {
    let root = fixture(
        "app-exit",
        &[
            PACKAGE,
            (
                "app.mjs",
                "export class App {\n    exit() {\n        return 'left'\n    }\n\n    run() {\n        return this.exit()\n    }\n}\n\nexport function quit(code) {\n    if (code > 99) process.exit(0)\n    return new App().run()\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "app.mjs", "exit", "leave");
    assert_eq!(text(&answer, "status"), "PLANNED", "{answer:?}");
    assert_eq!(edits(&answer), ["2:EXTRACTED", "7:EXTRACTED"], "{answer:?}");
}

#[test]
fn arrows_blocks_and_typescript_members_keep_this_and_functions_do_not() {
    let root = fixture(
        "typescript",
        &[
            PACKAGE,
            (
                "src/meter.ts",
                "export class Meter {\n    private readonly onTick = (): number => this.measureNow();\n\n    measureNow(): number {\n        return 1;\n    }\n\n    public all(xs: number[]): number[] {\n        if (xs.length > 0) {\n            return xs.map(() => this.measureNow());\n        }\n        return [];\n    }\n\n    later(): () => number {\n        return function (this: Meter) { return this.measureNow(); };\n    }\n\n    static make(): number {\n        return this.measureNow();\n    }\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "src/meter.ts", "measureNow", "measure");
    let found = edits(&answer);
    for line in ["2:EXTRACTED", "4:EXTRACTED", "10:EXTRACTED"] {
        assert!(found.iter().any(|edit| edit == line), "{line}: {answer:?}");
    }
    assert!(
        !found
            .iter()
            .any(|edit| edit.starts_with("16:EXTRACTED") || edit.starts_with("20:EXTRACTED")),
        "a `function` or a static member binds `this` anew: {answer:?}"
    );
}

#[test]
fn a_subclass_override_keeps_this_calls_unproven() {
    let root = fixture(
        "override",
        &[
            PACKAGE,
            (
                "shape.mjs",
                "export class Shape {\n    areaOf() {\n        return 0\n    }\n\n    describe() {\n        return this.areaOf()\n    }\n}\n\nexport class Square extends Shape {\n    areaOf() {\n        return 4\n    }\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "shape.mjs", "areaOf", "surface");
    assert_ne!(text(&answer, "status"), "PLANNED", "{answer:?}");
}
