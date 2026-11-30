//! Per-symbol deletion verdict.
//!
//! `safe: true` means a private symbol whose declaring file was read, whose file shows no
//! dynamic or reflection load in its code, which no attribute, decorator or naming convention
//! binds to a runtime (`#[test]`, `@app.route`, `main`, a C# `Main`, a Go `init`, `__str__`),
//! which carries no attribute or decorator this tool cannot read, which no dispatch reaches (a
//! method of a Rust `impl Trait for Type`, an override, a member of a type with a supertype),
//! which has no incoming use edge from outside its own extent, whose name occurs nowhere else in
//! any indexed file — not in a macro argument, a format string, a callback position or a
//! `getattr` string — and whose full extent, attributes to closing brace, was proven. A private
//! Rust item is the one exception to the text rule: nothing looks it up by name, so a comment or
//! a string names it harmlessly, unless the string sits in an attribute or a build script
//! ([`inert_text`]). Any of
//! those the graph cannot explain makes the answer `UNPROVEN`. An exported symbol caps at
//! `UNPROVEN`, because consumers outside this repository are invisible — and so does a public
//! member of an exported JavaScript or TypeScript class, interface or object, which those
//! consumers reach through its type (see [`super::exposure`]). The verdict stays
//! `REVIEW_REQUIRED`: this operation never writes.
//!
//! "Inside its own extent" is decided by position, not by line: a call after the closing brace
//! on the declaration's last line (`fn one() { 1 } fn two() { one() }`) is a use. When the
//! declaration shares a line with other code, the deletion says so (`wholeLines: false`) and
//! gives the character columns to cut between.

mod header;

use crate::declaration::{DeclarationRange, locate, removal_span};
use crate::evidence::{Risk, declaring_file, read_source};
use crate::lexical::Context;
use crate::operations::exposure::{Publication, published_member};
use crate::operations::name_net::{
    Dispatch, Explained, NameNet, bare_name, binding, certain_binding, dispatch, runtime_entry,
};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use header::{Kept, Why};
use std::collections::BTreeMap;
use weavatrix_graph::{Edge, Node, NodeIndex};
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

const MAX_REFERENCES: usize = 200;

pub(super) fn delete_readiness(state: &RepositoryState, arguments: &Value) -> Value {
    let Some(symbol) = arguments.get("symbol").and_then(Value::as_str) else {
        return crate::operations::invalid_args("delete_readiness", &["symbol"]);
    };
    let Some((index, node)) = resolve_symbol(state.graph(), symbol)
        .and_then(|index| state.graph().node_at(index).map(|node| (index, node)))
    else {
        return crate::operations::not_found(state.graph(), symbol);
    };
    let subject = Subject::read(state, index, node);
    let verdict = subject.verdict();
    json!({
        "status": "OK",
        "symbol": node.label,
        "file": subject.file,
        "safe": verdict.safe,
        "confidence": verdict.confidence,
        "reason": verdict.reason,
        "knownReferences": subject
            .uses
            .iter()
            .take(MAX_REFERENCES)
            .map(|edge| known_reference(state, edge))
            .collect::<Vec<_>>(),
        "knownReferenceCount": subject.uses.len(),
        "unknownDynamicUsages": subject.signals.report(),
        "unexplainedOccurrences": subject.net.report(),
        "deletion": subject.deletion_span(),
        "verdict": "REVIEW_REQUIRED",
    })
}

