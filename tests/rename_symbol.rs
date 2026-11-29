//! `rename_symbol` on a real tree, including the shadow trap.
//!
//! The trap is the whole point: two files declare the same name, and only one of them is the
//! target. A find-replace renames both and silently breaks the other. Renaming a *symbol* means
//! the second one is left alone and reported, not edited.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-rename-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A plan whose only open sites are method calls renamed by the method's name alone. Such a call
/// is `LEXICAL_EXACT`, so the evidence labels keep the plan `PARTIAL`, warn
/// `METHOD_CALLS_MATCHED_BY_UNIQUE_NAME` and list each of those calls; nothing else is open.
fn open_only_for_calls_by_name(answer: &Value) -> bool {
    let listed = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let open = listed("uncertainReferences");
    answer.get("completeness").and_then(Value::as_str) == Some("PARTIAL")
        && listed("warnings")
            .iter()
            .any(|warning| warning.as_str() == Some("METHOD_CALLS_MATCHED_BY_UNIQUE_NAME"))
        && !open.is_empty()
        && open.iter().all(|entry| {
            entry.get("kind").and_then(Value::as_str) == Some("METHOD_CALL_MATCHED_BY_NAME")
        })
}
fn call(root: &std::path::Path, arguments: &Value) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(engine.state(), "rename_symbol", arguments)
        .expect("declared tool")
}

/// `core::resolve_target` is used by `caller`; `local` declares an unrelated function with the
/// same name that nothing outside it uses.
const FILES: [(&str, &str); 4] = [
    (
        "src/lib.rs",
        "pub mod core;\npub mod caller;\npub mod local;\n",
    ),
    (
        "src/core.rs",
        "pub fn resolve_target(value: u32) -> u32 {\n    value + 1\n}\n",
    ),
    (
        "src/caller.rs",
        "use crate::core::resolve_target;\n\npub fn run() -> u32 {\n    resolve_target(1)\n}\n",
    ),
    (
        "src/local.rs",
        "fn resolve_target(node: u32) -> u32 {\n    node\n}\n\npub fn pick() -> u32 {\n    resolve_target(2)\n}\n",
    ),
];

#[test]
fn a_missing_argument_is_invalid_args() {
    let root = repository("args", &FILES);
    assert_eq!(
        status(&call(&root, &json!({"symbol": "resolve_target"}))),
        "INVALID_ARGS"
    );
}

#[test]
fn an_invalid_new_name_is_refused_before_anything_is_planned() {
    let root = repository("badname", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let id = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
        .expect("resolve_target is in the graph");
    let answer = call(&root, &json!({"symbol": id, "new_name": "not a name"}));
    assert_eq!(status(&answer), "INVALID_NEW_NAME", "{answer:?}");
}

#[test]
fn renaming_to_the_same_name_is_no_change() {
    let root = repository("same", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| node.label.starts_with("resolve_target"))
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let answer = call(&root, &json!({"symbol": id, "new_name": "resolve_target"}));
    assert_eq!(status(&answer), "NO_CHANGE");
}

#[test]
fn an_ambiguous_name_is_refused_rather_than_renaming_the_wrong_one() {
    // Two declarations share this label, so the bare name must not resolve to either.
    let root = repository("ambiguous", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "resolve_target", "new_name": "locate_target"}),
    );
    assert_eq!(
        status(&answer),
        "NOT_FOUND",
        "an ambiguous label must not pick a declaration: {answer:?}"
    );
}

#[test]
fn the_declaration_and_its_proven_call_sites_are_renamed() {
    let root = repository("sites", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let answer = call(&root, &json!({"symbol": id, "new_name": "locate_target"}));
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    // The shadow in local.rs is another symbol's declaration and a call the graph resolves to
    // it, so nothing in the repository is left unexplained: completeness follows that evidence.
    let unexplained_code = answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("kind").and_then(Value::as_str) == Some("UNPROVEN_OCCURRENCE")
            })
        });
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some(if unexplained_code {
            "PARTIAL"
        } else {
            "COMPLETE"
        }),
        "completeness must follow the repository net: {answer:?}"
    );
    let files = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .expect("files");
    let touched = files
        .iter()
        .filter_map(|file| file.get("path").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(
        touched.contains(&"src/core.rs"),
        "the declaration must be renamed: {touched:?}"
    );
    assert!(
        !touched.contains(&"src/local.rs"),
        "the unrelated same-named declaration must not be touched: {touched:?}"
    );
}

