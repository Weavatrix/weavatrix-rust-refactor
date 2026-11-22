//! Turning what an agent typed into exactly one graph node.
//!
//! Resolution is deliberately narrow. An exact id wins; anything else wins only when exactly one
//! node matches it. An ambiguous query resolves to nothing rather than to the first match,
//! because picking one silently is how a refactor edits the wrong symbol — the same trap the
//! benchmark caught, where two files declared the same name and only one of them was the target.
//!
//! # Accepted query forms
//!
//! 1. **An exact node id** — `symbol:src/core.ts#function:resolveTarget@2:1`, `file:src/a.rs`,
//!    `repo:name`. Every node kind resolves by its exact id, and nothing else beats it.
//! 2. **A unique label** — `resolveTarget`, `GET /users`, `src/a.rs` (a file's label is its
//!    repository-relative path).
//! 3. **A unique id suffix that starts on a segment boundary** — the query must equal the whole
//!    id, or the character just before the matched suffix must be one of `#` `:` `/` `\` `.` `@`
//!    (a query that itself starts with one of those is its own boundary). So `cb` matches
//!    `…#function:cb@2:8` but never `repo:repo-cb`, and `users` never matches
//!    `domain:endpoint:GET__users`. A suffix must name something: a query with no letter or
//!    `_` in it (`3:1`) never suffix-matches, and on a `File` node only a path separator is a
//!    boundary, so `rs` does not select the one `.rs` file of a repository.
//! 4. **The documented file form** `file#name`, `file#name@line`, `file#name@line:col`, with an
//!    optional `symbol:` prefix and an optional `kind:` before the name
//!    (`src/core.ts#function:resolveTarget@2`). `file` is repository-relative with forward or
//!    back slashes. It matches nodes whose span is in that file, whose label is `name`, and —
//!    when given — whose span starts on `line` (and `col`, a 1-based byte column).
//!
//! `Repository` nodes resolve by exact id only. `Module` and `Package` nodes resolve by exact id
//! or the file form (a module declaration has a span; a package does not), never by label or
//! suffix: a Rust `mod cb;` sharing a name with `fn cb` is not what a bare `cb` means.

use weavatrix_graph::{Graph, Node, NodeIndex, NodeKind};

/// The characters that may precede a matched id suffix.
const BOUNDARIES: [char; 6] = ['#', ':', '/', '\\', '.', '@'];

/// How many candidate ids a refusal carries.
const MOST_CANDIDATES: usize = 8;

/// Resolves `query` to one node, or `None` when it matches nothing or more than one thing.
///
/// See the module documentation for the accepted forms. An exact id always wins; otherwise the
/// match must be unique across every rule at once, so a label and a suffix that name two
/// different nodes refuse rather than pick.
#[must_use]
pub fn resolve_symbol(graph: &Graph, query: &str) -> Option<NodeIndex> {
    let indexed = |slot: usize| NodeIndex::new(u32::try_from(slot).unwrap_or(u32::MAX));
    let nodes = graph.nodes();
    if let Some(slot) = nodes.iter().position(|node| node.id.as_str() == query) {
        return Some(indexed(slot));
    }
    let form = FileForm::parse(query);
    let mut matches = nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| matches(node, query, form.as_ref()));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(indexed(first.0))
}

/// Every id the query could have meant, for the refusal that asks for an exact one.
///
/// Uses the same predicate as [`resolve_symbol`], so a candidate is always something the
/// resolver would have accepted had it been unique. Without this list the refusal costs an
/// extra round trip: the agent has to run a graph query — measured at ~26 KB of response — to
/// learn ids the resolver already saw and threw away. The list is capped at eight because an
/// agent disambiguates between a handful, not a hundred; [`candidate_count`] says how many
/// there were in all.
#[must_use]
pub fn candidate_ids(graph: &Graph, query: &str) -> Vec<String> {
    let form = FileForm::parse(query);
    graph
        .nodes()
        .iter()
        .filter(|node| node.id.as_str() == query || matches(node, query, form.as_ref()))
        .map(|node| node.id.as_str().to_owned())
        .take(MOST_CANDIDATES)
        .collect()
}

/// How many nodes the query matches in all, before [`candidate_ids`] caps the list.
///
/// An exact id counts as one match. A refusal reports this beside the capped list so an agent
/// can tell "these are all of them" from "these are the first eight".
#[must_use]
pub fn candidate_count(graph: &Graph, query: &str) -> usize {
    let form = FileForm::parse(query);
    graph
        .nodes()
        .iter()
        .filter(|node| node.id.as_str() == query || matches(node, query, form.as_ref()))
        .count()
}

