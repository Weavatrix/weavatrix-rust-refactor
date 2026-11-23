//! The repository-wide check every destructive or rewriting operation runs before it claims
//! "nothing else uses this".
//!
//! The graph's edges are the references its extractors understood. A call inside a macro
//! argument, a constant captured by a format string (`"{LIMIT}"`), a function passed as a
//! callback value, a name looked up with `getattr(module, "name")`, an import used only inside a
//! template literal — none of them is an edge. An operation that trusts edges alone deletes or
//! rewrites as if those uses did not exist, and the result fails to compile or breaks at run
//! time.
//!
//! [`NameNet::scan`] reads every indexed file with [`crate::lexical`] and keeps each occurrence
//! of the name that the operation's own evidence does not explain:
//!
//! * an unexplained code or interpolation occurrence ([`crate::lexical::Context::is_code`]) is a possible use
//!   the graph missed. Any one of them turns a "safe to delete" or "unused" verdict into
//!   `UNPROVEN`, and keeps a rewrite's completeness `PARTIAL`;
//! * a string or comment occurrence is uncertain text (`getattr(m, "name")`, a route table, a
//!   doc link). It is reported, and blocks a deletion, but is never itself edited;
//! * a file the scan could not read is reported by name, because "no other use" cannot be
//!   claimed over a file nobody read.
//!
//! An occurrence proves the *name* appears, never that it refers to *this* symbol: a local
//! variable or another type's method may share it. That is the point — the operation cannot tell,
//! so it must not claim.

use crate::lexical::{RepoOccurrence, repository_occurrences};
use blazingly_json::{Value, json};
use weavatrix_rust::RepositoryState;

/// How many occurrences a report lists before it only counts.
const REPORT_CAP: usize = 40;

/// The sites an operation already accounts for: its own declaration, the references it proved
/// and will edit, the lines its graph edges point at.
#[derive(Debug, Default, Clone)]
pub(crate) struct Explained {
    ranges: Vec<(String, usize, usize)>,
    lines: Vec<(String, u32)>,
}

impl Explained {
    /// An empty set: nothing is explained yet.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Explains every occurrence whose name lies inside `start..end` of `file`.
    pub(crate) fn range(&mut self, file: &str, start: usize, end: usize) -> &mut Self {
        self.ranges.push((normalize(file), start, end));
        self
    }

    /// Explains every occurrence on 1-based `line` of `file` (a graph edge's line).
    pub(crate) fn line(&mut self, file: &str, line: u32) -> &mut Self {
        self.lines.push((normalize(file), line));
        self
    }

    /// Whether the occurrence is one of the sites this set accounts for.
    pub(crate) fn covers(&self, found: &RepoOccurrence) -> bool {
        let file = found.file.as_str();
        let occurrence = &found.occurrence;
        self.ranges.iter().any(|(path, start, end)| {
            path == file && occurrence.start >= *start && occurrence.end <= *end
        }) || self
            .lines
            .iter()
            .any(|(path, line)| path == file && *line == occurrence.line)
    }
}

fn normalize(file: &str) -> String {
    file.replace('\\', "/")
}

/// Every occurrence of one name the operation's evidence does not explain.
#[derive(Debug, Default, Clone)]
pub(crate) struct NameNet {
    /// Code and interpolation occurrences nothing explained: possible uses the graph missed.
    pub unexplained: Vec<RepoOccurrence>,
    /// String and comment occurrences nothing explained: uncertain text.
    pub text: Vec<RepoOccurrence>,
    /// Indexed files the scan could not read.
    pub unreadable: Vec<String>,
}

impl NameNet {
    /// Scans every indexed file for `name` and keeps what `explained` does not cover.
    pub(crate) fn scan(state: &RepositoryState, name: &str, explained: &Explained) -> Self {
        let (found, unreadable) = repository_occurrences(state, name);
        let mut net = Self {
            unreadable,
            ..Self::default()
        };
        for occurrence in found {
            if explained.covers(&occurrence) {
                continue;
            }
            if occurrence.occurrence.context.is_code() {
                net.unexplained.push(occurrence);
            } else {
                net.text.push(occurrence);
            }
        }
        net
    }

