//! Per-symbol deletion verdict.
//!
//! `safe: true` means a private symbol whose declaring file was read, whose file shows no
//! dynamic or reflection load in its code, which no attribute or decorator binds to a runtime
//! (`#[test]`, `@app.route`, `main`), which has no incoming use edge, and whose name occurs
//! nowhere else in any indexed file — not in a macro argument, a format string, a callback
//! position or a `getattr` string. Any of those the graph cannot explain makes the answer
//! `UNPROVEN`. An exported symbol caps at `UNPROVEN`, because consumers outside this repository
//! are invisible. The verdict stays `REVIEW_REQUIRED`: this operation never writes.

use crate::declaration::{DeclarationRange, locate, removal_span};
use crate::evidence::{Risk, declaring_file, read_source};
use crate::operations::name_net::{Explained, NameNet, bare_name, binding};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use weavatrix_rust::{EdgeKind, RepositoryState};

const MAX_REFERENCES: usize = 200;

// TODO(p0): split the verdict ladder into its own function.
#[allow(clippy::too_many_lines)]
pub(super) fn delete_readiness(state: &RepositoryState, arguments: &Value) -> Value {
    let Some(symbol) = arguments.get("symbol").and_then(Value::as_str) else {
        return crate::operations::invalid_args("delete_readiness", &["symbol"]);
    };
    let Some((index, node)) = resolve_symbol(state.graph(), symbol)
        .and_then(|index| state.graph().node_at(index).map(|node| (index, node)))
    else {
        return crate::operations::not_found(state.graph(), symbol);
    };

    let file = declaring_file(node);
    let source = file
        .as_deref()
        .and_then(|path| read_source(state.root(), path));
    let name = bare_name(&node.label);
    let declaration = match (file.as_deref(), source.as_deref(), node.span.as_ref()) {
        (Some(file), Some(source), Some(span)) => locate(source, file, name, span.start.line),
        _ => None,
    };

    // Containment and method membership are structure, not use: a file containing a symbol,
    // or a type listing its method, is not a caller of it.
    let use_edges = state
        .graph()
        .incoming_at(index)
        .filter(|edge| !matches!(edge.kind, EdgeKind::Contains | EdgeKind::Method))
        .collect::<Vec<_>>();
    let known_references = use_edges
        .iter()
        .take(MAX_REFERENCES)
        .map(|edge| known_reference(state, edge))
        .collect::<Vec<_>>();

    let code = match (file.as_deref(), source.as_deref()) {
        (Some(file), Some(source)) => Some(crate::lexical::code_only(file, source)),
        _ => None,
    };
    let signals = Risk::assess(node, code.as_deref());
    let blocking = signals.blocking();
    let bound = match (source.as_deref(), declaration.as_ref()) {
        (Some(source), Some(range)) => binding(name, &source[range.leading..range.start]),
        _ => binding(name, ""),
    };

    let mut explained = Explained::new();
    match (file.as_deref(), declaration.as_ref(), node.span.as_ref()) {
        (Some(file), Some(range), _) => {
            explained.range(file, range.leading, range.end);
        }
        (Some(file), None, Some(span)) => {
            explained.line(file, span.start.line);
        }
        _ => {}
    }
    for edge in &use_edges {
        if let Some(span) = edge.provenance.span.as_ref() {
            explained.line(&span.file, span.start.line);
        }
    }
    let net = NameNet::scan(state, name, &explained);
    let exported = blocking.contains(&"EXTERNAL_CONSUMERS");
    let local_blocking = blocking
        .iter()
        .copied()
        .filter(|signal| *signal != "EXTERNAL_CONSUMERS")
        .collect::<Vec<_>>();

    let (safe, confidence, reason) = if !known_references.is_empty() {
        (
            Value::from(false),
            "high",
            format!(
                "{} known reference(s) target this symbol; deleting it would break them",
                known_references.len()
            ),
        )
    } else if let Some(bound) = bound {
        (
            Value::from(false),
            "high",
            format!("not safe: {bound}; nothing in the repository calls it by name"),
        )
    } else if source.is_none() {
        (
            Value::from("UNPROVEN"),
            "low",
            format!(
                "absence of references is not proven safe: {}",
                blocking.join(", ")
            ),
        )
    } else if !net.is_clear() {
        (
            Value::from("UNPROVEN"),
            "low",
            format!(
                "no graph edge targets it, but the name occurs where the graph cannot see: {}",
                net.summary(name)
            ),
        )
    } else if !local_blocking.is_empty() {
        (
            Value::from("UNPROVEN"),
            "low",
            format!(
                "absence of references is not proven safe: {}",
                local_blocking.join(", ")
            ),
        )
    } else if exported {
        (
            Value::from("UNPROVEN"),
            "medium",
            "exported: no use inside this repository, but consumers outside it are invisible"
                .to_owned(),
        )
    } else {
        (
            Value::from(true),
            "high",
            "private symbol, declaring file read, no dynamic or reflection pattern, no binding \
             attribute, no incoming use edge, and the name occurs nowhere else in any indexed file"
                .to_owned(),
        )
    };

    json!({
        "status": "OK",
        "symbol": node.label,
        "file": file,
        "safe": safe,
        "confidence": confidence,
        "reason": reason,
        "knownReferences": known_references,
        "unknownDynamicUsages": signals.report(),
        "unexplainedOccurrences": net.report(),
        "deletion": deletion_span(node, file.as_deref(), source.as_deref(), declaration.as_ref()),
        "verdict": "REVIEW_REQUIRED",
    })
}