/// Whether `node` is something a non-exact `query` names.
fn matches(node: &Node, query: &str, form: Option<&FileForm<'_>>) -> bool {
    if query.is_empty() || node.kind == NodeKind::Repository {
        return false;
    }
    if form.is_some_and(|form| form.matches(node)) {
        return true;
    }
    if matches!(node.kind, NodeKind::Module | NodeKind::Package) {
        return false;
    }
    node.label == query || suffix_matches(node, query)
}

/// Whether `query` is a suffix of the node id that begins on a segment boundary.
fn suffix_matches(node: &Node, query: &str) -> bool {
    if !query
        .chars()
        .any(|character| character.is_alphabetic() || character == '_')
    {
        return false;
    }
    let id = node.id.as_str();
    let normalized = query.replace('\\', "/");
    [query, normalized.as_str()]
        .into_iter()
        .any(|candidate| boundary_suffix(id, candidate, node.kind == NodeKind::File))
}

fn boundary_suffix(id: &str, query: &str, file: bool) -> bool {
    if id == query {
        return true;
    }
    let Some(prefix) = id.strip_suffix(query) else {
        return false;
    };
    let is_boundary = |character: char| {
        if file {
            // A file's extension does not name it: `rs` must not select `file:src/lib.rs`.
            matches!(character, ':' | '/' | '\\')
        } else {
            BOUNDARIES.contains(&character)
        }
    };
    prefix.chars().next_back().is_some_and(is_boundary)
        || query.chars().next().is_some_and(is_boundary)
}

/// The documented `file#name[@line[:col]]` form, parsed.
#[derive(Debug, PartialEq, Eq)]
struct FileForm<'query> {
    /// Repository-relative path with forward slashes and no leading `./`.
    file: String,
    /// The node kind named before the name, as in `function:resolveTarget`.
    kind: Option<&'query str>,
    name: &'query str,
    line: Option<u32>,
    column: Option<u32>,
}

impl<'query> FileForm<'query> {
    fn parse(query: &'query str) -> Option<Self> {
        let query = query.strip_prefix("symbol:").unwrap_or(query);
        let (file, rest) = query.rsplit_once('#')?;
        let (named, line, column) = match rest.rsplit_once('@') {
            Some((named, position)) => match parse_position(position) {
                Some((line, column)) => (named, Some(line), column),
                None => (rest, None, None),
            },
            None => (rest, None, None),
        };
        let (kind, name) = match named.split_once(':') {
            Some((kind, name)) if !kind.is_empty() => (Some(kind), name),
            _ => (None, named),
        };
        let file = file.replace('\\', "/");
        let file = file.strip_prefix("./").unwrap_or(&file).to_owned();
        if file.is_empty() || name.is_empty() {
            return None;
        }
        Some(Self {
            file,
            kind,
            name,
            line,
            column,
        })
    }

    fn matches(&self, node: &Node) -> bool {
        if matches!(
            node.kind,
            NodeKind::Repository | NodeKind::File | NodeKind::Package
        ) {
            return false;
        }
        let Some(span) = node.span.as_ref() else {
            return false;
        };
        let file = span.file.replace('\\', "/");
        let file = file.strip_prefix("./").unwrap_or(&file);
        let label = node.label.as_str();
        file == self.file
            && (label == self.name || label.strip_suffix("()") == Some(self.name))
            && self.kind.is_none_or(|kind| node.kind.as_str() == kind)
            && self.line.is_none_or(|line| span.start.line == line)
            && self.column.is_none_or(|column| span.start.column == column)
    }
}

