//! Cascading deletion on a real tree.
//!
//! `exclusive` must leave every other route and every shared helper in the file.
//! `connected` may also remove the direct caller, and still must leave the unrelated route.

use blazingly_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const SOURCE: &str = "\
export function health() {\n\
  return privateHealth();\n\
}\n\
function privateHealth() {\n\
  return \"ok\";\n\
}\n\
export function metrics() {\n\
  return sharedStamp();\n\
}\n\
function sharedStamp() {\n\
  return 1;\n\
}\n\
export function status() {\n\
  return health();\n\
}\n\
const app = {\n\
  get(path, handler) {\n\
    return handler;\n\
  },\n\
};\n\
app.get(\"/health\", health);\n\
app.get(\"/metrics\", metrics);\n\
";

const WITHOUT_METRICS: &str = "\
export function health() {\n\
  return privateHealth();\n\
}\n\
function privateHealth() {\n\
  return \"ok\";\n\
}\n\
export function status() {\n\
  return health();\n\
}\n\
const app = {\n\
  get(path, handler) {\n\
    return handler;\n\
  },\n\
};\n\
app.get(\"/health\", health);\n\
";

const WITHOUT_HEALTH: &str = "\
export function metrics() {\n\
  return sharedStamp();\n\
}\n\
function sharedStamp() {\n\
  return 1;\n\
}\n\
const app = {\n\
  get(path, handler) {\n\
    return handler;\n\
  },\n\
};\n\
app.get(\"/metrics\", metrics);\n\
";

fn repository(name: &str) -> PathBuf {
    repository_with(name, SOURCE)
}

fn repository_with(name: &str, source: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-closure-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).expect("directories");
    fs::write(root.join("src/service.js"), source).expect("source");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
    )
    .expect("manifest");
    root
}

fn status_of(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn symbol(state: &RepositoryState, name: &str) -> Option<String> {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file == "src/service.js")
                && matches!(node.kind, NodeKind::Function | NodeKind::Method)
        })
        .map(|node| node.id.as_str().to_owned())
}

fn endpoint(state: &RepositoryState, path: &str) -> Option<String> {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| {
            node.kind == NodeKind::Endpoint
                && node
                    .label
                    .split_once(' ')
                    .is_some_and(|(_, route)| route == path)
        })
        .map(|node| node.id.as_str().to_owned())
}