#[test]
fn applying_the_plan_leaves_the_shadowed_declaration_untouched() {
    let root = repository("apply", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let session = RefactorSession::new(true);
    let state = engine.state().clone();
    let Some(id) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };

    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id.clone(), "new_name": "locate_target"}),
        )
        .expect("declared tool");
    if status(&planned) != "PLANNED" {
        return;
    }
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

    let core = fs::read_to_string(root.join("src/core.rs")).expect("core");
    assert!(core.contains("locate_target"), "got {core:?}");
    let local = fs::read_to_string(root.join("src/local.rs")).expect("local");
    assert!(
        local.contains("resolve_target") && !local.contains("locate_target"),
        "the shadowed declaration must survive intact, got {local:?}"
    );
}

/// The refusal for an ambiguous bare name carries the candidate ids, so disambiguation costs
/// zero extra calls — the agent picks from the refusal instead of running a graph query.
#[test]
fn an_ambiguous_refusal_names_its_candidates() {
    let root = repository("candidates", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "resolve_target", "new_name": "locate_target"}),
    );
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    let candidates = answer
        .get("candidates")
        .and_then(Value::as_array)
        .expect("candidates");
    assert!(
        candidates.len() >= 2,
        "both same-named declarations have to be offered: {candidates:?}"
    );
    assert!(
        candidates
            .iter()
            .filter_map(Value::as_str)
            .any(|id| id.contains("core.rs")),
        "{candidates:?}"
    );
}

/// The contract has no ambiguity status, so the `NOT_FOUND` for a name several symbols carry says
/// so in a field an agent can branch on, apart from a name that matches nothing.
#[test]
fn an_ambiguous_refusal_is_marked_ambiguous() {
    let root = repository("ambiguous-flag", &FILES);
    let answer = call(
        &root,
        &json!({"symbol": "resolve_target", "new_name": "locate_target"}),
    );
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert_eq!(
        answer.get("ambiguous").and_then(Value::as_bool),
        Some(true),
        "{answer:?}"
    );
    let missing = call(
        &root,
        &json!({"symbol": "no_such_symbol", "new_name": "locate_target"}),
    );
    assert_eq!(status(&missing), "NOT_FOUND", "{missing:?}");
    assert_ne!(
        missing.get("ambiguous").and_then(Value::as_bool),
        Some(true),
        "{missing:?}"
    );
}

/// An id whose position is off — another language's column convention, a stale line — names no
/// node. The refusal offers the same-named declarations of that file instead of nothing.
#[test]
fn an_id_with_the_wrong_position_offers_the_same_named_declarations_of_its_file() {
    let root = repository(
        "near-id",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/core.ts",
                "// the symbol under rename\nexport function resolveTarget(value: string): string {\n  return value\n}\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let real = id_in(engine.state(), "resolveTarget", "src/core.ts");
    let (head, _) = real.rsplit_once('@').expect("positioned id");
    let wrong = format!("{head}@2:17");
    assert_ne!(wrong, real, "the probe needs an id that does not exist");
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_symbol",
            &json!({"symbol": wrong, "new_name": "locateTarget"}),
        )
        .expect("declared tool");
    assert_eq!(status(&answer), "NOT_FOUND", "{answer:?}");
    assert!(
        answer
            .get("candidates")
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|id| id.as_str() == Some(real.as_str()))),
        "{real} has to be offered: {answer:?}"
    );
}

/// The rename previews its own plan and hands over the confirmation, so the whole flow is two
/// calls and the agent never echoes plan bytes back: rename, then apply with `confirm_token`.
#[test]
fn applying_with_the_token_alone_writes_the_previewed_plan() {
    let root = repository("tokenonly", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let Some(id) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "locate_target"}),
        )
        .expect("declared tool");
    assert_eq!(
        planned.get("previewed").and_then(Value::as_bool),
        Some(true),
        "the rename must have dry-run its own plan: {planned:?}"
    );
    let Some(token) = planned.get("confirmToken").and_then(Value::as_str) else {
        panic!("{planned:?}");
    };
    let applied = session
        .call(
            &state,
            "rename_symbol",
            &json!({
                "symbol": id,
                "new_name": "locate_target",
                "mode": "apply",
                "confirm_token": token.to_owned(),
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    let core = fs::read_to_string(root.join("src/core.rs")).expect("core");
    assert!(core.contains("locate_target"), "got {core:?}");
}

/// Planning is a read. A session without write authorization must still be able to prove the
/// exact rename and issue its plan-bound confirmation; only consuming it is a write.
#[test]
fn a_closed_gate_previews_the_rename_and_refuses_only_apply() {
    let root = repository("closedpreview", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::read_only();
    let Some(id) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id.clone(), "new_name": "locate_target"}),
        )
        .expect("declared tool");
    let Some(token) = planned.get("confirmToken").and_then(Value::as_str) else {
        panic!("a closed gate must still preview: {planned:?}");
    };

    let applied = session
        .call(
            &state,
            "rename_symbol",
            &json!({
                "symbol": id,
                "new_name": "locate_target",
                "mode": "apply",
                "confirm_token": token.to_owned(),
            }),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "WRITE_GATE_CLOSED", "{applied:?}");
    let core = fs::read_to_string(root.join("src/core.rs")).expect("core");
    assert!(core.contains("resolve_target"), "got {core:?}");
    assert!(!core.contains("locate_target"), "got {core:?}");
}