    /// No unexplained code occurrence and no unread file: the graph's answer stands.
    pub(crate) fn code_is_clear(&self) -> bool {
        self.unexplained.is_empty() && self.unreadable.is_empty()
    }

    /// Nothing unexplained at all, text included: safe to *remove* the name.
    pub(crate) fn is_clear(&self) -> bool {
        self.code_is_clear() && self.text.is_empty()
    }

    /// The occurrences an operation must not claim past, for a refusal or a review list.
    pub(crate) fn report(&self) -> Value {
        json!({
            "unexplainedCode": listed(&self.unexplained),
            "unexplainedCodeCount": self.unexplained.len(),
            "uncertainText": listed(&self.text),
            "uncertainTextCount": self.text.len(),
            "unreadableFiles": self.unreadable,
            "truncated": self.unexplained.len() > REPORT_CAP || self.text.len() > REPORT_CAP,
        })
    }

    /// A one-line reason naming the first site, for a verdict's `reason`.
    pub(crate) fn summary(&self, name: &str) -> String {
        let first = self.unexplained.first().or_else(|| self.text.first());
        let mut parts = Vec::new();
        if !self.unexplained.is_empty() {
            parts.push(format!(
                "{} code occurrence(s) of `{name}` no graph edge explains",
                self.unexplained.len()
            ));
        }
        if !self.text.is_empty() {
            parts.push(format!("{} string/comment occurrence(s)", self.text.len()));
        }
        if !self.unreadable.is_empty() {
            parts.push(format!("{} unreadable file(s)", self.unreadable.len()));
        }
        let site = first.map_or_else(String::new, |found| {
            format!(
                " (first: {}:{} {})",
                found.file,
                found.occurrence.line,
                found.occurrence.context.as_str()
            )
        });
        format!("{}{site}", parts.join(", "))
    }
}