fn labels(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("symbol").and_then(Value::as_str))
                .map(|label| label.trim_end_matches("()").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn open(root: &std::path::Path) -> Weavatrix {
    Weavatrix::open(root).expect("repository opens")
}

fn call(root: &std::path::Path, arguments: &Value) -> Value {
    let engine = open(root);
    RefactorSession::read_only()
        .call(engine.state(), "delete_closure", arguments)
        .expect("declared tool")
}

#[test]
fn a_missing_symbol_argument_is_invalid_args() {
    let root = repository("args");
    assert_eq!(status_of(&call(&root, &json!({}))), "INVALID_ARGS");
}

#[test]
fn an_unknown_scope_is_invalid_args() {
    let root = repository("scope");
    let engine = open(&root);
    let Some(id) = symbol(engine.state(), "metrics") else {
        return;
    };
    assert_eq!(
        status_of(&call(&root, &json!({"symbol": id, "scope": "everything"}))),
        "INVALID_ARGS"
    );
}

#[test]
fn exclusive_metrics_removes_its_private_helper_and_leaves_the_other_route() {
    let root = repository("exclusive-metrics");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = endpoint(&state, "/metrics").or_else(|| symbol(&state, "metrics")) else {
        panic!("metrics is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let deleted = labels(&planned, "deleted");
    assert!(
        deleted.iter().any(|label| label == "metrics"),
        "the selected handler has to be in the closure: {planned:?}"
    );
    for left in ["health", "privateHealth", "status"] {
        assert!(
            !deleted.iter().any(|label| label == left),
            "{left} belongs to the other route: {planned:?}"
        );
    }
    let source = apply(&session, &state, &root, &planned);
    assert!(source.contains("function health("), "{source}");
    assert!(source.contains("function status("), "{source}");
    assert!(source.contains("function privateHealth("), "{source}");
    assert!(
        source.contains("app.get(\"/health\", health)"),
        "the other route must stay: {source}"
    );
    assert!(
        !source.contains("function metrics("),
        "the selected handler was not removed: {source}"
    );
    assert!(
        !source.contains("function sharedStamp("),
        "the helper only metrics uses was left behind: {source}"
    );
    assert_eq!(source, WITHOUT_METRICS, "{source}");
}

#[test]
fn exclusive_function_removes_the_one_route_that_names_it() {
    let root = repository("exclusive-function");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = symbol(&state, "metrics") else {
        panic!("metrics is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let source = apply(&session, &state, &root, &planned);
    assert_eq!(source, WITHOUT_METRICS, "{source}");
}

#[test]
fn exclusive_endpoint_keeps_a_handler_another_function_calls() {
    let root = repository("exclusive-endpoint");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = endpoint(&state, "/health") else {
        panic!("health route is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let deleted = labels(&planned, "deleted");
    assert!(
        deleted.iter().any(|label| label == "GET /health"),
        "{planned:?}"
    );
    assert!(
        !deleted.iter().any(|label| label == "health"),
        "{planned:?}"
    );
    let source = apply(&session, &state, &root, &planned);
    assert!(source.contains("function health("), "{source}");
    assert!(source.contains("function status("), "{source}");
    assert!(
        source.contains("app.get(\"/metrics\", metrics)"),
        "{source}"
    );
    assert!(!source.contains("app.get(\"/health\", health)"), "{source}");
    assert!(balanced(&source), "{source}");
}

#[test]
fn exclusive_health_refuses_because_status_still_calls_it() {
    let root = repository("exclusive-health");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = symbol(&state, "health") else {
        panic!("health is missing from the graph");
    };
    let answer = RefactorSession::read_only()
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let outsiders = labels(&answer, "outsiders");
    assert!(
        outsiders.iter().any(|label| label == "status"),
        "status is the other contract that still uses health: {answer:?}"
    );
    let source = fs::read_to_string(root.join("src/service.js")).expect("source");
    assert_eq!(source, SOURCE);
}

#[test]
fn connected_health_removes_the_direct_caller_and_leaves_metrics() {
    let root = repository("connected-health");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = symbol(&state, "health") else {
        panic!("health is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "connected"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    assert_eq!(
        planned.get("completeness").and_then(Value::as_str),
        Some("PARTIAL"),
        "{planned:?}"
    );
    let deleted = labels(&planned, "deleted");
    for gone in ["health", "status", "privateHealth"] {
        assert!(
            deleted.iter().any(|label| label == gone),
            "{gone} is part of the connected closure: {planned:?}"
        );
    }
    for left in ["metrics", "sharedStamp"] {
        assert!(
            !deleted.iter().any(|label| label == left),
            "{left} is a different route: {planned:?}"
        );
    }
    let source = apply(&session, &state, &root, &planned);
    assert!(!source.contains("function health("), "{source}");
    assert!(!source.contains("function status("), "{source}");
    assert!(!source.contains("function privateHealth("), "{source}");
    assert!(source.contains("function metrics("), "{source}");
    assert!(source.contains("function sharedStamp("), "{source}");
    assert!(
        source.contains("app.get(\"/metrics\", metrics)"),
        "the unrelated route must stay: {source}"
    );
    assert!(!source.contains("app.get(\"/health\", health)"), "{source}");
    assert_eq!(source, WITHOUT_HEALTH, "{source}");
}

#[test]
fn connected_endpoint_removes_the_handler_and_the_other_caller() {
    let root = repository("connected-endpoint");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = endpoint(&state, "/health") else {
        panic!("health route is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "connected"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let deleted = labels(&planned, "deleted");
    for gone in ["health", "status", "privateHealth", "GET /health"] {
        assert!(
            deleted.iter().any(|label| label == gone),
            "{gone}: {planned:?}"
        );
    }
    let source = apply(&session, &state, &root, &planned);
    assert_eq!(source, WITHOUT_HEALTH, "{source}");
}

#[test]
fn exclusive_refuses_a_function_two_endpoints_hand_to() {
    let source = "\
export function health() {\n\
  return \"ok\";\n\
}\n\
const app = {\n\
  get(path, handler) {\n\
    return handler;\n\
  },\n\
};\n\
app.get(\"/health\", health);\n\
app.get(\"/ready\", health);\n\
";
    let root = repository_with("two-routes", source);
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = symbol(&state, "health") else {
        panic!("health is missing from the graph");
    };
    let answer = RefactorSession::read_only()
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let outsiders = labels(&answer, "outsiders");
    assert!(
        outsiders.iter().any(|label| label.contains("/health")),
        "{answer:?}"
    );
    assert!(
        outsiders.iter().any(|label| label.contains("/ready")),
        "{answer:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/service.js")).expect("source"),
        source
    );

    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "connected"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let applied = apply(&session, &state, &root, &planned);
    assert!(!applied.contains("function health("), "{applied}");
    assert!(!applied.contains("/health"), "{applied}");
    assert!(!applied.contains("/ready"), "{applied}");
    assert!(applied.contains("get(path, handler)"), "{applied}");
    assert!(balanced(&applied), "{applied}");
}

#[test]
fn a_repository_is_never_deleted() {
    let root = repository("repository");
    let engine = open(&root);
    let Some(id) = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| node.kind == NodeKind::Repository)
        .map(|node| node.id.as_str().to_owned())
    else {
        panic!("repository node is missing");
    };
    let answer = call(&root, &json!({"symbol": id, "scope": "exclusive"}));
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(
        answer
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| reason.contains("repository")),
        "{answer:?}"
    );
    assert!(root.join("src/service.js").is_file());
}

#[test]
fn a_package_without_a_span_is_not_a_symbol() {
    let root = repository_with(
        "package",
        "import leftPad from \"left-pad\";\nexport function health() { return leftPad(\"ok\"); }\n",
    );
    let engine = open(&root);
    let Some(id) = engine
        .state()
        .graph()
        .nodes()
        .iter()
        .find(|node| node.kind == NodeKind::Package)
        .map(|node| node.id.as_str().to_owned())
    else {
        panic!(
            "package node is missing: {:?}",
            engine
                .state()
                .graph()
                .nodes()
                .iter()
                .map(|node| node.kind.as_str())
                .collect::<Vec<_>>()
        );
    };
    let answer = call(&root, &json!({"symbol": id}));
    assert_eq!(status_of(&answer), "NOT_A_SYMBOL", "{answer:?}");
}

#[test]
fn exclusive_file_delete_refuses_when_another_file_imports_it() {
    let root = repository("file-blocked");
    fs::write(
        root.join("src/orphan.js"),
        "export function orphan() { return 1; }\n",
    )
    .expect("orphan");
    fs::write(
        root.join("src/service.js"),
        "import { orphan } from \"./orphan.js\";\nexport function health() { return orphan(); }\n",
    )
    .expect("importer");
    let engine = open(&root);
    let Some(id) = file_node(engine.state(), "src/orphan.js") else {
        panic!("orphan file is missing");
    };
    let answer = call(&root, &json!({"symbol": id, "scope": "exclusive"}));
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(root.join("src/orphan.js").is_file());
}

#[test]
fn exclusive_file_delete_plans_an_unused_file() {
    let root = repository("file-unused");
    fs::write(
        root.join("src/orphan.js"),
        "export function orphan() { return 1; }\n",
    )
    .expect("orphan");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = file_node(&state, "src/orphan.js") else {
        panic!("orphan file is missing");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let paths = planned
        .get("plan")
        .and_then(|plan| plan.get("deletes"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("path").and_then(Value::as_str))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert_eq!(paths, ["src/orphan.js"], "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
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
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
    assert!(!root.join("src/orphan.js").exists());
    assert!(root.join("src/service.js").is_file());
}

#[test]
fn connected_file_delete_removes_the_import_that_named_it() {
    let root = repository("file-connected");
    fs::write(
        root.join("src/orphan.js"),
        "export function orphan() { return 1; }\n",
    )
    .expect("orphan");
    fs::write(
        root.join("src/service.js"),
        "import { orphan } from \"./orphan.js\";\nexport function health() { return 1; }\n",
    )
    .expect("importer");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = file_node(&state, "src/orphan.js") else {
        panic!("orphan file is missing");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "connected"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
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
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
    assert!(!root.join("src/orphan.js").exists());
    let service = fs::read_to_string(root.join("src/service.js")).expect("service");
    assert!(!service.contains("orphan.js"), "{service}");
    assert!(service.contains("function health("), "{service}");
}

#[test]
fn a_shared_import_keeps_the_binding_that_was_not_deleted() {
    let root = repository_with(
        "shared-import",
        "\
import { only, other } from \"./lib.js\";\n\
const app = { get(path, handler) { return handler; } };\n\
app.get(\"/only\", only);\n\
export function keep() { return other(); }\n\
",
    );
    fs::write(
        root.join("src/lib.js"),
        "export function only() { return 1; }\nexport function other() { return 2; }\n",
    )
    .expect("library");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = endpoint(&state, "/only") else {
        panic!("the route is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let service = apply(&session, &state, &root, &planned);
    assert!(!service.contains("\"/only\""), "{service}");
    assert!(service.contains("other"), "{service}");
    assert!(!service.contains("{ only"), "{service}");
    assert!(service.contains("function keep("), "{service}");
    let library = fs::read_to_string(root.join("src/lib.js")).expect("library");
    assert!(!library.contains("function only("), "{library}");
    assert!(library.contains("function other("), "{library}");
}

#[test]
fn a_handler_on_the_next_line_is_part_of_the_route() {
    let root = repository_with(
        "wrapped",
        "\
export function only() {\n\
  return 1;\n\
}\n\
const app = { get(path, handler) { return handler; } };\n\
app.get(\"/only\",\n\
  only);\n\
",
    );
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = symbol(&state, "only") else {
        panic!("only is missing");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    // The plan must either remove the whole wrapped registration or be refused. Removing only
    // `app.get("/only",` leaves `  only);` behind — brace-balanced, yet an unmatched `)` — and
    // the apply gate's syntax regression check refuses that plan instead of writing it.
    let original = fs::read_to_string(root.join("src/service.js")).expect("file");
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan}))
        .expect("declared tool");
    if status_of(&preview) == "PREVIEW_BLOCKED" {
        let blamed = preview
            .get("syntaxRegressions")
            .and_then(Value::as_array)
            .and_then(|found| found.first())
            .and_then(|entry| entry.get("path"))
            .and_then(Value::as_str);
        assert_eq!(blamed, Some("src/service.js"), "{preview:?}");
        assert_eq!(
            fs::read_to_string(root.join("src/service.js")).expect("file"),
            original
        );
        return;
    }
    let source = apply(&session, &state, &root, &planned);
    assert!(!source.contains("function only("), "{source}");
    assert!(!source.contains("/only"), "{source}");
    assert!(balanced(&source), "{source}");
    assert_eq!(
        source.matches('(').count(),
        source.matches(')').count(),
        "{source}"
    );
}

#[test]
fn a_trailing_comment_on_the_closer_is_removed_with_the_function() {
    let root = repository_with(
        "closer",
        "\
export function only() {\n\
  return 1;\n\
} // end\n\
",
    );
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = symbol(&state, "only") else {
        panic!("only is missing");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let source = apply(&session, &state, &root, &planned);
    assert!(!source.contains("function only("), "{source}");
    assert!(!source.contains("// end"), "{source}");
    assert!(balanced(&source), "{source}");
}

#[test]
fn a_unique_handler_in_another_file_is_deleted_with_the_route() {
    let root = repository_with(
        "cross-handler",
        "\
import { only } from \"./only.js\";\n\
const app = { get(path, handler) { return handler; } };\n\
app.get(\"/only\", only);\n\
export function other() { return 1; }\n\
",
    );
    fs::write(
        root.join("src/only.js"),
        "export function only() {\n  return 1;\n}\n",
    )
    .expect("handler");
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = endpoint(&state, "/only") else {
        panic!("the route is missing from the graph");
    };
    let session = RefactorSession::new(true);
    let planned = session
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let deleted = labels(&planned, "deleted");
    assert!(
        deleted.iter().any(|label| label == "only"),
        "the handler in the other file has to be in the closure: {planned:?}"
    );
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(&state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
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
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
    let service = fs::read_to_string(root.join("src/service.js")).expect("service");
    let handler = fs::read_to_string(root.join("src/only.js")).expect("handler");
    assert!(
        !service.contains("\"/only\""),
        "the route literal should be gone, got {service}"
    );
    assert!(
        !service.contains("only.js"),
        "the import of the deleted handler should be gone, got {service}"
    );
    assert!(service.contains("function other("), "{service}");
    assert!(
        !handler.contains("function only("),
        "the handler in the other file should be gone, got {handler}"
    );
}

// ---------------------------------------------------------------------------------------------
// Declaration extents, the name net, bindings and the planner's own syntax gate
// ---------------------------------------------------------------------------------------------

const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
);
const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-closure-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn id_in(state: &RepositoryState, file: &str, name: &str) -> String {
    let found = state.graph().nodes().iter().find(|node| {
        node.label.trim_end_matches("()").rsplit([':', '.']).next() == Some(name)
            && node.span.as_ref().is_some_and(|span| span.file == file)
            && node.kind != NodeKind::Module
    });
    let Some(node) = found else {
        let seen = state
            .graph()
            .nodes()
            .iter()
            .map(|node| format!("{:?} {}", node.kind, node.label))
            .collect::<Vec<_>>();
        panic!("{file}#{name} is missing from the graph: {seen:?}");
    };
    node.id.as_str().to_owned()
}

fn plan_for(
    root: &std::path::Path,
    file: &str,
    name: &str,
    scope: &str,
) -> (Value, RepositoryState) {
    let engine = open(root);
    let state = engine.state().clone();
    let id = id_in(&state, file, name);
    let answer = RefactorSession::read_only()
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": scope}),
        )
        .expect("declared tool");
    (answer, state)
}

/// Previews and applies the plan, which must go through without a gate refusal.
fn apply_plan(state: &RepositoryState, planned: &Value) {
    let session = RefactorSession::new(true);
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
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
        .expect("declared tool");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
}

fn read(root: &std::path::Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).expect("file")
}

fn rust_parses(source: &str) -> bool {
    syn::parse_file(source).is_ok()
}

/// A floor for Python: every block opener has a deeper body, and nothing is indented without
/// one.
fn python_blocks_hold(source: &str) -> bool {
    let mut levels = vec![0_usize];
    let mut opener = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let current = levels.last().copied().unwrap_or(0);
        if opener {
            if indent <= current {
                return false;
            }
            levels.push(indent);
        } else if indent > current {
            return false;
        } else {
            while levels.last().is_some_and(|level| *level > indent) {
                levels.pop();
            }
            if levels.last() != Some(&indent) {
                return false;
            }
        }
        opener = trimmed.ends_with(':');
    }
    !opener
}

fn deleted_labels(planned: &Value) -> Vec<String> {
    labels(planned, "deleted")
}

fn kept_reason(planned: &Value, name: &str) -> Option<String> {
    planned
        .get("kept")
        .and_then(Value::as_array)?
        .iter()
        .find(|row| {
            row.get("symbol")
                .and_then(Value::as_str)
                .is_some_and(|label| label.trim_end_matches("()") == name)
        })
        .and_then(|row| row.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
}

#[test]
fn rust_items_go_with_their_attributes_docs_and_visibility() {
    let root = fixture(
        "rust-extent",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "/// Entry.\n#[must_use]\npub fn seed() -> u32 {\n    helper() + 1\n}\n\n/// Helper docs.\n#[inline]\nfn helper() -> u32 {\n    2\n}\n\npub fn keep() -> u32 {\n    3\n}\n",
            ),
        ],
    );
    let (planned, state) = plan_for(&root, "src/a.rs", "seed", "exclusive");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let deleted = deleted_labels(&planned);
    assert!(deleted.iter().any(|label| label == "helper"), "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "src/a.rs");
    assert!(rust_parses(&source), "{source}");
    assert_eq!(source, "pub fn keep() -> u32 {\n    3\n}\n", "{source}");
}

#[test]
fn a_selected_test_function_takes_its_test_attribute_along() {
    let root = fixture(
        "rust-test-fn",
        &[
            CARGO,
            (
                "src/lib.rs",
                "pub fn double(x: u32) -> u32 {\n    x * 2\n}\n",
            ),
            (
                "tests/flow.rs",
                "use fixture::double;\n\n/// Selection test.\n#[test]\nfn a_selection_plans_only_the_chosen_occurrence() {\n    let value = helper_only_here();\n    assert_eq!(value, 3);\n}\n\nfn helper_only_here() -> u32 {\n    3\n}\n\n#[test]\nfn doubles() {\n    assert_eq!(double(2), 4);\n}\n",
            ),
        ],
    );
    let (planned, state) = plan_for(
        &root,
        "tests/flow.rs",
        "a_selection_plans_only_the_chosen_occurrence",
        "exclusive",
    );
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "tests/flow.rs");
    assert!(rust_parses(&source), "{source}");
    assert_eq!(
        source,
        "use fixture::double;\n\n#[test]\nfn doubles() {\n    assert_eq!(double(2), 4);\n}\n",
        "{source}"
    );
}

#[test]
fn connected_rust_referrers_go_with_their_attributes() {
    let root = fixture(
        "rust-connected",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn sources() -> u32 {\n    7\n}\n\n/// Uses sources.\n#[must_use]\npub fn first() -> u32 {\n    sources() + 1\n}\n\npub fn keep() -> u32 {\n    1\n}\n",
            ),
        ],
    );
    let (planned, state) = plan_for(&root, "src/a.rs", "sources", "connected");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "src/a.rs");
    assert!(rust_parses(&source), "{source}");
    assert_eq!(source, "pub fn keep() -> u32 {\n    1\n}\n", "{source}");
}

#[test]
fn a_call_inside_a_macro_argument_makes_the_selection_unproven() {
    let root = fixture(
        "rust-macro-seed",
        &[
            CARGO,
            ("src/lib.rs", "mod a;\n"),
            (
                "src/a.rs",
                "fn planned_after(x: u32) -> u32 {\n    x + 1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn uses_it() {\n        assert_eq!(super::planned_after(1), 2);\n    }\n}\n",
            ),
        ],
    );
    let (answer, _) = plan_for(&root, "src/a.rs", "planned_after", "exclusive");
    assert_eq!(status_of(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let report = format!("{answer:?}");
    assert!(report.contains("src/a.rs"), "{report}");
}

#[test]
fn a_callee_used_inside_a_macro_argument_is_kept() {
    let root = fixture(
        "rust-macro-callee",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\n"),
            (
                "src/a.rs",
                "pub fn run() -> u32 {\n    shared() + 1\n}\n\nfn shared() -> u32 {\n    2\n}\n\npub fn check() -> bool {\n    assert!(shared() > 0);\n    true\n}\n",
            ),
        ],
    );
    let (planned, state) = plan_for(&root, "src/a.rs", "run", "exclusive");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    assert!(
        !deleted_labels(&planned)
            .iter()
            .any(|label| label == "shared"),
        "{planned:?}"
    );
    assert!(kept_reason(&planned, "shared").is_some(), "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "src/a.rs");
    assert!(rust_parses(&source), "{source}");
    assert_eq!(
        source,
        "fn shared() -> u32 {\n    2\n}\n\npub fn check() -> bool {\n    assert!(shared() > 0);\n    true\n}\n",
        "{source}"
    );
}

#[test]
fn a_function_called_from_module_level_code_is_not_deleted() {
    let root = fixture(
        "js-top-level",
        &[
            PACKAGE,
            (
                "src/summarize.mjs",
                "export function parseJsonText(text) {\n  return JSON.parse(text)\n}\n\nfunction readJsonFiles(names) {\n  return names.map((name) => parseJsonText(name))\n}\n\nconst first = readJsonFiles(['a'])\nconsole.log(first)\n",
            ),
        ],
    );
    let (answer, _) = plan_for(&root, "src/summarize.mjs", "readJsonFiles", "exclusive");
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let outsiders = answer
        .get("outsiders")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        outsiders
            .iter()
            .any(|row| row.get("line").and_then(Value::as_u64) == Some(9)),
        "{answer:?}"
    );
}

#[test]
fn a_callee_used_by_an_anonymous_callback_elsewhere_is_kept_with_its_import() {
    let test_file = "import test from 'node:test'\nimport { parseJsonText } from './summarize.mjs'\n\ntest('parses', () => {\n  parseJsonText('{}')\n})\n";
    let root = fixture(
        "js-callback",
        &[
            PACKAGE,
            (
                "src/summarize.mjs",
                "export function parseJsonText(text) {\n  return JSON.parse(text)\n}\n\nfunction readJsonFiles(names) {\n  return names.map((name) => parseJsonText(name))\n}\n",
            ),
            ("src/summarize.test.mjs", test_file),
        ],
    );
    let (planned, state) = plan_for(&root, "src/summarize.mjs", "readJsonFiles", "exclusive");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    assert!(
        !deleted_labels(&planned)
            .iter()
            .any(|label| label == "parseJsonText"),
        "{planned:?}"
    );
    assert!(
        kept_reason(&planned, "parseJsonText").is_some(),
        "{planned:?}"
    );
    apply_plan(&state, &planned);
    let source = read(&root, "src/summarize.mjs");
    assert!(
        source.contains("export function parseJsonText("),
        "{source}"
    );
    assert!(!source.contains("readJsonFiles"), "{source}");
    assert!(balanced(&source), "{source}");
    assert_eq!(read(&root, "src/summarize.test.mjs"), test_file);
}

#[test]
fn the_planner_refuses_a_plan_that_would_not_parse() {
    let root = fixture(
        "py-empty-class",
        &[(
            "pkg/holder.py",
            "class Holder:\n    def only(self):\n        return 1\n",
        )],
    );
    let (answer, _) = plan_for(&root, "pkg/holder.py", "only", "exclusive");
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let reason = answer
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(reason.contains("parse"), "{answer:?}");
}

const ROUTES: &str = concat!(
    "const app = {\n",
    "  get(path, handler) {\n",
    "    return handler\n",
    "  },\n",
    "}\n",
    "\n",
    "function stamp() {\n",
    "  return Date.now()\n",
    "}\n",
    "\n",
    "function renderHealth() {\n",
    "  return { ok: true, at: stamp() }\n",
    "}\n",
    "\n",
    "/**\n",
    " * Health handler.\n",
    " */\n",
    "export function health() {\n",
    "  return renderHealth()\n",
    "}\n",
    "\n",
    "export function metrics() {\n",
    "  return { at: stamp() }\n",
    "}\n",
    "\n",
    "app.get('/health', health)\n",
    "app.get('/metrics', metrics)\n",
);

#[test]
fn jsdoc_goes_with_the_deleted_handler() {
    let root = fixture("js-jsdoc", &[PACKAGE, ("scripts/routes.mjs", ROUTES)]);
    let engine = open(&root);
    let state = engine.state().clone();
    let Some(id) = endpoint(&state, "/health") else {
        panic!("the route is missing from the graph");
    };
    let planned = RefactorSession::read_only()
        .call(
            &state,
            "delete_closure",
            &json!({"symbol": id, "scope": "exclusive"}),
        )
        .expect("declared tool");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "scripts/routes.mjs");
    assert_eq!(
        source,
        concat!(
            "const app = {\n",
            "  get(path, handler) {\n",
            "    return handler\n",
            "  },\n",
            "}\n",
            "\n",
            "function stamp() {\n",
            "  return Date.now()\n",
            "}\n",
            "\n",
            "export function metrics() {\n",
            "  return { at: stamp() }\n",
            "}\n",
            "\n",
            "app.get('/metrics', metrics)\n",
        ),
        "{source}"
    );
}

#[test]
fn a_bare_route_path_suggests_the_endpoint() {
    let root = fixture("js-bare-path", &[PACKAGE, ("scripts/routes.mjs", ROUTES)]);
    let engine = open(&root);
    let Some(id) = endpoint(engine.state(), "/health") else {
        panic!("the route is missing from the graph");
    };
    let answer = call(&root, &json!({"symbol": "/health"}));
    assert_eq!(status_of(&answer), "NOT_FOUND", "{answer:?}");
    let candidates = answer
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        candidates
            .iter()
            .any(|item| item.as_str() == Some(id.as_str())),
        "{answer:?}"
    );
    assert_eq!(
        answer.get("candidateCount").and_then(Value::as_u64),
        Some(1),
        "{answer:?}"
    );
}

const DECORATED: &str = concat!(
    "def traced(fn):\n",
    "    return fn\n",
    "\n",
    "\n",
    "def bump(v):\n",
    "    return v + 1\n",
    "\n",
    "\n",
    "@traced\n",
    "def unused_decorated(v):\n",
    "    return bump(v)\n",
    "\n",
    "\n",
    "def mapper(values):\n",
    "    return list(map(bump, values))\n",
);

#[test]
fn python_deletes_the_whole_block_with_its_decorator_and_keeps_a_value_used_callee() {
    let root = fixture("py-block", &[("scripts/fixture_py.py", DECORATED)]);
    let (planned, state) = plan_for(
        &root,
        "scripts/fixture_py.py",
        "unused_decorated",
        "exclusive",
    );
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    assert!(
        !deleted_labels(&planned).iter().any(|label| label == "bump"),
        "bump is still passed to map(): {planned:?}"
    );
    assert!(kept_reason(&planned, "bump").is_some(), "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "scripts/fixture_py.py");
    assert!(python_blocks_hold(&source), "{source}");
    assert!(!source.contains("unused_decorated"), "{source}");
    assert!(!source.contains("@traced"), "{source}");
    assert!(!source.contains("return bump(v)"), "{source}");
    assert!(
        source.contains("def bump(v):\n    return v + 1\n"),
        "{source}"
    );
    assert!(source.contains("def traced(fn):"), "{source}");
    assert!(source.contains("list(map(bump, values))"), "{source}");
}

#[test]
fn a_python_function_passed_as_a_value_is_not_deleted() {
    let root = fixture(
        "py-value",
        &[(
            "scripts/fixture_py.py",
            "def bump(v):\n    return v + 1\n\n\ndef mapper(values):\n    return list(map(bump, values))\n",
        )],
    );
    let (answer, _) = plan_for(&root, "scripts/fixture_py.py", "bump", "exclusive");
    assert_eq!(status_of(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_javascript_function_passed_as_a_callback_is_not_deleted() {
    let root = fixture(
        "js-value",
        &[
            PACKAGE,
            (
                "scripts/fixture-values.mjs",
                "function double(v) {\n  return v * 2\n}\n\nexport function run(values) {\n  return values.map(double)\n}\n",
            ),
        ],
    );
    let (answer, _) = plan_for(&root, "scripts/fixture-values.mjs", "double", "exclusive");
    assert_eq!(status_of(&answer), "UNPROVEN", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_callee_bound_by_a_framework_decorator_is_kept() {
    let root = fixture(
        "py-binding",
        &[(
            "pkg/conftest_like.py",
            "import pytest\n\n\ndef seed():\n    return helper()\n\n\n@pytest.fixture\ndef helper():\n    return 1\n",
        )],
    );
    let (planned, state) = plan_for(&root, "pkg/conftest_like.py", "seed", "exclusive");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    let reason = kept_reason(&planned, "helper").unwrap_or_default();
    assert!(reason.contains("pytest.fixture"), "{planned:?}");
    apply_plan(&state, &planned);
    let source = read(&root, "pkg/conftest_like.py");
    assert!(python_blocks_hold(&source), "{source}");
    assert!(!source.contains("def seed"), "{source}");
    assert!(
        source.contains("@pytest.fixture\ndef helper():"),
        "{source}"
    );
}

#[test]
fn a_program_entry_point_is_not_deleted() {
    let root = fixture(
        "rust-main",
        &[
            CARGO,
            (
                "src/main.rs",
                "fn main() {\n    println!(\"{}\", banner());\n}\n\nfn banner() -> &'static str {\n    \"probe\"\n}\n",
            ),
        ],
    );
    let (answer, _) = plan_for(&root, "src/main.rs", "main", "exclusive");
    assert_eq!(status_of(&answer), "BLOCKED", "{answer:?}");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

#[test]
fn a_declaration_whose_end_is_not_proven_is_never_deleted() {
    let source =
        "def seed():\n    return helper()\n\n\ndef helper():\n    return \"\"\"never closed\n";
    let root = fixture("py-open", &[("pkg/open.py", source)]);
    let (planned, _) = plan_for(&root, "pkg/open.py", "seed", "exclusive");
    assert_eq!(status_of(&planned), "PLANNED", "{planned:?}");
    assert!(
        !deleted_labels(&planned)
            .iter()
            .any(|label| label == "helper"),
        "{planned:?}"
    );
    let reason = kept_reason(&planned, "helper").unwrap_or_default();
    assert!(reason.contains("not proven"), "{planned:?}");

    let (refused, _) = plan_for(&root, "pkg/open.py", "helper", "exclusive");
    assert_eq!(status_of(&refused), "BLOCKED", "{refused:?}");
    assert!(refused.get("plan").is_none(), "{refused:?}");
    assert_eq!(read(&root, "pkg/open.py"), source);
}

fn file_node(state: &RepositoryState, path: &str) -> Option<String> {
    state
        .graph()
        .nodes()
        .iter()
        .find(|node| node.kind == NodeKind::File && node.label == path)
        .map(|node| node.id.as_str().to_owned())
}

fn balanced(source: &str) -> bool {
    let mut depth = 0_i32;
    for character in source.chars() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn apply(
    session: &RefactorSession,
    state: &RepositoryState,
    root: &std::path::Path,
    planned: &Value,
) -> String {
    let plan = planned.get("plan").expect("plan").clone();
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("declared tool");
    assert_eq!(
        status_of(&preview),
        "PREVIEW_OK",
        "the edited bytes did not match the files: {preview:?}"
    );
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
        .expect("declared tool");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
    fs::read_to_string(root.join("src/service.js")).expect("file")
}