/// The graph records a symbol's span as its declaration line, and a call lives in the body one
/// line further down. Reading that span literally renamed the declaration and nothing else, which
/// looked like a working rename until you opened the caller.
#[test]
fn the_call_site_inside_a_calling_function_is_renamed_too() {
    let root = repository("callsite", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let Some(id) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "locate_target"}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        panic!("{preview:?}");
    };
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token.to_owned()}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    let caller = fs::read_to_string(root.join("src/caller.rs")).expect("caller");
    assert!(
        caller.contains("locate_target(1)"),
        "the call has to be renamed with the declaration, got {caller:?}"
    );
    assert!(
        !caller.contains("use crate::core::resolve_target"),
        "an import left naming the old symbol is a rename that broke the build, got {caller:?}"
    );
}

/// The benchmark's string trap: the fixture's caller carries the name inside a string literal
/// on an `export` line. The import-line widening put that line into the proven set, the textual
/// scan cannot tell an identifier from the same characters inside quotes, and the literal got
/// corrupted. A site now needs the tokenizer's word, not just the graph's line.
#[test]
fn a_string_literal_on_a_proven_line_is_reported_not_renamed() {
    let root = repository(
        "stringtrap",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn resolve_target(value: u32) -> u32 {\n    value + 1\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::resolve_target;\n\npub const HELP: &str = \"call resolve_target with a value\";\n\npub fn run() -> u32 {\n    resolve_target(1)\n}\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let Some(id) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "locate_target"}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        panic!("{preview:?}");
    };
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token.to_owned()}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    let caller = fs::read_to_string(root.join("src/caller.rs")).expect("caller");
    assert!(
        caller.contains("\"call resolve_target with a value\""),
        "the string literal must survive the rename, got {caller:?}"
    );
    assert!(
        caller.contains("use crate::core::locate_target;") && caller.contains("locate_target(1)"),
        "the import and the call must still be renamed, got {caller:?}"
    );
    // String text is no use of the symbol: it is reported apart from the uncertain references,
    // which hold only what keeps a plan PARTIAL.
    let text = planned
        .get("textOccurrences")
        .and_then(Value::as_array)
        .expect("text occurrences");
    assert!(
        text.iter().any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some("src/caller.rs")
                && entry
                    .get("excerpt")
                    .and_then(Value::as_str)
                    .is_some_and(|excerpt| excerpt.contains("HELP"))
        }),
        "the string occurrence has to be reported rather than dropped: {text:?}"
    );
}

/// A call inside a template-literal interpolation is code; the same name in a plain template
/// string is prose. The tokenizer emits `${...}` as one Interpolation token, so an
/// identifier-only filter dropped the call — the fix re-tokenizes interpolation contents.
#[test]
fn a_call_inside_a_template_interpolation_is_renamed_and_a_plain_template_is_not() {
    let root = repository(
        "template",
        &[
            (
                "src/core.js",
                "export function resolveTarget(selector) {\n  return `/${resolveTarget(selector)}` + `resolveTarget`;\n}\n",
            ),
            (
                "src/caller.js",
                "import { resolveTarget } from './core.js';\n\nexport const OUT = resolveTarget('x');\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let session = RefactorSession::new(true);
    let Some(id) = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == "resolveTarget"
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.js")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let planned = session
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "locateTarget"}),
        )
        .expect("declared tool");
    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    let Some(token) = preview.get("confirmToken").and_then(Value::as_str) else {
        panic!("{preview:?}");
    };
    let applied = session
        .call(
            &state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token.to_owned()}),
        )
        .expect("declared tool");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");

    let core = fs::read_to_string(root.join("src/core.js")).expect("core");
    assert!(
        core.contains("`/${locateTarget(selector)}`"),
        "the call inside the interpolation is code and must be renamed, got {core:?}"
    );
    assert!(
        core.contains("`resolveTarget`"),
        "the plain template string is prose and must survive, got {core:?}"
    );
}