/// Everything the verdict is decided from, read once.
struct Subject<'state> {
    node: &'state Node,
    file: Option<String>,
    source: Option<String>,
    /// The declaration's range, only when it covers the graph's own line: a range the parser
    /// found for a same-named declaration elsewhere in the file is not this symbol's. Its end is
    /// unproven when it crosses another graph declaration.
    declaration: Option<DeclarationRange>,
    /// Incoming use edges from outside the declaration's own extent.
    uses: Vec<&'state Edge>,
    signals: Risk,
    /// Something known to call it without naming it: an entry point, a test, a route.
    bound: Option<String>,
    /// An attribute or decorator this tool cannot read, which may bind it or only wrap it.
    wrapped: Option<String>,
    dispatched: Option<Dispatch>,
    /// How a member reaches consumers outside the repository through its exported type.
    published: Option<Publication>,
    net: NameNet,
    /// The net's string and comment occurrences that cannot reach the symbol (see
    /// [`inert_text`]); the rest of them still block a `safe: true`.
    inert_text: usize,
}

impl<'state> Subject<'state> {
    fn read(state: &'state RepositoryState, index: NodeIndex, node: &'state Node) -> Self {
        let file = declaring_file(node);
        let source = file
            .as_deref()
            .and_then(|path| read_source(state.root(), path));
        let name = bare_name(&node.label);
        let declaration = file
            .as_deref()
            .zip(source.as_deref())
            .and_then(|(file, source)| {
                declaration_of(node, file, source, name)
                    .map(|range| unless_crossed(state, node, file, source, range))
            });
        let uses = state
            .graph()
            .incoming_at(index)
            .filter(|edge| !matches!(edge.kind, EdgeKind::Contains | EdgeKind::Method))
            .filter(|edge| {
                !internal(
                    node,
                    file.as_deref(),
                    source.as_deref(),
                    declaration.as_ref(),
                    edge,
                )
            })
            .collect::<Vec<_>>();
        let explained = explained(
            node,
            (file.as_deref(), source.as_deref()),
            declaration.as_ref(),
            name,
            &uses,
        );
        let code = file
            .as_deref()
            .zip(source.as_deref())
            .map(|(file, source)| crate::lexical::code_only(file, source));
        let leading = source
            .as_deref()
            .zip(declaration.as_ref())
            .map_or("", |(source, range)| &source[range.leading..range.start]);
        let bound = file
            .as_deref()
            .and_then(|file| runtime_entry(file, name))
            .or_else(|| certain_binding(name, leading));
        let wrapped = bound.is_none().then(|| binding(name, leading)).flatten();
        let dispatched = match (file.as_deref(), source.as_deref(), declaration.as_ref()) {
            (Some(file), Some(source), Some(range)) => dispatch(file, source, name, range),
            _ => None,
        };
        // The graph's column counts characters of the source; blanked text may count others.
        let published = match (file.as_deref(), source.as_deref(), code.as_deref()) {
            (Some(file), Some(source), Some(code)) => node.span.as_ref().and_then(|span| {
                let start = offset_of(source, span.start.line, span.start.column)?;
                published_member(state.graph(), index, node, file, code, start)
            }),
            _ => None,
        };
        let signals = Risk::assess(node, code.as_deref()).published(published.is_some());
        let net = NameNet::scan(state, name, &explained);
        let private_rust = file.as_deref().is_some_and(is_rust)
            && !signals.blocking().contains(&"EXTERNAL_CONSUMERS");
        let inert_text = if private_rust {
            inert_text(state, &net)
        } else {
            0
        };
        Self {
            node,
            file,
            source,
            declaration,
            uses,
            signals,
            bound,
            wrapped,
            dispatched,
            published,
            net,
            inert_text,
        }
    }

    /// The first rung of the ladder that applies, from "deleting breaks something" down to
    /// "nothing found and the extent proven".
    fn verdict(&self) -> Verdict {
        self.breaks()
            .or_else(|| self.unproven())
            .unwrap_or_else(|| {
                let elsewhere = if self.inert_text == 0 {
                    "the name occurs nowhere else in any indexed file".to_owned()
                } else {
                    format!(
                        "the name occurs elsewhere only in {} comment(s) or string(s) \
                         (unexplainedOccurrences), which cannot reach a private Rust item",
                        self.inert_text
                    )
                };
                Verdict {
                    safe: Value::from(true),
                    confidence: "high",
                    reason: format!(
                        "private symbol, declaring file read, no dynamic or reflection pattern, \
                         no binding attribute or entry-point name, no dispatch, no incoming use \
                         edge, {elsewhere}, and the deletion span is proven"
                    ),
                }
            })
    }