/// The identifier a graph label names: `Type::method()` and `Type.method` are `method`.
pub(crate) fn bare_name(label: &str) -> &str {
    let label = label.trim_end_matches("()");
    label
        .rsplit(['.', ':', '#', '/'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(label)
}

/// What calls a declaration without naming it in code: an entry point or a framework binding.
///
/// `main`, a `#[test]` or `#[no_mangle]` function, a `#[tokio::main]` entry, a Flask
/// `@app.route` handler, a pytest fixture, a Java `@Test` — nothing in the repository calls
/// them, and deleting them still breaks the build, the test suite or the service. `leading` is
/// the declaration's attached trivia (`source[range.leading..range.start]`). Attributes that only
/// tune compilation or lints (`#[inline]`, `#[must_use]`, `#[allow(...)]`, `#[cfg(...)]`,
/// `#[derive(...)]`, `@staticmethod`, `@property`, `@Override`) are not bindings.
pub(crate) fn binding(name: &str, leading: &str) -> Option<String> {
    if name == "main" || name == "__main__" {
        return Some(format!("`{name}` is a program entry point"));
    }
    for line in leading.lines().map(str::trim) {
        if let Some(attribute) = line.strip_prefix("#[") {
            let path = attribute
                .split(['(', ']', '=', ' '])
                .next()
                .unwrap_or_default();
            let head = path.split("::").next().unwrap_or_default();
            if !RUST_INERT.contains(&head) {
                return Some(format!("bound by the attribute `#[{path}]`"));
            }
        } else if let Some(decorator) = line.strip_prefix('@') {
            let path = decorator.split(['(', ' ']).next().unwrap_or_default();
            let head = path.split('.').next().unwrap_or_default();
            let tail = path.rsplit('.').next().unwrap_or_default();
            if !DECORATOR_INERT.contains(&head) && !DECORATOR_INERT.contains(&tail) {
                return Some(format!("bound by the decorator `@{path}`"));
            }
        }
    }
    None
}

/// Rust attributes that tune compilation or lints and bind nothing.
const RUST_INERT: [&str; 18] = [
    "inline",
    "must_use",
    "allow",
    "warn",
    "deny",
    "expect",
    "forbid",
    "doc",
    "cfg",
    "cfg_attr",
    "track_caller",
    "cold",
    "derive",
    "repr",
    "deprecated",
    "non_exhaustive",
    "rustfmt",
    "clippy",
];

/// Decorators and annotations that change how a function is called, not whether it is.
const DECORATOR_INERT: [&str; 14] = [
    "staticmethod",
    "classmethod",
    "property",
    "abstractmethod",
    "functools",
    "cache",
    "cached_property",
    "lru_cache",
    "wraps",
    "overload",
    "override",
    "typing",
    "Override",
    "dataclass",
];

fn listed(found: &[RepoOccurrence]) -> Value {
    Value::Array(
        found
            .iter()
            .take(REPORT_CAP)
            .map(|found| {
                json!({
                    "file": found.file,
                    "line": found.occurrence.line,
                    "context": found.occurrence.context.as_str(),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::{Explained, NameNet};
    use crate::test_support::{fixture_repository, remove_fixture_path};

    fn net_for(files: &[(&str, &str)], name: &str, explain: impl Fn(&mut Explained)) -> NameNet {
        let root = fixture_repository(&format!("name-net-{name}"), files);
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let mut explained = Explained::new();
        explain(&mut explained);
        let net = NameNet::scan(engine.state(), name, &explained);
        remove_fixture_path(&root);
        net
    }

    const MANIFEST: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );

    #[test]
    fn a_call_inside_a_macro_argument_is_an_unexplained_code_occurrence() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "fn span() -> u32 {\n    1\n}\n\npub fn run() -> String {\n    format!(\"{}\", span())\n}\n",
                ),
            ],
            "span",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert_eq!(net.unexplained.len(), 1, "{net:?}");
        assert_eq!(net.unexplained[0].occurrence.line, 6);
        assert!(!net.code_is_clear());
    }

    #[test]
    fn a_constant_captured_by_a_format_string_is_a_possible_use() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "const LIMIT: usize = 3;\n\npub fn say() -> String {\n    format!(\"max {LIMIT}\")\n}\n",
                ),
            ],
            "LIMIT",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert_eq!(net.unexplained.len(), 1, "{net:?}");
        assert!(net.unexplained[0].occurrence.context.is_code());
    }

    #[test]
    fn explained_ranges_and_lines_are_not_reported() {
        let source = "fn helper() {}\n\npub fn run() {\n    helper();\n}\n";
        let net = net_for(
            &[MANIFEST, ("src/lib.rs", "mod a;\n"), ("src/a.rs", source)],
            "helper",
            |explained| {
                explained.range("src/a.rs", 0, 14).line("src/a.rs", 4);
            },
        );
        assert!(net.is_clear(), "{net:?}");
    }

    #[test]
    fn bare_names_drop_the_owner_and_the_call_parentheses() {
        assert_eq!(super::bare_name("Source::code()"), "code");
        assert_eq!(super::bare_name("Widget.render"), "render");
        assert_eq!(super::bare_name("helper"), "helper");
    }

    #[test]
    fn entry_points_and_framework_bindings_are_named_and_lint_attributes_are_not() {
        assert!(super::binding("main", "").is_some());
        assert!(super::binding("t", "#[test]\n").is_some());
        assert!(super::binding("run", "#[tokio::main]\n").is_some());
        assert!(super::binding("h", "@app.route(\"/\")\n").is_some());
        assert!(super::binding("f", "/// Docs.\n#[inline]\n#[must_use]\n").is_none());
        assert!(super::binding("f", "#[allow(clippy::x)]\n#[cfg(test)]\n").is_none());
        assert!(super::binding("f", "@staticmethod\n").is_none());
        assert!(super::binding("f", "@functools.lru_cache(maxsize=1)\n").is_none());
    }

    #[test]
    fn a_name_in_a_string_is_uncertain_text_not_code() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "fn normalize() {}\n\npub fn table() -> &'static str {\n    \"normalize\"\n}\n",
                ),
            ],
            "normalize",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert!(net.code_is_clear(), "{net:?}");
        assert!(!net.is_clear());
        assert_eq!(net.text.len(), 1);
        let summary = net.summary("normalize");
        assert!(summary.contains("string/comment"), "{summary}");
    }
}