#[test]
fn unproven_same_named_occurrences_are_reported_rather_than_renamed() {
    let root = repository("uncertain", &FILES);
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.starts_with("resolve_target")
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.rs")
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let answer = call(&root, &json!({"symbol": id, "new_name": "locate_target"}));
    if status(&answer) != "PLANNED" {
        return;
    }
    let warnings = answer
        .get("warnings")
        .and_then(Value::as_array)
        .expect("warnings");
    let partial = answer.get("completeness").and_then(Value::as_str) == Some("PARTIAL");
    assert_eq!(
        warnings
            .iter()
            .any(|warning| warning.as_str() == Some("GRAPH_PROVEN_SITES_ONLY")),
        partial,
        "the limit of the backend has to be stated on every partial plan, and only there"
    );
    let local = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .is_some_and(|files| {
            files
                .iter()
                .any(|file| file.get("path").and_then(Value::as_str) == Some("src/local.rs"))
        });
    assert!(
        !local,
        "the same-named shadow must never be renamed: {answer:?}"
    );
}

#[test]
fn python_rename_keeps_exact_recursive_imported_top_level_and_f_string_calls() {
    let root = repository(
        "python-calls",
        &[
            (
                "src/core.py",
                "def resolve_target(selector: str) -> str:\n    if selector.startswith('#'):\n        return resolve_target(selector[1:])\n    return selector.strip()\n\ndef resolve_target_path(selector: str) -> str:\n    return f\"/{resolve_target(selector)}\"\n",
            ),
            (
                "src/caller.py",
                "from src.core import resolve_target, resolve_target_path\n\ndef run(value: str) -> str:\n    return resolve_target(value) + resolve_target_path(value)\n",
            ),
            (
                "src/toplevel.py",
                "from src.core import resolve_target\n\nDEFAULT_TARGET = resolve_target('#main')\n",
            ),
            (
                "src/shadow.py",
                "def resolve_target(node: int) -> int:\n    return node * 2\n\ndef pick(node: int) -> int:\n    return resolve_target(node)\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let state = engine.state().clone();
    let id = state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label == "resolve_target"
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/core.py")
        })
        .map(|node| node.id.as_str().to_owned())
        .expect("target declaration");
    let planned = RefactorSession::read_only()
        .call(
            &state,
            "rename_symbol",
            &json!({"symbol": id, "new_name": "locate_target"}),
        )
        .expect("declared tool");

    assert_eq!(status(&planned), "PLANNED", "{planned:?}");
    assert_eq!(planned.get("renamedEdits").and_then(Value::as_u64), Some(7));
    let uncertain = planned
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .expect("uncertain references");
    assert!(
        uncertain.iter().all(|entry| {
            entry
                .get("excerpt")
                .and_then(Value::as_str)
                .is_none_or(|excerpt| !excerpt.contains("resolve_target("))
        }),
        "proved Python calls must not remain uncertain: {uncertain:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// P0 gaps: collisions, the repository-wide net, and sites the graph does not edge.
// ---------------------------------------------------------------------------------------------

/// The graph id of the symbol `name` whose span is in `file`.
fn id_in(state: &weavatrix_rust::RepositoryState, name: &str, file: &str) -> String {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node.span.as_ref().is_some_and(|span| span.file == file)
        })
        .map_or_else(
            || panic!("{name} in {file} is missing from the graph"),
            |node| node.id.as_str().to_owned(),
        )
}

/// Every planned edit as `(path, line, before, after)`.
fn edits_of(answer: &Value) -> Vec<(String, u64, String, String)> {
    let mut found = Vec::new();
    for file in answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let path = file
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        for edit in file
            .get("edits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            found.push((
                path.clone(),
                edit.get("startLine").and_then(Value::as_u64).unwrap_or(0),
                edit.get("before")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                edit.get("after")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ));
        }
    }
    found
}