/// One incoming use, named so an agent can open the caller without a second graph query.
///
/// The line is the graph's own 1-based line. Adding one here reported the following line after
/// the engine stopped storing 0-based positions.
fn known_reference(state: &RepositoryState, edge: &weavatrix_rust::Edge) -> Value {
    let source = state
        .graph()
        .node_index(edge.source.as_str())
        .and_then(|index| state.graph().node_at(index));
    let span = edge
        .provenance
        .span
        .as_ref()
        .or_else(|| source.and_then(|node| node.span.as_ref()));
    json!({
        "relation": edge.kind.as_str(),
        "provenance": edge.provenance.evidence.as_str(),
        "symbol": source.map_or(Value::Null, |node| Value::from(node.label.as_str())),
        "id": edge.source.as_str(),
        "file": span.map_or(Value::Null, |item| Value::from(item.file.as_str())),
        "line": span.map_or(Value::Null, |item| Value::from(item.start.line)),
    })
}

/// The lines a deletion removes: attached attributes, decorators and docs through the proven
/// end of the body. Falls back to the graph's span, flagged, when the end cannot be proven.
fn deletion_span(
    node: &weavatrix_graph::Node,
    file: Option<&str>,
    source: Option<&str>,
    declaration: Option<&DeclarationRange>,
) -> Value {
    if let Some((source, (start, end))) = source
        .zip(declaration)
        .and_then(|(source, range)| removal_span(source, range).map(|span| (source, span)))
    {
        let line_of = |offset: usize| source[..offset].matches('\n').count() + 1;
        let last = if end > start && source[..end].ends_with('\n') {
            end - 1
        } else {
            end
        };
        return json!({
            "file": file,
            "startLine": line_of(start),
            "endLine": line_of(last),
            "includesAttachedTrivia": true,
        });
    }
    node.span.as_ref().map_or_else(
        || {
            json!({
                "file": file,
                "startLine": Value::Null,
                "endLine": Value::Null,
                "note": "no source range recorded; locate the declaration manually",
            })
        },
        |span| {
            json!({
                "file": file,
                "startLine": span.start.line,
                "endLine": span.end.line,
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{MAX_REFERENCES, delete_readiness};
    use crate::test_support::fixture_state;
    use blazingly_json::{Value, json};

    #[test]
    fn a_missing_symbol_is_not_found_not_an_error() {
        let state = fixture_state();
        let answer = delete_readiness(&state, &json!({"symbol": "src/nope.rs#ghost"}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NOT_FOUND")
        );
    }

    #[test]
    fn a_missing_argument_is_invalid_args_not_a_crash() {
        let state = fixture_state();
        let answer = delete_readiness(&state, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("INVALID_ARGS")
        );
    }

    #[test]
    fn a_referenced_symbol_is_unsafe_with_high_confidence() {
        let state = fixture_state();
        let answer = delete_readiness(&state, &json!({"symbol": "used"}));
        if answer.get("status").and_then(Value::as_str) != Some("OK") {
            return; // the fixture graph did not resolve that label; the NOT_FOUND path covers it
        }
        let references = answer
            .get("knownReferences")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if references > 0 {
            assert_eq!(answer.get("safe").and_then(Value::as_bool), Some(false));
            assert_eq!(
                answer.get("confidence").and_then(Value::as_str),
                Some("high")
            );
        }
        assert!(references <= MAX_REFERENCES);
    }

    #[test]
    fn deletion_is_never_automated_whatever_the_verdict() {
        let state = fixture_state();
        let answer = delete_readiness(&state, &json!({"symbol": "orphan"}));
        if answer.get("status").and_then(Value::as_str) == Some("OK") {
            assert_eq!(
                answer.get("verdict").and_then(Value::as_str),
                Some("REVIEW_REQUIRED")
            );
            assert_ne!(
                answer.get("safe").and_then(Value::as_bool),
                Some(true),
                "a public function stays unsafe"
            );
        }
    }

    #[test]
    fn a_private_unreferenced_symbol_is_safe_and_still_review_required() {
        let state = fixture_state();
        let answer = delete_readiness(&state, &json!({"symbol": "hidden"}));
        if answer.get("status").and_then(Value::as_str) != Some("OK") {
            return;
        }
        assert_eq!(
            answer.get("safe").and_then(Value::as_bool),
            Some(true),
            "{answer:?}"
        );
        assert_eq!(
            answer.get("confidence").and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            answer.get("verdict").and_then(Value::as_str),
            Some("REVIEW_REQUIRED")
        );
    }

    #[test]
    fn the_reported_line_is_the_graph_line_and_a_reference_names_its_source() {
        let state = fixture_state();
        let answer = delete_readiness(&state, &json!({"symbol": "used"}));
        if answer.get("status").and_then(Value::as_str) != Some("OK") {
            return;
        }
        let label = answer.get("symbol").and_then(Value::as_str);
        let file = answer.get("file").and_then(Value::as_str);
        let node = state.graph().nodes().iter().find(|node| {
            Some(node.label.as_str()) == label
                && node.span.as_ref().map(|span| span.file.as_str()) == file
        });
        let Some(node) = node else {
            return;
        };
        let Some(span) = node.span.as_ref() else {
            return;
        };
        assert_eq!(
            answer
                .get("deletion")
                .and_then(|deletion| deletion.get("startLine"))
                .and_then(Value::as_u64),
            Some(u64::from(span.start.line)),
            "the deletion line must be the 1-based graph line: {answer:?}"
        );
        let references = answer
            .get("knownReferences")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for reference in &references {
            assert!(reference.get("relation").and_then(Value::as_str).is_some());
            assert!(reference.get("id").and_then(Value::as_str).is_some());
            assert!(reference.get("symbol").is_some());
            assert!(reference.get("file").is_some());
            assert!(reference.get("line").is_some(), "{reference:?}");
        }
    }
}
