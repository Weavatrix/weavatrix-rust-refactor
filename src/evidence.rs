//! Risk signals that make an absence of references unprovable.
//!
//! None of these say a symbol *is* used. They say the graph cannot see whether it is — dynamic
//! dispatch, reflection, a framework entry point, a public surface with consumers outside this
//! repository. Reporting them by name is the difference between "unproven" and a bare "no".

use std::fs;
use std::path::Path;
use weavatrix_graph::AttributeValue;
use weavatrix_rust::{Node, NodeKind};

/// Bytes of a declaring file this scan will read. A declaration that lives in a file larger than
/// this is a review problem of its own; refusing to read it is safer than a partial scan that
/// silently misses the pattern it was looking for.
const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;

const DYNAMIC_PATTERNS: [&str; 6] = [
    "require(",
    "import(",
    "eval(",
    "Function(",
    "libloading",
    "dlopen",
];

const REFLECTION_PATTERNS: [&str; 6] = [
    "Reflect.",
    "getattr(",
    "__getattr__",
    "std::any::",
    "TypeId::of",
    "Any>::downcast",
];

/// Global lookups by a computed name: Python `globals()["_handle_" + kind]`, `vars(module)`,
/// `locals()`, `__import__(name)`; JavaScript `globalThis[name]` and `window[name]`.
///
/// They are builtins, called bare: `std::env::vars()` or `obj.locals(` is a different function.
const BUILTIN_LOOKUPS: [&str; 6] = [
    "globals(",
    "locals(",
    "vars(",
    "__import__(",
    "globalThis[",
    "window[",
];

/// Member lookups by a computed name: Python `importlib.import_module(name)` and
/// `sys.modules[name]`; Java `Class.forName(...).getMethod(name)`; Go `MethodByName(name)`;
/// C# `GetMethod(name)` and `InvokeMember(name)`.
const MEMBER_LOOKUPS: [&str; 8] = [
    "import_module(",
    "sys.modules[",
    "forName(",
    "getMethod(",
    "getDeclaredMethod(",
    "MethodByName(",
    "GetMethod(",
    "InvokeMember(",
];

/// Whether `text` looks a declaration up by a computed name: one of [`MEMBER_LOOKUPS`] with no
/// identifier character right before it (`targetMethod(` is not `getMethod(`), or one of
/// [`BUILTIN_LOOKUPS`] not reached through a path or a receiver either.
fn looks_up_by_name(text: &str) -> bool {
    let found = |patterns: &[&str], excluded: &dyn Fn(char) -> bool| {
        patterns.iter().any(|pattern| {
            text.match_indices(pattern)
                .any(|(at, _)| !text[..at].chars().next_back().is_some_and(excluded))
        })
    };
    let identifier = |before: char| before.is_alphanumeric() || matches!(before, '_' | '$');
    found(&MEMBER_LOOKUPS, &identifier)
        || found(&BUILTIN_LOOKUPS, &|before| {
            identifier(before) || matches!(before, '.' | ':')
        })
}

/// One named signal and what the scan found.
pub struct RiskSignal {
    pub signal: &'static str,
    pub status: &'static str,
    blocking: bool,
}

/// The risk assessment for one declaration.
pub struct Risk(Vec<RiskSignal>);

impl Risk {
    /// Assesses a declaration against its own source, when the source could be read.
    #[must_use]
    pub fn assess(node: &Node, source: Option<&str>) -> Self {
        let public = matches!(node.kind, NodeKind::File)
            || matches!(
                node.attributes.get("exported"),
                Some(AttributeValue::Bool(true))
            );
        let unread = source.is_none();
        let contains = |patterns: &[&str]| {
            source.is_some_and(|text| patterns.iter().any(|pattern| text.contains(pattern)))
        };
        let reflects = contains(&REFLECTION_PATTERNS) || source.is_some_and(looks_up_by_name);
        Self(vec![
            RiskSignal {
                signal: "EXTERNAL_CONSUMERS",
                status: if public {
                    "NOT_POSSIBLE_FROM_REPOSITORY_GRAPH"
                } else {
                    "NOT_APPLICABLE_INTERNAL"
                },
                blocking: public,
            },
            RiskSignal {
                signal: "DYNAMIC_LOADING",
                status: status_for(unread, contains(&DYNAMIC_PATTERNS)),
                blocking: unread || contains(&DYNAMIC_PATTERNS),
            },
            RiskSignal {
                signal: "REFLECTION",
                status: status_for(unread, reflects),
                blocking: unread || reflects,
            },
            RiskSignal {
                // Incoming use edges are the exact reference check. A private symbol with none
                // of them is safe to review; this signal no longer blocks that proof.
                signal: "EXACT_REFERENCES",
                status: "CHECKED_AGAINST_GRAPH_EDGES",
                blocking: false,
            },
        ])
    }