fn uncertain_of(answer: &Value) -> Vec<Value> {
    answer
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn conflicts_of(answer: &Value) -> Vec<Value> {
    answer
        .get("conflicts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn rename(root: &std::path::Path, name: &str, file: &str, new_name: &str) -> Value {
    let engine = Weavatrix::open(root).expect("opens");
    let id = id_in(engine.state(), name, file);
    RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_symbol",
            &json!({"symbol": id, "new_name": new_name}),
        )
        .expect("declared tool")
}

#[test]
fn renaming_onto_a_name_declared_in_the_same_module_is_a_conflict() {
    let root = repository(
        "collide-decl",
        &[
            ("src/lib.rs", "pub mod core;\n"),
            (
                "src/core.rs",
                "pub fn alpha() -> u32 {\n    1\n}\n\npub fn beta() -> u32 {\n    2\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "alpha", "src/core.rs", "beta");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    let conflicts = conflicts_of(&answer);
    assert!(
        conflicts.iter().any(|conflict| {
            conflict.get("file").and_then(Value::as_str) == Some("src/core.rs")
                && conflict.get("line").and_then(Value::as_u64) == Some(5)
        }),
        "the existing declaration has to be named: {conflicts:?}"
    );
    assert!(answer.get("confirmToken").is_none(), "{answer:?}");
}

#[test]
fn renaming_onto_a_name_imported_into_a_referencing_file_is_a_conflict() {
    let root = repository(
        "collide-import",
        &[
            (
                "src/lib.rs",
                "pub mod core;\npub mod plan;\npub mod caller;\n",
            ),
            ("src/core.rs", "pub fn alpha() -> u32 {\n    1\n}\n"),
            ("src/plan.rs", "pub fn digest() -> u32 {\n    2\n}\n"),
            (
                "src/caller.rs",
                "use crate::core::alpha;\nuse crate::plan::digest;\n\npub fn run() -> u32 {\n    alpha() + digest()\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "alpha", "src/core.rs", "digest");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        conflicts_of(&answer).iter().any(|conflict| {
            conflict.get("file").and_then(Value::as_str) == Some("src/caller.rs")
                && conflict.get("line").and_then(Value::as_u64) == Some(2)
        }),
        "the import of the existing name has to be named: {answer:?}"
    );
}

#[test]
fn a_local_binding_with_the_new_name_in_a_calling_function_is_a_capture() {
    let root = repository(
        "collide-capture",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn alpha(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::alpha;\n\npub fn run() -> u32 {\n    let mut proven = 1;\n    proven += alpha(2);\n    proven\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "alpha", "src/core.rs", "proven");
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        conflicts_of(&answer).iter().any(|conflict| {
            conflict.get("file").and_then(Value::as_str) == Some("src/caller.rs")
                && conflict.get("kind").and_then(Value::as_str) == Some("CAPTURE")
        }),
        "{answer:?}"
    );
}

/// `0..limit()` is a range, not a member access: a local `width` in the same function captures
/// the renamed `0..width()`, so it is a conflict like any other capture.
#[test]
fn a_local_binding_captures_a_reference_inside_a_range() {
    let root = repository(
        "collide-range",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            ("src/core.rs", "pub fn limit() -> usize {\n    3\n}\n"),
            (
                "src/caller.rs",
                "use crate::core::limit;\n\npub fn run() -> usize {\n    let width = 2;\n    (0..limit()).count() + width\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "limit", "src/core.rs", "width");
    if status(&answer) == "PLANNED" {
        assert!(
            !edits_of(&answer)
                .iter()
                .any(|(path, line, ..)| path == "src/caller.rs" && *line == 5),
            "the range would be captured by the local `width`: {answer:?}"
        );
        return;
    }
    assert_eq!(status(&answer), "CONFLICT", "{answer:?}");
    assert!(
        conflicts_of(&answer).iter().any(|conflict| {
            conflict.get("file").and_then(Value::as_str) == Some("src/caller.rs")
                && conflict.get("kind").and_then(Value::as_str) == Some("CAPTURE")
        }),
        "{answer:?}"
    );
}

#[test]
fn completeness_is_complete_only_when_the_repository_net_is_clear() {
    let clean = repository(
        "net-clear",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn alpha(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::alpha;\n\npub fn run() -> u32 {\n    alpha(1)\n}\n",
            ),
        ],
    );
    let answer = rename(&clean, "alpha", "src/core.rs", "first");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("COMPLETE"),
        "every occurrence is planned, so the net is clear: {answer:?}"
    );
    assert!(uncertain_of(&answer).is_empty(), "{answer:?}");

    let unproven = repository(
        "net-unproven",
        &[
            ("src/lib.rs", "pub mod core;\npub mod caller;\n"),
            (
                "src/core.rs",
                "pub fn alpha(value: u32) -> u32 {\n    value\n}\n",
            ),
            (
                "src/caller.rs",
                "use crate::core::alpha;\n\npub struct Holder {\n    pub alpha: fn(u32) -> u32,\n}\n\npub fn run() -> u32 {\n    alpha(1)\n}\n\npub fn held() -> Holder {\n    Holder { alpha }\n}\n",
            ),
        ],
    );
    let answer = rename(&unproven, "alpha", "src/core.rs", "first");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert_eq!(
        answer.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "a field written by its value's name cannot be renamed in place: {answer:?}"
    );
    assert!(
        uncertain_of(&answer).iter().any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some("src/caller.rs")
                && entry.get("line").and_then(Value::as_u64) == Some(12)
        }),
        "{answer:?}"
    );
    let backend = answer
        .get("backend")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(!backend.to_ascii_lowercase().contains("lsp"), "{backend}");
    assert!(
        !format!("{:?}", answer.get("plan")).contains("EXACT_LSP"),
        "no LSP ran, so no edit may claim it"
    );
}

/// The benchmark's Python fixture inside a nested project root, with its module-local shadow.
/// The shadow makes the bare name ambiguous, so the graph links no call across files; the
/// `from src.core import` module path still names exactly one file, and in a file whose only
/// binding of the name is that import every bare call is the symbol. A consumer that reaches it
/// as a module attribute is listed, and keeps the plan partial.
#[test]
fn python_in_a_nested_root_lists_every_unplanned_cross_file_site() {
    let root = repository(
        "py-nested",
        &[
            ("bench/py/src/__init__.py", ""),
            (
                "bench/py/src/core.py",
                "def resolve_target(selector):\n    if selector.startswith('#'):\n        return resolve_target(selector[1:])\n    return selector\n",
            ),
            (
                "bench/py/src/caller.py",
                "from src.core import resolve_target\n\ndef run(value):\n    return resolve_target(value)\n",
            ),
            (
                "bench/py/src/toplevel.py",
                "from src.core import resolve_target\n\nDEFAULT_TARGET = resolve_target('#main')\n",
            ),
            (
                "bench/py/src/shadow.py",
                "def resolve_target(node):\n    return node * 2\n\ndef pick(node):\n    return resolve_target(node)\n",
            ),
            (
                "bench/py/tests/test_smoke.py",
                "import src.core as core\n\ndef test_it():\n    assert core.resolve_target('a') == 'a'\n",
            ),
        ],
    );
    let answer = rename(
        &root,
        "resolve_target",
        "bench/py/src/core.py",
        "locate_target",
    );
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edits = edits_of(&answer);
    for (path, line) in [
        ("bench/py/src/core.py", 1),
        ("bench/py/src/core.py", 3),
        ("bench/py/src/caller.py", 1),
        ("bench/py/src/caller.py", 4),
        ("bench/py/src/toplevel.py", 1),
        ("bench/py/src/toplevel.py", 3),
    ] {
        assert!(
            edits
                .iter()
                .any(|(at, number, ..)| at == path && *number == line),
            "{path}:{line} is not renamed: {edits:?}"
        );
    }
    assert!(
        !edits
            .iter()
            .any(|(path, ..)| path == "bench/py/src/shadow.py"),
        "the module-local shadow must not be touched: {edits:?}"
    );
    let uncertain = uncertain_of(&answer);
    let tested = uncertain.iter().any(|entry| {
        entry.get("file").and_then(Value::as_str) == Some("bench/py/tests/test_smoke.py")
            && entry.get("line").and_then(Value::as_u64) == Some(4)
    });
    let renamed = edits
        .iter()
        .any(|(path, ..)| path == "bench/py/tests/test_smoke.py");
    assert!(
        tested || renamed,
        "the attribute consumer has to be renamed or listed: {answer:?}"
    );
    if tested {
        assert_eq!(
            answer.get("completeness").and_then(Value::as_str),
            Some("PARTIAL"),
            "{answer:?}"
        );
    }
}

/// `crate::a::helper()` names the function by path, with no `use` and no graph edge. A `use` of a
/// different module's `helper` in the same file must not be touched.
#[test]
fn a_rust_full_path_reference_is_renamed_and_another_modules_import_is_not() {
    let root = repository(
        "rust-path",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            (
                "src/a.rs",
                "pub fn helper() -> u8 {\n    1\n}\n\npub fn other() -> u8 {\n    3\n}\n",
            ),
            ("src/b.rs", "pub fn helper() -> u8 {\n    2\n}\n"),
            (
                "src/c.rs",
                "use crate::a::other;\nuse crate::b::helper;\n\npub fn combined() -> u8 {\n    helper() + other() + crate::a::helper()\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "helper", "src/a.rs", "helper_a");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edits = edits_of(&answer);
    assert!(
        !edits
            .iter()
            .any(|(path, line, ..)| path == "src/c.rs" && *line == 2),
        "the import of b::helper belongs to another module: {edits:?}"
    );
    let in_c = edits
        .iter()
        .filter(|(path, line, ..)| path == "src/c.rs" && *line == 5)
        .count();
    assert_eq!(
        in_c, 1,
        "only the path-qualified call names a::helper: {edits:?}"
    );
}

/// `use crate::a;` brings the module into scope, so `a::helper()` is `crate::a::helper` and is
/// renamed; `b::helper()` through `use crate::b as second;` names the other module and is not.
#[test]
fn a_rust_path_through_an_imported_module_is_renamed() {
    let root = repository(
        "rust-module-use",
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            ("src/a.rs", "pub fn helper() -> u8 {\n    1\n}\n"),
            ("src/b.rs", "pub fn helper() -> u8 {\n    2\n}\n"),
            (
                "src/c.rs",
                "use crate::a;\nuse crate::b as second;\n\npub fn combined() -> u8 {\n    a::helper() + second::helper()\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "helper", "src/a.rs", "helper_a");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let in_c = answer
        .get("plan")
        .and_then(|plan| plan.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|file| file.get("path").and_then(Value::as_str) == Some("src/c.rs"))
        .flat_map(|file| {
            file.get("edits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .map(|edit| {
            (
                edit.get("startLine").and_then(Value::as_u64),
                edit.get("startChar").and_then(Value::as_u64),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        in_c,
        vec![(Some(5), Some(7))],
        "only `a::helper` names the renamed function: {answer:?}"
    );
}

/// A grouped `use super::{..}` is proven by its path; a use inside `assert!` or as a value is not
/// edged, so it is listed and the plan stays partial.
#[test]
fn rust_grouped_use_is_renamed_and_macro_and_value_uses_are_listed() {
    let root = repository(
        "rust-grouped",
        &[
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn other() -> u8 {\n    3\n}\n\npub fn permits(x: u8) -> bool {\n    x > 0\n}\n\n#[cfg(test)]\nmod tests {\n    use super::{other, permits};\n\n    #[test]\n    fn t() {\n        assert!(permits(other()));\n        let f = permits;\n        assert!(f(2));\n    }\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "permits", "src/a.rs", "allowed");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edits = edits_of(&answer);
    assert!(
        edits
            .iter()
            .any(|(path, line, ..)| path == "src/a.rs" && *line == 11),
        "the grouped use leaf is proven by its path: {edits:?}"
    );
    let uncertain = uncertain_of(&answer);
    for line in [15_u64, 16] {
        let planned = edits
            .iter()
            .any(|(path, at, ..)| path == "src/a.rs" && *at == line);
        let listed = uncertain.iter().any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some("src/a.rs")
                && entry.get("line").and_then(Value::as_u64) == Some(line)
        });
        assert!(
            planned || listed,
            "line {line} is neither renamed nor listed: {answer:?}"
        );
    }
    if !uncertain.is_empty() {
        assert_eq!(
            answer.get("completeness").and_then(Value::as_str),
            Some("PARTIAL")
        );
    }
}

/// `TokenStore::issue` is called on a value whose type is named by full path. The graph has no
/// edge for a method call, but no other method is named `issue` — the field `issue` and the local
/// `issue` cannot answer to `.issue()` — so the call is renamed by the name (the one open site,
/// which keeps the plan `PARTIAL`), and the field, its read and the local are left alone.
#[test]
fn a_rust_method_call_is_renamed_beside_a_field_of_the_same_name() {
    let root = repository(
        "rust-method",
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            (
                "src/a.rs",
                "pub struct Store;\n\nimpl Store {\n    pub fn issue(&self) -> u8 {\n        2\n    }\n}\n",
            ),
            (
                "src/c.rs",
                "pub struct Ticket {\n    pub issue: u8,\n}\n\npub fn spinning(store: &crate::a::Store, ticket: &Ticket) -> u8 {\n    let issue = ticket.issue;\n    store.issue() + issue\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "issue", "src/a.rs", "issue_token");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    assert!(open_only_for_calls_by_name(&answer), "{answer:?}");
    let in_c = edits_of(&answer)
        .into_iter()
        .filter(|(path, ..)| path == "src/c.rs")
        .map(|(_, line, ..)| line)
        .collect::<Vec<_>>();
    assert_eq!(in_c, [7], "only the method call: {answer:?}");
    assert!(
        format!("{answer:?}").contains("LEXICAL_EXACT"),
        "the call is proven by its name, not resolved: {answer:?}"
    );
}

/// Renaming one implementation of a trait method leaves the trait's declaration behind, which
/// does not compile. The trait's `fn` is a same-named declaration the plan cannot prove is
/// unrelated, so it is listed and the plan is never COMPLETE.
#[test]
fn a_trait_method_implementation_rename_is_never_complete() {
    let root = repository(
        "rust-trait",
        &[
            ("src/lib.rs", "pub mod shape;\n"),
            (
                "src/shape.rs",
                "pub trait Shape {\n    fn area(&self) -> u32;\n}\n\npub struct Square;\n\nimpl Shape for Square {\n    fn area(&self) -> u32 {\n        4\n    }\n}\n",
            ),
        ],
    );
    let engine = Weavatrix::open(&root).expect("opens");
    let Some(id) = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == "area"
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/shape.rs" && span.start.line == 8)
        })
        .map(|node| node.id.as_str().to_owned())
    else {
        return;
    };
    let answer = RefactorSession::read_only()
        .call(
            engine.state(),
            "rename_symbol",
            &json!({"symbol": id, "new_name": "surface"}),
        )
        .expect("declared tool");
    if status(&answer) == "PLANNED" {
        assert_eq!(
            answer.get("completeness").and_then(Value::as_str),
            Some("PARTIAL"),
            "{answer:?}"
        );
        assert!(
            uncertain_of(&answer)
                .iter()
                .any(|entry| { entry.get("line").and_then(Value::as_u64) == Some(2) }),
            "the trait declaration has to be listed: {answer:?}"
        );
    }
}

#[test]
fn a_keyword_is_not_a_new_name() {
    let root = repository(
        "keyword",
        &[
            ("src/lib.rs", "pub mod core;\n"),
            ("src/core.rs", "pub fn alpha() -> u32 {\n    1\n}\n"),
        ],
    );
    let answer = rename(&root, "alpha", "src/core.rs", "match");
    assert_eq!(status(&answer), "INVALID_NEW_NAME", "{answer:?}");
}

/// `import * as pack` from the declaring module makes `pack.packRecords` the symbol, so the member
/// is renamed with the named import and the call. In a file that also binds `pack` as a parameter,
/// the member could read that parameter instead, so nothing there is claimed and it is listed.
#[test]
fn js_namespace_import_members_are_renamed() {
    let root = repository(
        "js-namespace",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/pack.mjs",
                "export function packRecords(list) {\n  return list.length\n}\n",
            ),
            (
                "src/top.mjs",
                "import * as pack from './pack.mjs'\nimport { packRecords } from './pack.mjs'\n\nexport const viaNamespace = pack.packRecords([1])\nexport const direct = packRecords([2])\n",
            ),
            (
                "src/shadow.mjs",
                "import * as pack from './pack.mjs'\n\nexport function f(pack) {\n  return pack.packRecords([3])\n}\n",
            ),
        ],
    );
    let answer = rename(&root, "packRecords", "src/pack.mjs", "collectRecords");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edits = edits_of(&answer);
    for line in [1, 2, 4, 5] {
        let expected = line != 1;
        let renamed = edits
            .iter()
            .any(|(path, at, ..)| path == "src/top.mjs" && *at == line);
        assert_eq!(renamed, expected, "src/top.mjs:{line}: {edits:?}");
    }
    assert!(
        !edits.iter().any(|(path, ..)| path == "src/shadow.mjs"),
        "{edits:?}"
    );
    assert!(
        uncertain_of(&answer).iter().any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some("src/shadow.mjs")
                && entry.get("line").and_then(Value::as_u64) == Some(4)
        }),
        "{answer:?}"
    );
}

/// `export { x } from` and `export { x as y } from` forward the symbol; both are edged as
/// re-exports, so both are renamed along with the consumer that imports through them.
#[test]
fn js_re_exports_are_renamed_with_their_consumers() {
    let root = repository(
        "js-reexport",
        &[
            ("package.json", "{\"name\":\"x\",\"type\":\"module\"}\n"),
            (
                "src/core.mjs",
                "export function packRecords(list) {\n  return list\n}\n",
            ),
            (
                "src/reexport.mjs",
                "export { packRecords as listPackRecords } from './core.mjs'\nexport { packRecords } from './core.mjs'\n",
            ),
            (
                "src/use.mjs",
                "import { listPackRecords, packRecords } from './reexport.mjs'\n\nexport const a = listPackRecords([])\nexport const b = packRecords([])\n",
            ),
        ],
    );
    let answer = rename(&root, "packRecords", "src/core.mjs", "collectPackRecords");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let edits = edits_of(&answer);
    for (path, line) in [
        ("src/reexport.mjs", 1),
        ("src/reexport.mjs", 2),
        ("src/use.mjs", 1),
        ("src/use.mjs", 4),
    ] {
        let renamed = edits
            .iter()
            .any(|(at, number, ..)| at == path && *number == line);
        let listed = uncertain_of(&answer).iter().any(|entry| {
            entry.get("file").and_then(Value::as_str) == Some(path)
                && entry.get("line").and_then(Value::as_u64) == Some(line)
        });
        assert!(
            renamed || listed,
            "{path}:{line} is neither renamed nor listed: {answer:?}"
        );
    }
    assert!(
        edits
            .iter()
            .any(|(path, line, ..)| path == "src/reexport.mjs" && *line == 2),
        "the re-export is edged, so it is renamed: {edits:?}"
    );
}
