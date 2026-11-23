//! The function and method declarations a duplicate family is made of.
//!
//! Each one carries what decides whether it may go: its full extent (attributes, decorators and
//! docs included), the attributes that make two equal bodies different items (`#[cfg(windows)]`
//! against `#[cfg(not(windows))]`), the binding that calls it without naming it (`main`,
//! `#[test]`, `@app.route`), and the lines the graph's use edges point at.

use super::scope::Sources;
use crate::declaration::{locate, removal_span};
use crate::evidence::Risk;
use crate::operations::name_net::{bare_name, binding};
use std::collections::BTreeSet;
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
    /// The attached trivia, one trimmed line each: equal text under different attributes is
    /// two different items.
    pub attached: String,
    /// The bytes a deletion removes, or `None` when they cannot be proven.
    pub removal: Option<(usize, usize)>,
    /// What calls it without naming it: an entry point or a framework binding.
    pub bound: Option<String>,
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
            attached: attached(leading),
            removal: removal_span(&source, &range),
            bound: binding(name, leading),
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

/// The trivia lines that make an item what it is, normalized for comparison.
fn attached(leading: &str) -> String {
    leading
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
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
    use super::attached;

    #[test]
    fn attached_trivia_is_compared_line_by_line_without_indentation() {
        assert_eq!(
            attached("    #[inline]\n    /// Doc.\n    "),
            "#[inline]\n/// Doc."
        );
        assert_ne!(
            attached("#[cfg(windows)]\n"),
            attached("#[cfg(not(windows))]\n")
        );
    }
}