    /// The same assessment for a symbol published through what holds it — a public member of
    /// an exported type — which consumers outside this repository reach as they reach anything
    /// exported.
    #[must_use]
    pub fn published(mut self, published: bool) -> Self {
        if published {
            for signal in &mut self.0 {
                if signal.signal == "EXTERNAL_CONSUMERS" {
                    signal.status = "NOT_POSSIBLE_FROM_REPOSITORY_GRAPH";
                    signal.blocking = true;
                }
            }
        }
        self
    }

    /// Signal names that stop this from being a proof.
    #[must_use]
    pub fn blocking(&self) -> Vec<&'static str> {
        self.0
            .iter()
            .filter(|signal| signal.blocking)
            .map(|signal| signal.signal)
            .collect()
    }

    /// The full assessment, reported whatever the verdict.
    #[must_use]
    pub fn report(&self) -> blazingly_json::Value {
        blazingly_json::Value::Array(
            self.0
                .iter()
                .map(|signal| blazingly_json::json!({"signal": signal.signal, "status": signal.status}))
                .collect(),
        )
    }
}

const fn status_for(unread: bool, present: bool) -> &'static str {
    if unread {
        "NOT_CHECKED_SOURCE_UNAVAILABLE"
    } else if present {
        "PRESENT"
    } else {
        "NOT_OBSERVED_IN_DECLARING_FILE"
    }
}

/// The repository-relative file a node was declared in.
#[must_use]
pub fn declaring_file(node: &Node) -> Option<String> {
    node.span.as_ref().map(|span| span.file.clone())
}

/// Reads a declaring file, or `None` when it is missing, too large, or not valid UTF-8.
///
/// A caller that gets `None` must report the risk as unchecked rather than as absent.
#[must_use]
pub fn read_source(root: &Path, file: &str) -> Option<String> {
    let path = root.join(file);
    if fs::metadata(&path).ok()?.len() > MAX_SOURCE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::{Risk, status_for};
    use weavatrix_rust::{Node, NodeKind};

    fn node() -> Node {
        Node::new("src/a.rs#one", "one", NodeKind::Function).expect("node")
    }

    #[test]
    fn graph_edges_are_the_exact_reference_check() {
        let risk = Risk::assess(&node(), Some("fn one() {}\n"));
        assert!(
            !risk.blocking().contains(&"EXACT_REFERENCES"),
            "a private symbol with a readable file is not blocked by the reference signal"
        );
    }

    #[test]
    fn unreadable_source_is_unchecked_not_absent() {
        let risk = Risk::assess(&node(), None);
        assert!(risk.blocking().contains(&"DYNAMIC_LOADING"));
        assert!(risk.blocking().contains(&"REFLECTION"));
        assert_eq!(status_for(true, false), "NOT_CHECKED_SOURCE_UNAVAILABLE");
    }

    #[test]
    fn observed_dynamic_code_is_reported_present() {
        let risk = Risk::assess(&node(), Some("let m = require('./x');\n"));
        let report = risk.report();
        let dynamic = report
            .as_array()
            .and_then(|signals| {
                signals.iter().find(|signal| {
                    signal.get("signal").and_then(|value| value.as_str()) == Some("DYNAMIC_LOADING")
                })
            })
            .and_then(|signal| signal.get("status").and_then(|value| value.as_str()));
        assert_eq!(dynamic, Some("PRESENT"));
    }

    #[test]
    fn a_lookup_by_computed_name_is_reflection() {
        for source in [
            "def run(kind):\n    return globals()[\"_handle_\" + kind]()\n",
            "handler = vars(module).get(name)\n",
            "x = locals()[name]\n",
            "m = importlib.import_module(name)\n",
            "m = __import__(name)\n",
            "f = sys.modules[__name__]\n",
            "globalThis[name]()\n",
            "Class.forName(n).getMethod(m)\n",
            "v.MethodByName(name)\n",
        ] {
            let risk = Risk::assess(&node(), Some(source));
            assert!(risk.blocking().contains(&"REFLECTION"), "{source}");
        }
        for source in [
            "let env = env_vars(path);\n",
            "fn targetMethod() {}\n",
            "const myglobals = 1\n",
            "for (key, value) in std::env::vars() {}\n",
            "let scope = frame.locals();\n",
        ] {
            let risk = Risk::assess(&node(), Some(source));
            assert!(!risk.blocking().contains(&"REFLECTION"), "{source}");
        }
    }

    #[test]
    fn every_signal_is_reported_whatever_the_verdict() {
        let risk = Risk::assess(&node(), Some("fn one() {}\n"));
        assert_eq!(risk.report().as_array().map(Vec::len), Some(4));
    }
}