/// `12` or `12:5`, as a line and an optional column.
fn parse_position(text: &str) -> Option<(u32, Option<u32>)> {
    let number = |part: &str| {
        (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    match text.split_once(':') {
        Some((line, column)) => Some((number(line)?, Some(number(column)?))),
        None => Some((number(text)?, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::{FileForm, candidate_count, candidate_ids, resolve_symbol};
    use crate::test_support::fixture_state;
    use weavatrix_graph::{Graph, GraphBuilder, Node, NodeKind, SourcePosition, SourceSpan};

    fn node(id: &str, label: &str, kind: NodeKind, span: Option<(&str, u32, u32)>) -> Node {
        let built = Node::new(id, label, kind).expect("node");
        match span {
            Some((file, line, column)) => built.with_span(SourceSpan::new(
                file,
                SourcePosition::new(line, column),
                SourcePosition::new(line, column + 1),
            )),
            None => built,
        }
    }

    /// The shapes the audit tripped over: a repository folder named `repo-cb`, a Rust module
    /// and function both labelled `cb`, an endpoint whose id ends in `users`, and two
    /// same-named functions in different files.
    fn graph() -> Graph {
        let mut builder = GraphBuilder::new();
        for built in [
            node("repo:repo-cb", "repo-cb", NodeKind::Repository, None),
            node("file:src/lib.rs", "src/lib.rs", NodeKind::File, None),
            node("file:web/server.ts", "web/server.ts", NodeKind::File, None),
            node("file:py/app.py", "py/app.py", NodeKind::File, None),
            node(
                "symbol:src/lib.rs#function:cb@2:8",
                "cb",
                NodeKind::Function,
                Some(("src/lib.rs", 2, 8)),
            ),
            node(
                "symbol:src/lib.rs#module:cb@1:9",
                "cb",
                NodeKind::Module,
                Some(("src/lib.rs", 1, 9)),
            ),
            node(
                "domain:endpoint:GET__users",
                "GET /users",
                NodeKind::Endpoint,
                Some(("web/server.ts", 4, 5)),
            ),
            node(
                "symbol:web/server.ts#function:users@3:1",
                "users",
                NodeKind::Function,
                Some(("web/server.ts", 3, 1)),
            ),
            node(
                "symbol:py/app.py#function:users@4:1",
                "users",
                NodeKind::Function,
                Some(("py/app.py", 4, 1)),
            ),
            node("package:python:os", "os", NodeKind::Package, None),
        ] {
            builder.add_node(built).expect("add");
        }
        builder.build().expect("graph")
    }

    fn resolved(graph: &Graph, query: &str) -> Option<String> {
        resolve_symbol(graph, query).and_then(|index| {
            graph
                .nodes()
                .get(index.index())
                .map(|node| node.id.as_str().to_owned())
        })
    }

    #[test]
    fn an_exact_id_resolves() {
        let state = fixture_state();
        let Some(first) = state
            .graph()
            .nodes()
            .first()
            .map(|node| node.id.as_str().to_owned())
        else {
            return;
        };
        assert!(resolve_symbol(state.graph(), &first).is_some());
    }

    #[test]
    fn an_unknown_query_resolves_to_nothing() {
        let state = fixture_state();
        assert!(resolve_symbol(state.graph(), "definitely::not::here").is_none());
    }

    #[test]
    fn an_ambiguous_label_refuses_rather_than_guessing() {
        let state = fixture_state();
        let graph = state.graph();
        // A label carried by two nodes must not resolve; editing the wrong one is the failure
        // mode this whole product exists to prevent.
        let mut seen = std::collections::BTreeMap::<&str, usize>::new();
        for node in graph.nodes() {
            *seen.entry(node.label.as_str()).or_default() += 1;
        }
        if let Some((label, _)) = seen.iter().find(|(_, count)| **count > 1) {
            assert!(
                resolve_symbol(graph, label).is_none(),
                "ambiguous label {label} must not resolve"
            );
        }
    }

    #[test]
    fn a_fragment_never_matches_the_repository_node() {
        let graph = graph();
        // `repo:repo-cb` ends in `cb`, and the module is also labelled `cb`; neither may stop
        // the one function named `cb` from resolving.
        assert_eq!(
            resolved(&graph, "cb").as_deref(),
            Some("symbol:src/lib.rs#function:cb@2:8")
        );
        assert_eq!(resolved(&graph, "o-cb"), None, "a mid-word fragment");
        assert_eq!(resolved(&graph, "repo-cb"), None, "a repository label");
        assert_eq!(
            resolved(&graph, "repo:repo-cb").as_deref(),
            Some("repo:repo-cb"),
            "the exact id still resolves"
        );
        assert!(
            !candidate_ids(&graph, "cb")
                .iter()
                .any(|id| id.starts_with("repo:")),
            "the repository is never a candidate"
        );
    }

    #[test]
    fn a_vague_word_does_not_resolve_to_an_endpoint() {
        let graph = graph();
        // `users` is a word inside `GET__users`, not a segment of it.
        assert_eq!(
            resolved(&graph, "users"),
            None,
            "two functions are named users"
        );
        let candidates = candidate_ids(&graph, "users");
        assert!(
            !candidates.iter().any(|id| id.starts_with("domain:")),
            "{candidates:?}"
        );
        assert_eq!(candidates.len(), 2, "{candidates:?}");
        assert_eq!(candidate_count(&graph, "users"), 2);
        assert_eq!(
            resolved(&graph, "GET /users").as_deref(),
            Some("domain:endpoint:GET__users"),
            "the endpoint's label still names it"
        );
    }

    #[test]
    fn suffixes_start_on_a_segment_boundary() {
        let graph = graph();
        assert_eq!(
            resolved(&graph, "function:users@3:1").as_deref(),
            Some("symbol:web/server.ts#function:users@3:1")
        );
        assert_eq!(
            resolved(&graph, "users@4:1").as_deref(),
            Some("symbol:py/app.py#function:users@4:1")
        );
        assert_eq!(resolved(&graph, "sers@4:1"), None, "mid-identifier");
        assert_eq!(resolved(&graph, "4:1"), None, "a position names nothing");
        assert_eq!(
            resolved(&graph, "server.ts").as_deref(),
            Some("file:web/server.ts")
        );
        assert_eq!(resolved(&graph, "rs"), None, "an extension names no file");
        assert_eq!(resolved(&graph, "py"), None, "an extension names no file");
    }

    #[test]
    fn modules_and_packages_resolve_only_by_exact_id_or_file_form() {
        let graph = graph();
        assert_eq!(resolved(&graph, "os"), None);
        assert_eq!(
            resolved(&graph, "package:python:os").as_deref(),
            Some("package:python:os")
        );
        assert_eq!(
            resolved(&graph, "src/lib.rs#cb@1").as_deref(),
            Some("symbol:src/lib.rs#module:cb@1:9")
        );
    }

    #[test]
    fn the_documented_file_form_resolves() {
        let graph = graph();
        let function = Some("symbol:src/lib.rs#function:cb@2:8");
        assert_eq!(resolved(&graph, "src/lib.rs#cb@2").as_deref(), function);
        assert_eq!(resolved(&graph, "src/lib.rs#cb@2:8").as_deref(), function);
        assert_eq!(resolved(&graph, "src\\lib.rs#cb@2").as_deref(), function);
        assert_eq!(resolved(&graph, "./src/lib.rs#cb@2").as_deref(), function);
        assert_eq!(
            resolved(&graph, "symbol:src/lib.rs#cb@2").as_deref(),
            function
        );
        assert_eq!(
            resolved(&graph, "src/lib.rs#function:cb").as_deref(),
            function
        );
        assert_eq!(resolved(&graph, "src/lib.rs#cb@2:9"), None, "wrong column");
        assert_eq!(resolved(&graph, "src/lib.rs#cb@7"), None, "wrong line");
        // Without a line, the module and the function in that file are both `cb`.
        assert_eq!(resolved(&graph, "src/lib.rs#cb"), None);
        assert_eq!(candidate_count(&graph, "src/lib.rs#cb"), 2);
        assert_eq!(
            resolved(&graph, "py/app.py#users").as_deref(),
            Some("symbol:py/app.py#function:users@4:1"),
            "the file disambiguates two same-named functions"
        );
    }

    #[test]
    fn the_file_form_parses_positions_strictly() {
        let parsed = FileForm::parse("src/a.ts#x@3:4").expect("form");
        assert_eq!(parsed.file, "src/a.ts");
        assert_eq!(parsed.name, "x");
        assert_eq!((parsed.line, parsed.column), (Some(3), Some(4)));
        let unpositioned = FileForm::parse("src/a.ts#x@y").expect("form");
        assert_eq!(unpositioned.name, "x@y");
        assert_eq!(unpositioned.line, None);
        assert!(FileForm::parse("no-hash").is_none());
        assert!(FileForm::parse("#name").is_none());
        assert!(FileForm::parse("src/a.ts#").is_none());
    }

    #[test]
    fn the_count_is_not_capped_and_the_list_is() {
        let mut builder = GraphBuilder::new();
        for index in 0..12_u32 {
            builder
                .add_node(node(
                    &format!("symbol:src/f{index}.ts#function:run@1:1"),
                    "run",
                    NodeKind::Function,
                    Some((&format!("src/f{index}.ts"), 1, 1)),
                ))
                .expect("add");
        }
        let graph = builder.build().expect("graph");
        assert_eq!(candidate_ids(&graph, "run").len(), 8);
        assert_eq!(candidate_count(&graph, "run"), 12);
        assert!(resolve_symbol(&graph, "run").is_none());
    }
}