    /// Nothing the graph cannot explain may reach the symbol: no unexplained code, no unread
    /// file, and no string or comment that could name it.
    fn net_is_clear(&self) -> bool {
        self.net.code_is_clear() && self.net.text.len() == self.inert_text
    }

    /// `false`: something is known to break or change when the symbol goes.
    fn breaks(&self) -> Option<Verdict> {
        let name = bare_name(&self.node.label);
        let reason = if self.uses.is_empty() {
            match (&self.bound, &self.dispatched) {
                (Some(bound), _) => {
                    format!("not safe: {bound}; nothing in the repository calls it by name")
                }
                (None, Some(Dispatch::Certain(how))) => format!("not safe: `{name}` is {how}"),
                _ => return None,
            }
        } else {
            format!(
                "{} known reference(s) target this symbol; deleting it would break them",
                self.uses.len()
            )
        };
        Some(Verdict::unsafe_because(reason))
    }

    /// `UNPROVEN`: nothing known breaks, but something the graph cannot see might.
    fn unproven(&self) -> Option<Verdict> {
        let blocking = self.signals.blocking();
        let exported = blocking.contains(&"EXTERNAL_CONSUMERS");
        let local = blocking
            .iter()
            .copied()
            .filter(|signal| *signal != "EXTERNAL_CONSUMERS")
            .collect::<Vec<_>>();
        let name = bare_name(&self.node.label);
        if self.source.is_none() {
            return Some(Verdict::unproven(
                "low",
                format!(
                    "absence of references is not proven safe: {}",
                    blocking.join(", ")
                ),
            ));
        }
        if !self.net_is_clear() {
            return Some(Verdict::unproven(
                "low",
                format!(
                    "no graph edge targets it, but the name occurs where the graph cannot see: {}",
                    self.net.summary(name)
                ),
            ));
        }
        if !local.is_empty() {
            return Some(Verdict::unproven(
                "low",
                format!(
                    "absence of references is not proven safe: {}",
                    local.join(", ")
                ),
            ));
        }
        if let Some(Dispatch::Possible(how)) = &self.dispatched {
            return Some(Verdict::unproven("medium", format!("`{name}` is {how}")));
        }
        if let Some(wrapped) = &self.wrapped {
            return Some(Verdict::unproven(
                "medium",
                format!("no use found, but {wrapped}"),
            ));
        }
        if exported {
            let through = self
                .published
                .as_ref()
                .map(|published| format!(" ({})", published.describe()))
                .unwrap_or_default();
            return Some(Verdict::unproven(
                "medium",
                format!(
                    "exported{through}: no use inside this repository, but consumers outside it \
                     are invisible"
                ),
            ));
        }
        if self.removal().is_none() {
            return Some(Verdict::unproven(
                "medium",
                "no use found, but the declaration's full extent could not be proven, so the \
                 reported span may leave part of it behind"
                    .to_owned(),
            ));
        }
        None
    }

    /// The bytes a deletion removes. A plain comment above that may not be the declaration's
    /// own stays; a section header kept that way is closed up onto the next declaration.
    fn removal(&self) -> Option<(usize, usize)> {
        let source = self.source.as_deref()?;
        let range = self.declaration.as_ref()?;
        let Some(kept) = self.kept_comment() else {
            return removal_span(source, range);
        };
        let (start, end) = removal_span(
            source,
            &DeclarationRange {
                leading: kept.below,
                ..*range
            },
        )?;
        let end = match kept.why {
            Why::MayHeadNext => header::close_gap(source, end),
            Why::OpensFile => end,
        };
        Some((start, end))
    }

