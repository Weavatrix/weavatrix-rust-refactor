//! The function and method declarations a duplicate family is made of.
//!
//! Each one carries what decides whether it may go: its full extent (attributes, decorators and
//! docs included), the attributes that make two equal bodies different items (`#[cfg(windows)]`
//! against `#[cfg(not(windows))]`), the binding that calls it without naming it (`main`,
//! `#[test]`, `@app.route`), and the lines the graph's use edges point at.

use super::scope::{Sources, indentation_scoped};
use crate::declaration::{locate, removal_span};
use crate::evidence::Risk;
use crate::operations::name_net::{bare_name, binding};
use crate::operations::text_scan::{TriviaKind, trivia};
use std::collections::BTreeSet;
use std::path::Path;
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// One located function or method declaration.
#[derive(Clone, Debug)]
pub(super) struct Decl {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub method: bool,
    pub file: String,
    pub line: u32,
    /// First byte of the attached attributes, decorators and docs.
    pub leading: usize,
    pub start: usize,
    pub end: usize,
    /// `source[start..end]`: equal text is what makes two declarations one family.
    pub text: String,
    /// The attached attributes and decorators, one trimmed line each, comments and docs left
    /// out: equal text under different attributes is two different items.
    pub attached: String,
    /// The bytes a deletion removes, or `None` when they cannot be proven.
    pub removal: Option<(usize, usize)>,
    /// What calls it without naming it: an entry point or a framework binding.
    pub bound: Option<String>,
    /// What runs *this copy* where it is written — an attribute, a decorator, a Go `init` — as
    /// opposed to a name the runtime calls (`main`, `__str__`), which reaches only the last of
    /// several definitions in one scope.
    pub each_copy_bound: Option<String>,
    /// Why no evidence inside this repository can clear it: exported, or loads code dynamically.
    pub pinned: Option<&'static str>,
    /// Whether a use edge from outside its own declaration targets it.
    pub used: bool,
    /// The `(file, first line, last line)` each such edge points at.
    pub uses: Vec<(String, u32, u32)>,
    /// Whether it starts at column 0: an item of its file's own module, not of a nested block.
    pub top_level: bool,
}

impl Decl {
    /// Whether `start..end` of `file` lies inside this declaration, attached trivia included.
    pub(super) fn covers(&self, file: &str, start: usize, end: usize) -> bool {
        self.file == file && start >= self.leading && end <= self.end
    }
}

/// Every function and method the graph indexed whose full extent is proven.
pub(super) fn declarations(state: &RepositoryState, sources: &mut Sources<'_>) -> Vec<Decl> {
    let graph = state.graph();
    let mut seen = BTreeSet::<(String, usize, usize)>::new();
    let mut found = Vec::new();
    for node in graph.nodes() {
        if !matches!(node.kind, NodeKind::Function | NodeKind::Method) {
            continue;
        }
        let Some(span) = node.span.as_ref() else {
            continue;
        };
        let Some(source) = sources.text(&span.file) else {
            continue;
        };
        let name = bare_name(&node.label);
        let Some(range) = locate(&source, &span.file, name, span.start.line) else {
            continue;
        };
        if !range.end_proven || !seen.insert((span.file.clone(), range.start, range.end)) {
            continue;
        }
        let (Some(text), Some(leading)) = (
            source.get(range.start..range.end),
            source.get(range.leading..range.start),
        ) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let Some(index) = graph.node_index(node.id.as_str()) else {
            continue;
        };
        let file = span.file.replace('\\', "/");
        let lines = (line_of(&source, range.leading), line_of(&source, range.end));
        let (used, sites) = use_sites(graph, index, node.id.as_str(), &file, lines);
        let blocking = Risk::assess(node, Some(text)).blocking();
        let pinned = if blocking.contains(&"EXTERNAL_CONSUMERS") {
            Some("exported symbol may have callers outside this repository")
        } else if blocking.contains(&"DYNAMIC_LOADING") || blocking.contains(&"REFLECTION") {
            Some("the body can load code dynamically")
        } else {
            None
        };
        let bound = binding(name, leading).or_else(|| runtime_bound(&file, name, leading));
        // `binding` with no name reads the attached attributes and decorators alone.
        let each_copy_bound = binding("", leading).or_else(|| runtime_bound(&file, name, leading));
        let attached = attached(&file, leading);
        found.push(Decl {
            id: node.id.as_str().to_owned(),
            name: name.to_owned(),
            kind: node.kind.as_str().to_owned(),
            method: node.kind == NodeKind::Method,
            file,
            line: span.start.line,
            leading: range.leading,
            start: range.start,
            end: range.end,
            text: text.to_owned(),
            attached,
            removal: removal_span(&source, &range),
            bound,
            each_copy_bound,
            pinned,
            used,
            uses: sites,
            top_level: range.start == 0 || source[..range.start].ends_with('\n'),
        });
    }
    drop_nested(found)
}

fn line_of(source: &str, offset: usize) -> u32 {
    u32::try_from(source[..offset.min(source.len())].matches('\n').count() + 1).unwrap_or(u32::MAX)
}