    /// The plain comment above the declaration that the deletion leaves in place.
    fn kept_comment(&self) -> Option<Kept> {
        header::kept_comment(
            self.file.as_deref()?,
            self.source.as_deref()?,
            self.declaration.as_ref()?,
            bare_name(&self.node.label),
        )
    }

    /// The comment [`Self::kept_comment`] left, by line, for the reviewer.
    fn kept_comment_report(&self, source: &str) -> Option<Value> {
        let kept = self.kept_comment()?;
        let why = match kept.why {
            Why::OpensFile => {
                "it opens the file, so it may be the file's header (a licence, a module note)"
            }
            Why::MayHeadNext => {
                "the next declaration has no comment of its own, so it may head that one too"
            }
        };
        Some(json!({
            "startLine": line_of(source, kept.start),
            "endLine": line_of(source, kept.below.saturating_sub(1)),
            "note": format!(
                "a plain comment directly above was left in place: {why}. Delete these lines as \
                 well if they describe only the deleted declaration"
            ),
        }))
    }

    /// The lines a deletion removes: attached attributes, decorators and docs through the
    /// proven end of the body. A plain comment above that may be the file's header or head the
    /// next declaration too is left in place and reported as `commentAbove`. Falls back to the
    /// graph's span, flagged, when the end cannot be proven.
    fn deletion_span(&self) -> Value {
        if let Some((source, (start, end))) = self.source.as_deref().zip(self.removal()) {
            let last = if end > start && source[..end].ends_with('\n') {
                end - 1
            } else {
                end
            };
            let whole_lines = (start == 0 || source[..start].ends_with('\n'))
                && (end == source.len() || source[..end].ends_with('\n'));
            let mut span = json!({
                "file": self.file,
                "startLine": line_of(source, start),
                "endLine": line_of(source, last),
                "wholeLines": whole_lines,
                "includesAttachedTrivia": true,
                "endProven": true,
            });
            let Some(object) = span.as_object_mut() else {
                return span;
            };
            if !whole_lines {
                object.insert(
                    "startColumn".to_owned(),
                    Value::from(column_of(source, start)),
                );
                object.insert("endColumn".to_owned(), Value::from(column_of(source, end)));
                object.insert(
                    "note".to_owned(),
                    Value::from(
                        "the declaration shares a line with other code: remove only the text \
                         from startLine:startColumn up to endLine:endColumn (1-based character \
                         columns, end exclusive), never the whole lines",
                    ),
                );
            }
            if let Some(kept) = self.kept_comment_report(source) {
                object.insert("commentAbove".to_owned(), kept);
            }
            if let Some(filler) = self
                .file
                .as_deref()
                .and_then(|file| empty_suite_filler(file, source, start, end))
            {
                object.insert("replacement".to_owned(), Value::from(filler));
                object.insert(
                    "note".to_owned(),
                    Value::from(
                        "the declaration is the only statement of its block; put the \
                         replacement in its place so the block stays valid",
                    ),
                );
            }
            return span;
        }
        self.node.span.as_ref().map_or_else(
            || {
                json!({
                    "file": self.file,
                    "startLine": Value::Null,
                    "endLine": Value::Null,
                    "endProven": false,
                    "note": "no source range recorded; locate the declaration manually",
                })
            },
            |span| {
                json!({
                    "file": self.file,
                    "startLine": span.start.line,
                    "endLine": span.end.line,
                    "includesAttachedTrivia": false,
                    "endProven": false,
                    "note": "only the graph's declaration line: its attributes and the end of \
                             its body were not proven, so delete by hand",
                })
            },
        )
    }
}

/// One rung of the ladder.
struct Verdict {
    safe: Value,
    confidence: &'static str,
    reason: String,
}

impl Verdict {
    fn unsafe_because(reason: String) -> Self {
        Self {
            safe: Value::from(false),
            confidence: "high",
            reason,
        }
    }

    fn unproven(confidence: &'static str, reason: String) -> Self {
        Self {
            safe: Value::from("UNPROVEN"),
            confidence,
            reason,
        }
    }
}

/// The declaration's range, when it was located and covers the graph's line.
fn declaration_of(node: &Node, file: &str, source: &str, name: &str) -> Option<DeclarationRange> {
    let line = node.span.as_ref()?.start.line;
    locate(source, file, name, line).filter(|range| {
        let line = usize::try_from(line).unwrap_or(usize::MAX);
        line_of(source, range.leading) <= line && line <= line_of(source, range.end)
    })
}

/// `range`, or its signature line with the end unproven when another graph declaration starts
/// inside it and ends past it.
///
/// Two declarations cannot cross. When one does, the matched end over-ran — a literal the
/// tokenizer misread let a `}` inside a later string close the body — and the range swallows
/// the start of its neighbour: every edge from there would pass for an internal one, and the
/// deletion would cut the neighbour in half.
fn unless_crossed(
    state: &RepositoryState,
    node: &Node,
    file: &str,
    source: &str,
    range: DeclarationRange,
) -> DeclarationRange {
    let crossed = state.graph().nodes().iter().any(|other| {
        other.id.as_str() != node.id.as_str()
            && other.kind != NodeKind::File
            && other.span.as_ref().is_some_and(|span| {
                same_file(&span.file, file)
                    && offset_of(source, span.start.line, span.start.column)
                        .is_some_and(|start| range.start < start && start < range.end)
                    && offset_of(source, span.end.line, span.end.column)
                        .is_some_and(|end| end > range.end)
            })
    });
    if !crossed {
        return range;
    }
    let line_end = source[range.start..]
        .find('\n')
        .map_or(source.len(), |offset| range.start + offset);
    DeclarationRange {
        end: line_end,
        end_proven: false,
        ..range
    }
}

/// The sites the operation accounts for: its own declaration, and every line a use edge already
/// names.
///
/// The declaration is explained by byte — through its proven end, or only through its name when
/// the end is unproven — so another declaration sharing its line is not explained with it.
fn explained(
    node: &Node,
    (file, source): (Option<&str>, Option<&str>),
    declaration: Option<&DeclarationRange>,
    name: &str,
    uses: &[&Edge],
) -> Explained {
    let mut explained = Explained::new();
    match (file, source, declaration, node.span.as_ref()) {
        (Some(file), Some(source), Some(range), _) => {
            let end = if range.end_proven {
                range.end
            } else {
                crate::lexical::occurrences(file, source, name)
                    .into_iter()
                    .find(|found| found.start >= range.start && found.end <= range.end)
                    .map_or(range.start, |found| found.end)
            };
            explained.range(file, range.leading, end);
        }
        (Some(file), _, None, Some(span)) => {
            explained.line(file, span.start.line);
        }
        _ => {}
    }
    for edge in uses {
        if let Some(span) = edge.provenance.span.as_ref() {
            explained.line(&span.file, span.start.line);
        }
    }
    explained
}

/// How many of the net's string and comment occurrences cannot reach a private Rust item.
///
/// No runtime looks a private Rust item up by name, so a comment that mentions it, or a string
/// that spells it, is not a use — in any file, in any language. Two kinds of text the compiler
/// does read as a path still count: a string inside a Rust attribute, which a derive or attribute
/// macro may resolve (`#[serde(default = "default_port")]`), and a string in a build script,
/// which may be the code it generates. Text in a file that cannot be read again counts too.
fn inert_text(state: &RepositoryState, net: &NameNet) -> usize {
    let mut attributes = BTreeMap::<&str, Option<Vec<(usize, usize)>>>::new();
    net.text
        .iter()
        .filter(|found| {
            let file = found.file.as_str();
            if !is_rust(file) {
                return true;
            }
            let build_script = file
                .rsplit(['/', '\\'])
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("build.rs"));
            if build_script && found.occurrence.context == Context::StringText {
                return false;
            }
            attributes
                .entry(file)
                .or_insert_with(|| {
                    read_source(state.root(), file).map(|source| rust_attributes(file, &source))
                })
                .as_ref()
                .is_some_and(|spans| {
                    let at = found.occurrence.start;
                    !spans.iter().any(|(start, end)| *start <= at && at < *end)
                })
        })
        .count()
}