/// The attached trivia that makes an item what it is — its attributes and decorators, one
/// trimmed line each — normalized for comparison.
///
/// Comments and docs (`//`, `///`, `/** */`, `#`, `#[doc = ...]`) do not change what an item
/// is, so two copies that differ only there are still one family; the deletion removes the
/// candidate's own comments with it.
fn attached(path: &str, leading: &str) -> String {
    let mut code = String::with_capacity(leading.len());
    let mut cursor = 0;
    for (start, end, kind) in trivia(leading, indentation_scoped(path)) {
        if matches!(kind, TriviaKind::Comment) && start >= cursor {
            code.push_str(leading.get(cursor..start).unwrap_or_default());
            cursor = end;
        }
    }
    code.push_str(leading.get(cursor..).unwrap_or_default());
    code.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("#[doc"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a language runtime or a test runner calls by convention, with no attribute to show it.
///
/// Go runs every `func init()` of a package when it loads — several may share one file, and all
/// of them run — and `go test` runs `TestX`, `BenchmarkX`, `ExampleX` and `FuzzX` in `_test.go`
/// files; `//export` and `//go:linkname` bind a Go function by name. pytest collects `test*`
/// functions from test modules and `conftest.py`. A C# attribute (`[Fact]`, `[HttpGet]`) binds
/// the way a Rust one does.
fn runtime_bound(file: &str, name: &str, leading: &str) -> Option<String> {
    let path = Path::new(file);
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let directive = |heads: &[&str]| {
        leading
            .lines()
            .map(str::trim)
            .find(|line| heads.iter().any(|head| line.starts_with(head)))
            .map(str::to_owned)
    };
    match extension {
        "go" if name == "init" => {
            Some("`init` is run by the Go runtime when its package loads, every copy".to_owned())
        }
        "go" if stem.ends_with("_test")
            && ["Test", "Benchmark", "Example", "Fuzz"]
                .iter()
                .any(|prefix| go_test_name(name, prefix)) =>
        {
            Some(format!("`go test` runs `{name}` by its name"))
        }
        "go" => directive(&["//export ", "//go:linkname"])
            .map(|line| format!("bound by the directive `{line}`")),
        "py" if name.starts_with("test")
            && (stem.starts_with("test")
                || stem.ends_with("_test")
                || stem.ends_with("_tests")
                || stem == "conftest") =>
        {
            Some(format!("pytest collects `{name}` by its name"))
        }
        "cs" => directive(&["["]).map(|line| format!("bound by the attribute `{line}`")),
        _ => None,
    }
}

fn go_test_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|rest| !rest.chars().next().is_some_and(char::is_lowercase))
}

/// The use edges that target a declaration, without containment, method membership, or the
/// declaration's own recursion.
fn use_sites(
    graph: &weavatrix_graph::Graph,
    index: weavatrix_graph::NodeIndex,
    id: &str,
    file: &str,
    (first, last): (u32, u32),
) -> (bool, Vec<(String, u32, u32)>) {
    let mut referenced = false;
    let mut sites = Vec::new();
    for edge in graph.incoming_at(index) {
        if matches!(edge.kind, EdgeKind::Contains | EdgeKind::Method) || edge.source.as_str() == id
        {
            continue;
        }
        match edge.provenance.span.as_ref() {
            Some(span)
                if span.file.replace('\\', "/") == file
                    && span.start.line >= first
                    && span.end.line <= last => {}
            Some(span) => {
                referenced = true;
                sites.push((span.file.replace('\\', "/"), span.start.line, span.end.line));
            }
            None => referenced = true,
        }
    }
    (referenced, sites)
}

/// Declarations nested in another one go with it; they are never a family of their own.
fn drop_nested(decls: Vec<Decl>) -> Vec<Decl> {
    let nested = |decl: &Decl| {
        decls.iter().any(|other| {
            other.file == decl.file
                && other.start <= decl.start
                && other.end >= decl.end
                && (other.start != decl.start || other.end != decl.end)
        })
    };
    let keep = decls.iter().map(|decl| !nested(decl)).collect::<Vec<_>>();
    decls
        .into_iter()
        .zip(keep)
        .filter_map(|(decl, keep)| keep.then_some(decl))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{attached, runtime_bound};

    #[test]
    fn attached_trivia_is_compared_line_by_line_without_indentation() {
        assert_eq!(
            attached("a.rs", "    #[inline]\n    /// Doc.\n    "),
            "#[inline]"
        );
        assert_ne!(
            attached("a.rs", "#[cfg(windows)]\n"),
            attached("a.rs", "#[cfg(not(windows))]\n")
        );
        assert_ne!(
            attached("a.rs", "#[cfg(feature = \"a\")]\n"),
            attached("a.rs", "#[cfg(feature = \"b\")]\n")
        );
    }

    #[test]
    fn comments_and_docs_do_not_make_a_different_item() {
        for leading in [
            "",
            "/// Nine.\n",
            "// Same helper as side_a.\n",
            "/** Nine. */\n",
            "#[doc = \"Nine.\"]\n",
        ] {
            assert_eq!(attached("a.rs", leading), "", "{leading}");
        }
        assert_eq!(attached("a.py", "# Twice.\n@cache\n"), "@cache");
        assert_eq!(
            attached("a.rs", "/// A.\n#[allow(\n    clippy::all, // why\n)]\n"),
            "#[allow(\nclippy::all,\n)]"
        );
    }

    #[test]
    fn runtimes_and_test_runners_bind_by_convention() {
        assert!(runtime_bound("a/a.go", "init", "").is_some());
        assert!(runtime_bound("a/a_test.go", "TestRun", "").is_some());
        assert!(runtime_bound("a/a_test.go", "Testify", "").is_none());
        assert!(runtime_bound("a/a.go", "TestRun", "").is_none());
        assert!(runtime_bound("a/a.go", "Add", "//export Add\n").is_some());
        assert!(runtime_bound("tests/test_a.py", "test_run", "").is_some());
        assert!(runtime_bound("scripts/a.py", "test_run", "").is_none());
        assert!(runtime_bound("A.cs", "Run", "[Fact]\n").is_some());
        assert!(runtime_bound("a.rs", "init", "").is_none());
    }
}