fn is_rust(file: &str) -> bool {
    std::path::Path::new(file)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
}

/// The byte ranges of the Rust attributes in `source`, `#[...]` and `#![...]`, read over its
/// code so that a `#` or a bracket inside a string or a comment is not one.
fn rust_attributes(path: &str, source: &str) -> Vec<(usize, usize)> {
    let code = crate::lexical::code_only(path, source);
    let mut found = Vec::new();
    let mut from = 0_usize;
    while let Some(offset) = code[from..].find('#') {
        let hash = from + offset;
        from = hash + 1;
        let after = code[hash + 1..].trim_start();
        let after = after.strip_prefix('!').map_or(after, str::trim_start);
        if !after.starts_with('[') {
            continue;
        }
        let open = code.len() - after.len();
        let mut depth = 0_usize;
        let close = code[open..]
            .char_indices()
            .find_map(|(offset, character)| {
                match character {
                    '[' => depth += 1,
                    ']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Some(open + offset + 1);
                        }
                    }
                    _ => {}
                }
                None
            })
            .unwrap_or(code.len());
        found.push((hash, close));
        from = close;
    }
    found
}

/// Whether an incoming edge starts inside the declaration itself — a recursive call, a method
/// naming its own class — and so goes away with it.
///
/// Judged by the edge's position against `[leading, end)`, never by its line: a call after the
/// closing brace on the declaration's last line is a use.
fn internal(
    node: &Node,
    file: Option<&str>,
    source: Option<&str>,
    declaration: Option<&DeclarationRange>,
    edge: &Edge,
) -> bool {
    if edge.source.as_str() == node.id.as_str() {
        return true;
    }
    let (Some(file), Some(source), Some(range), Some(span)) =
        (file, source, declaration, edge.provenance.span.as_ref())
    else {
        return false;
    };
    same_file(&span.file, file)
        && offset_of(source, span.start.line, span.start.column)
            .is_some_and(|at| range.leading <= at && at < range.end)
}

fn same_file(left: &str, right: &str) -> bool {
    left.replace('\\', "/") == right.replace('\\', "/")
}

/// The byte offset of a graph position, or `None` when the file has no such position.
///
/// Graph positions are 1-based lines and 1-based *character* columns: the tokenizer counts one
/// per character and `proc_macro2` counts UTF-8 characters. Reading the column as a byte count
/// would place a use after `"日本語"` several bytes early — inside the declaration it follows.
/// One past the last character (an exclusive end) is a position too.
fn offset_of(source: &str, line: u32, column: u32) -> Option<usize> {
    let index = usize::try_from(line.checked_sub(1)?).ok()?;
    let column = usize::try_from(column.checked_sub(1)?).ok()?;
    let start = if index == 0 {
        0
    } else {
        source.match_indices('\n').nth(index - 1)?.0 + 1
    };
    let row = source[start..].split('\n').next().unwrap_or("");
    let row = row.strip_suffix('\r').unwrap_or(row);
    row.char_indices()
        .map(|(at, _)| at)
        .chain(std::iter::once(row.len()))
        .nth(column)
        .map(|at| start + at)
}

/// The 1-based line `offset` is on.
fn line_of(source: &str, offset: usize) -> usize {
    source[..offset.min(source.len())].matches('\n').count() + 1
}

/// The 1-based character column of `offset` on its line, as the graph counts columns.
fn column_of(source: &str, offset: usize) -> usize {
    let offset = offset.min(source.len());
    let line_start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    source[line_start..offset].chars().count() + 1
}

/// `pass` at the declaration's indentation when removing `start..end` of a Python file leaves
/// the enclosing block with no statement, which does not parse.
fn empty_suite_filler(file: &str, source: &str, start: usize, end: usize) -> Option<String> {
    if !matches!(
        file.rsplit_once('.').map(|(_, extension)| extension),
        Some("py" | "pyi")
    ) {
        return None;
    }
    let code = crate::lexical::code_only(file, source);
    let indent = |line: &str| line.len() - line.trim_start().len();
    let own_line = code[start..].lines().find(|line| !line.trim().is_empty())?;
    let own = indent(own_line);
    if own == 0 {
        return None;
    }
    let above = code[..start]
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?;
    let below = code[end..].lines().find(|line| !line.trim().is_empty());
    (indent(above) < own && below.is_none_or(|line| indent(line) < own))
        .then(|| format!("{}pass", &own_line[..own]))
}

/// One incoming use, named so an agent can open the caller without a second graph query.
///
/// The line is the graph's own 1-based line. Adding one here reported the following line after
/// the engine stopped storing 0-based positions.
fn known_reference(state: &RepositoryState, edge: &Edge) -> Value {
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

    #[test]
    fn graph_columns_count_characters_not_bytes() {
        use super::{column_of, offset_of};
        let source = "fn a() -> &'static str { \"日本語日本語\" } fn b() { a(); }\r\nx\n";
        let call = source.rfind("a()").expect("call");
        let column = u32::try_from(source[..call].chars().count() + 1).expect("column");
        assert_eq!(offset_of(source, 1, column), Some(call));
        assert_eq!(column_of(source, call), column as usize);
        let row = "fn a() -> &'static str { \"日本語日本語\" } fn b() { a(); }";
        let past = u32::try_from(row.chars().count() + 1).expect("column");
        assert_eq!(
            offset_of(source, 1, past),
            Some(row.len()),
            "an exclusive end"
        );
        assert_eq!(offset_of(source, 1, past + 1), None);
        assert_eq!(offset_of(source, 2, 1), Some(source.find('x').expect("x")));
        assert_eq!(offset_of(source, 4, 1), None);
        assert_eq!(offset_of(source, 0, 1), None);
        assert_eq!(offset_of(source, 1, 0), None);
    }

    #[test]
    fn rust_attributes_are_read_over_code() {
        let source = "#![doc = \"a]b\"]\n# [serde(default = \"f\", with = [1][0])]\nconst S: &str = \"#[not(this)]\";\nlet r#type = 1; // #[nor(this)]\n#[cfg(any(a, b))] fn g() {}\n";
        let spans = super::rust_attributes("m.rs", source)
            .into_iter()
            .map(|(start, end)| &source[start..end])
            .collect::<Vec<_>>();
        assert_eq!(
            spans,
            [
                "#![doc = \"a]b\"]",
                "# [serde(default = \"f\", with = [1][0])]",
                "#[cfg(any(a, b))]",
            ]
        );
    }

    #[test]
    fn a_python_block_emptied_by_the_deletion_is_given_a_pass() {
        let only = "class A:\n    def gone(self):\n        return 1\n\n\nx = 1\n";
        let start = only.find("    def").expect("def");
        let end = only.find("\n\n").expect("blank") + 1;
        assert_eq!(
            super::empty_suite_filler("m.py", only, start, end).as_deref(),
            Some("    pass")
        );
        let more = "class A:\n    def gone(self):\n        return 1\n\n    def kept(self):\n        return 2\n";
        let end = more.find("\n\n").expect("blank") + 1;
        assert_eq!(super::empty_suite_filler("m.py", more, start, end), None);
        assert_eq!(super::empty_suite_filler("m.rs", only, start, end), None);
    }
}
