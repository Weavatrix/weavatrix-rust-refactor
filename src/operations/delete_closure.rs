//! Cascading deletion plan.
//!
//! `exclusive` deletes the selected symbol and the callees that nothing outside the closure
//! uses. A caller outside that set blocks the plan, so another endpoint or contract stays.
//! `connected` also deletes the selection's direct referrers and the callees exclusive to that
//! wider set. Callers of those referrers are reported and are not walked further.
//!
//! An endpoint pulls in the handler it alone serves. A handler another function still calls stays
//! in `exclusive`, and only the selected route is planned; `connected` takes that handler and its
//! direct callers too. A function deletion also removes the one route that passes it as a handler.
//! Two such routes block `exclusive`. A repository is refused. A file nothing else uses is
//! deleted as a file; exclusive mode refuses a file another file still imports or that Cargo
//! builds as a crate root (`src/lib.rs`, `src/main.rs`, `src/bin/*`, `build.rs`, a path the
//! manifest names), and answers `UNPROVEN` for one whose module name occurs in code or a string
//! no edge explains. Connected mode deletes that file and the relative import statements that
//! name it. A named import of a deleted symbol is removed in the same plan. A symbol with no
//! source span is `NOT_A_SYMBOL`. The operation returns an edit plan. It does not write.
//!
//! The plan is `COMPLETE` only when `syn` parses every file it cuts, it leaves no use behind
//! (`affected`), reports no unexplained occurrence alongside it, deletes no exported callee a
//! consumer outside the repository may still call (`EXTERNAL_CONSUMERS_POSSIBLE`), and, for a
//! file, deletes no crate root (`CRATE_ROOT`) and leaves no child module file behind
//! (`CHILD_MODULES_LEFT`); each open point is a warning, and a file only the lexical gate
//! checked warns `SYNTAX_CHECK_LEXICAL_ONLY`.
//!
//! Three checks stand between the walk and a plan:
//!
//! * every declaration is cut over its proven extent — attributes, decorators, docs and
//!   qualifiers (`pub const unsafe`, `extern "C"`) through the end of its body, with the `;` or
//!   `,` that separates it ([`extent`]). One whose end is not proven is never cut: a callee
//!   stays in `kept` with the reason, and the selection or a referrer refuses the plan
//!   (`BLOCKED`). An extent that runs past its own end — a TypeScript member with no `;` and no
//!   body measured into the next member, or a cut that covers another declaration outside its
//!   body — is not proven either;
//! * every deleted name is looked up across the repository ([`review`]). A use the graph has no
//!   edge for — a macro argument, a callback value, module-level code, a `getattr` string, an
//!   import of the module's default export, an alias — keeps a callee, and makes the selection
//!   `UNPROVEN` (or `BLOCKED` for a module-level or module-surface use, a program entry point,
//!   or a declaration the language calls by role: a trait impl method, a dunder, a
//!   constructor). A callee a framework binds stays as well;
//! * the cut files are parsed as the apply gate will parse them, plus a floor for a separator
//!   left without its item, and a plan that would not parse is `BLOCKED` here, not at preview.
//!   A callee whose own cut is what breaks the file stays in `kept` instead.

mod extent;
mod implicit;
mod review;
mod roots;
mod surface;

use crate::plan::{PlanBuilder, sha256_of};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use extent::{Cut, Declared, Sources};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_graph::{Graph, NodeIndex, SourceSpan};
use weavatrix_rust::{Edge, EdgeKind, NodeKind, RepositoryState};

const MAX_CLOSURE: usize = 200;

/// Why a symbol the walk reached stays, and the occurrences that kept it.
#[derive(Clone)]
struct Keep {
    reason: String,
    evidence: Option<Value>,
}

impl Keep {
    fn because(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            evidence: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Exclusive,
    Connected,
}

struct RouteRegion {
    file: String,
    start: u32,
    end: u32,
}

struct Outsider {
    source: NodeIndex,
    relation: String,
    file: Option<String>,
    line: Option<u32>,
}

struct Verdict {
    blocking: Vec<Outsider>,
    absorbable: Vec<SourceSpan>,
    unresolved: bool,
}

struct Closure {
    order: Vec<NodeIndex>,
    set: BTreeSet<NodeIndex>,
    roles: BTreeMap<NodeIndex, &'static str>,
    sites: Vec<SourceSpan>,
}

impl Closure {
    fn seed(index: NodeIndex) -> Self {
        let mut closure = Self {
            order: Vec::new(),
            set: BTreeSet::new(),
            roles: BTreeMap::new(),
            sites: Vec::new(),
        };
        closure.insert(index, "seed");
        closure
    }

    fn insert(&mut self, index: NodeIndex, role: &'static str) -> bool {
        if self.set.insert(index) {
            self.order.push(index);
            self.roles.insert(index, role);
            true
        } else {
            false
        }
    }
}

struct Walk<'a> {
    graph: &'a Graph,
    region: Option<RouteRegion>,
    seed: NodeIndex,
    handlers: Vec<NodeIndex>,
}

pub(super) fn delete_closure(state: &RepositoryState, arguments: &Value) -> Value {
    let Some(symbol) = arguments.get("symbol").and_then(Value::as_str) else {
        return super::invalid_args("delete_closure", &["symbol"]);
    };
    let scope = match arguments.get("scope").and_then(Value::as_str) {
        None | Some("exclusive") => Scope::Exclusive,
        Some("connected") => Scope::Connected,
        Some(_) => return super::invalid_args("delete_closure", &["scope"]),
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return not_found(state.graph(), symbol);
    };
    let Some(node) = state.graph().node_at(index) else {
        return not_found(state.graph(), symbol);
    };
    if node.kind == NodeKind::Repository {
        return blocked(
            state.graph(),
            scope,
            node.label.as_str(),
            "delete_closure will not delete a repository",
            &[],
        );
    }
    if node.kind == NodeKind::File {
        return delete_contained_files(state, node.label.as_str(), scope);
    }
    if node.span.is_none() {
        return json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the selected symbol has no source range, so no deletion was planned",
            "symbol": node.label.as_str(),
            "scope": scope_name(scope),
        });
    }

    let graph = state.graph();
    let region = route_region(graph, index);
    let source = node
        .span
        .as_ref()
        .and_then(|span| crate::evidence::read_source(state.root(), &span.file));
    let handlers = handler_candidates(graph, index, region.as_ref(), source.as_deref());
    let walk = Walk {
        graph,
        region,
        seed: index,
        handlers,
    };
    let call = Call {
        state,
        walk: &walk,
        scope,
        label: node.label.as_str(),
        kind: &node.kind,
        source: source.as_deref(),
    };
    let mut vetoed: BTreeMap<NodeIndex, Keep> = BTreeMap::new();
    let mut names = review::Names::default();
    // Each pass keeps at least one more member, and a closure holds at most MAX_CLOSURE.
    for _ in 0..=MAX_CLOSURE {
        let (closure, kept) = match close_over(&call, &vetoed) {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
        match settle(&call, closure, &kept, &mut names) {
            Settled::Answer(answer) => return answer,
            Settled::Keep(more) => {
                let before = vetoed.len();
                vetoed.extend(more);
                if vetoed.len() == before {
                    break;
                }
            }
        }
    }
    blocked(
        graph,
        scope,
        call.label,
        "the closure did not settle on what it may delete; narrow the selection. Nothing was planned.",
        &[],
    )
}

/// One `delete_closure` call: the repository, the walk, and the selection.
struct Call<'a> {
    state: &'a RepositoryState,
    walk: &'a Walk<'a>,
    scope: Scope,
    label: &'a str,
    kind: &'a NodeKind,
    source: Option<&'a str>,
}

/// What one pass over the closure decided.
enum Settled {
    /// The answer to return: a plan or a refusal.
    Answer(Value),
    /// Members to keep; the walk runs again without them.
    Keep(BTreeMap<NodeIndex, Keep>),
}

/// The closure the graph proves, leaving every vetoed symbol in `kept`.
fn close_over(
    call: &Call<'_>,
    vetoed: &BTreeMap<NodeIndex, Keep>,
) -> Result<(Closure, BTreeMap<NodeIndex, Keep>), Value> {
    let walk = call.walk;
    let (graph, scope, label) = (walk.graph, call.scope, call.label);
    let mut closure = Closure::seed(walk.seed);
    let seed_uses = classify(walk, walk.seed, &closure.set);
    if seed_uses.unresolved {
        return Err(blocked(
            graph,
            scope,
            label,
            "a use of this symbol has no source in the graph; exclusive mode will not guess",
            &[],
        ));
    }
    if scope == Scope::Exclusive && !seed_uses.blocking.is_empty() {
        return Err(blocked(
            graph,
            scope,
            label,
            "another symbol still uses this selection; exclusive mode refuses so other contracts stay intact",
            &seed_uses.blocking,
        ));
    }
    closure.sites.extend(seed_uses.absorbable);
    if scope == Scope::Connected {
        for outsider in &seed_uses.blocking {
            if closure.set.len() >= MAX_CLOSURE {
                return Err(too_large(scope, label));
            }
            closure.insert(outsider.source, "referrer");
        }
    }
    attach_function_routes(
        graph,
        &mut closure,
        walk.seed,
        call.kind,
        label,
        call.source,
        scope,
    )?;
    let mut kept = BTreeMap::new();
    grow(walk, &mut closure, &mut kept, vetoed, scope, label)?;
    Ok((closure, kept))
}

/// Cuts the closure, reviews what the graph cannot see, and gates the result on parsing.
fn settle(
    call: &Call<'_>,
    mut closure: Closure,
    kept: &BTreeMap<NodeIndex, Keep>,
    names: &mut review::Names,
) -> Settled {
    let mut sources = Sources::default();
    let measured = match measure(call, &closure, &mut sources) {
        Ok(measured) => measured,
        Err(settled) => return settled,
    };
    if let Some(settled) = overreach(call, &closure, &measured.declared, &sources) {
        return settled;
    }
    for index in contained(call.walk, &closure, kept, &measured.members, &sources) {
        closure.insert(index, "contained");
    }
    let mut cuts = measured.members;
    cuts.extend(measured.sites);
    match import_cuts(call, &closure, &cuts, &mut sources) {
        Ok(more) => cuts.extend(more),
        Err(refusal) => return Settled::Answer(refusal),
    }
    let cuts = extent::merged(cuts);
    if let Some(refusal) = damaged(call, &closure, &cuts, &sources) {
        return Settled::Answer(refusal);
    }
    let findings = review::review(
        &review::Plan {
            state: call.state,
            walk: call.walk,
            closure: &closure,
            declared: &measured.declared,
            cuts: &cuts,
            sources: &sources,
            scope: call.scope,
            label: call.label,
        },
        names,
    );
    if let Some(refusal) = findings.refusal {
        return Settled::Answer(refusal);
    }
    if !findings.vetoes.is_empty() {
        return Settled::Keep(findings.vetoes);
    }
    if let Some(refusal) = gate(call.scope, call.label, &cuts, &sources) {
        let culprits = gate_culprits(&closure, &measured.declared, &sources);
        if !culprits.is_empty() {
            return Settled::Keep(culprits);
        }
        return Settled::Answer(refusal);
    }
    Settled::Answer(planned(call, &closure, kept, &cuts, &sources, findings))
}

/// A declaration the graph places inside a member's cut, after the member's signature line and
/// outside its body, is not the member's: the measured extent ran past the member's own end
/// (`declare function f(): void` with no `;`, measured to the end of the next function). A
/// callee or handler with such an extent stays; the selection or a referrer refuses the plan.
fn overreach(
    call: &Call<'_>,
    closure: &Closure,
    declared: &BTreeMap<NodeIndex, Declared>,
    sources: &Sources,
) -> Option<Settled> {
    let graph = call.walk.graph;
    let mut keep = BTreeMap::new();
    for (member, own) in declared {
        let Some(foreign) = graph.nodes().iter().find(|node| {
            is_declaration(&node.kind)
                && graph
                    .node_index(node.id.as_str())
                    .is_some_and(|index| index != *member && !closure.set.contains(&index))
                && located(node, sources).is_some_and(|(file, start, _)| {
                    file == own.cut.file
                        && own.signature_end <= start
                        && start < own.cut.end
                        && !own
                            .body
                            .is_some_and(|(open, close)| open <= start && start < close)
                })
        }) else {
            continue;
        };
        let line = foreign.span.as_ref().map_or(0, |span| span.start.line);
        let label = graph
            .node_at(*member)
            .map_or("", |node| node.label.as_str());
        let reason = format!(
            "the measured extent of `{label}` also covers `{}` at {}:{line}, which is not \
             declared inside it, so its end is not proven",
            foreign.label, own.cut.file
        );
        if matches!(
            closure.roles.get(member).copied(),
            Some("callee" | "handler")
        ) {
            keep.insert(*member, Keep::because(reason));
            continue;
        }
        return Some(Settled::Answer(blocked(
            graph,
            call.scope,
            call.label,
            &format!("{reason}. Nothing was planned."),
            &[],
        )));
    }
    (!keep.is_empty()).then_some(Settled::Keep(keep))
}

/// The callees and handlers whose own cut, alone, leaves a file that does not parse. They stay,
/// and the rest of the plan goes ahead without them.
fn gate_culprits(
    closure: &Closure,
    declared: &BTreeMap<NodeIndex, Declared>,
    sources: &Sources,
) -> BTreeMap<NodeIndex, Keep> {
    let mut found = BTreeMap::new();
    for (member, own) in declared {
        if !matches!(
            closure.roles.get(member).copied(),
            Some("callee" | "handler")
        ) {
            continue;
        }
        let file = own.cut.file.as_str();
        let Some(text) = sources.text(file) else {
            continue;
        };
        let Some(after) = extent::without(text, file, std::slice::from_ref(&own.cut)) else {
            continue;
        };
        if let Some(message) = regression(file, text, &after) {
            found.insert(
                *member,
                Keep::because(format!(
                    "deleting it would leave {file} that does not parse ({message})"
                )),
            );
        }
    }
    found
}

/// Why `after` no longer parses when `before` did: the apply gate's check, and a separator left
/// without its item.
fn regression(file: &str, before: &str, after: &str) -> Option<String> {
    if let Some(found) = super::syntax_gate::regression(file, before, after) {
        return Some(
            found
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    (extent::orphan_separators(file, after) > extent::orphan_separators(file, before))
        .then(|| "a `,` is left with no item before it".to_owned())
}

/// Each member's cut, each declaration's proven extent, and the absorbed route sites.
#[derive(Default)]
struct Measured {
    declared: BTreeMap<NodeIndex, Declared>,
    /// Declarations and whole route statements: what a symbol inside goes with.
    members: Vec<Cut>,
    sites: Vec<Cut>,
}

fn measure(call: &Call<'_>, closure: &Closure, sources: &mut Sources) -> Result<Measured, Settled> {
    let graph = call.walk.graph;
    let mut measured = Measured::default();
    let mut unproven = BTreeMap::new();
    for member in &closure.order {
        let Some(node) = graph.node_at(*member) else {
            continue;
        };
        let Some(span) = node.span.as_ref() else {
            continue;
        };
        let text = loaded(call, sources, &span.file).map_err(Settled::Answer)?;
        if node.kind == NodeKind::Endpoint {
            let cut = if span.start == span.end {
                extent::statement(text, span)
            } else {
                extent::site(text, span)
            };
            let cut = cut.ok_or_else(|| Settled::Answer(super::stale_graph(&span.file)))?;
            measured.members.push(cut);
            continue;
        }
        match declaration(node, span, text) {
            Ok(found) => {
                measured.members.push(found.cut.clone());
                measured.declared.insert(*member, found);
            }
            Err(reason) => match closure.roles.get(member).copied() {
                Some("callee" | "handler") => {
                    unproven.insert(*member, Keep::because(reason));
                }
                _ => {
                    return Err(Settled::Answer(blocked(
                        graph,
                        call.scope,
                        call.label,
                        &format!("{reason}. Nothing was planned."),
                        &[],
                    )));
                }
            },
        }
    }
    if !unproven.is_empty() {
        return Err(Settled::Keep(unproven));
    }
    for site in &closure.sites {
        let text = loaded(call, sources, &site.file).map_err(Settled::Answer)?;
        let cut = extent::site(text, site)
            .ok_or_else(|| Settled::Answer(super::stale_graph(&site.file)))?;
        measured.sites.push(cut);
    }
    Ok(measured)
}

fn loaded<'s>(call: &Call<'_>, sources: &'s mut Sources, file: &str) -> Result<&'s str, Value> {
    if !sources.load(call.state.root(), file) {
        return Err(source_unavailable(file));
    }
    sources.text(file).ok_or_else(|| source_unavailable(file))
}

fn source_unavailable(file: &str) -> Value {
    json!({
        "status": "SOURCE_UNAVAILABLE",
        "reason": format!("{file} could not be read, so no deletion was planned"),
    })
}

/// The proven extent of a declaration member, or why there is none.
fn declaration(
    node: &weavatrix_graph::Node,
    span: &SourceSpan,
    text: &str,
) -> Result<Declared, String> {
    if !is_declaration(&node.kind) {
        return Err(format!(
            "`{}` is a {} and not a declaration this tool can cut",
            node.label,
            node.kind.as_str()
        ));
    }
    extent::declaration(
        text,
        &span.file,
        super::name_net::bare_name(&node.label),
        span,
    )
}

fn grow(
    walk: &Walk<'_>,
    closure: &mut Closure,
    kept: &mut BTreeMap<NodeIndex, Keep>,
    vetoed: &BTreeMap<NodeIndex, Keep>,
    scope: Scope,
    label: &str,
) -> Result<(), Value> {
    loop {
        let snapshot = closure.order.clone();
        let mut grew = false;
        for index in snapshot {
            for target in candidates(walk, index) {
                if closure.set.contains(&target) {
                    continue;
                }
                if let Some(keep) = vetoed.get(&target) {
                    kept.entry(target).or_insert_with(|| keep.clone());
                    continue;
                }
                let uses = classify(walk, target, &closure.set);
                if uses.unresolved || !uses.blocking.is_empty() {
                    if scope == Scope::Connected
                        && index == walk.seed
                        && walk.handlers.contains(&target)
                        && !uses.unresolved
                    {
                        attach_connected_handler(closure, target, &uses, scope, label)?;
                        grew = true;
                        continue;
                    }
                    kept.entry(target)
                        .or_insert_with(|| Keep::because("used outside the closure"));
                    continue;
                }
                if closure.set.len() >= MAX_CLOSURE {
                    return Err(too_large(scope, label));
                }
                let role = if walk.handlers.contains(&target) {
                    "handler"
                } else {
                    "callee"
                };
                closure.insert(target, role);
                closure.sites.extend(uses.absorbable);
                grew = true;
            }
        }
        if !grew {
            return Ok(());
        }
    }
}

fn attach_function_routes(
    graph: &Graph,
    closure: &mut Closure,
    index: NodeIndex,
    kind: &NodeKind,
    label: &str,
    source: Option<&str>,
    scope: Scope,
) -> Result<(), Value> {
    if !is_handler_kind(kind) {
        return Ok(());
    }
    let Some(text) = source else {
        return Ok(());
    };
    let routes = lexical_routes(graph, index, text);
    if scope == Scope::Exclusive && routes.len() > 1 {
        return Err(blocked(
            graph,
            scope,
            label,
            "other endpoints still pass this symbol as a handler; exclusive mode leaves them",
            &route_outsiders(graph, &routes),
        ));
    }
    if routes.len() == 1 || scope == Scope::Connected {
        for route in routes {
            if closure.set.len() >= MAX_CLOSURE {
                return Err(too_large(scope, label));
            }
            closure.insert(route, "route");
        }
    }
    Ok(())
}

/// `connected` takes the endpoint's handler even when another function calls it, and that caller
/// comes along one hop. Callers of the caller stay out of the closure.
fn attach_connected_handler(
    closure: &mut Closure,
    handler: NodeIndex,
    uses: &Verdict,
    scope: Scope,
    label: &str,
) -> Result<(), Value> {
    if closure.set.len() >= MAX_CLOSURE {
        return Err(too_large(scope, label));
    }
    closure.insert(handler, "handler");
    for outsider in &uses.blocking {
        if closure.set.len() >= MAX_CLOSURE {
            return Err(too_large(scope, label));
        }
        closure.insert(outsider.source, "referrer");
    }
    closure.sites.extend(uses.absorbable.iter().cloned());
    Ok(())
}

fn candidates(walk: &Walk<'_>, index: NodeIndex) -> Vec<NodeIndex> {
    let mut found = BTreeSet::new();
    for edge in walk.graph.outgoing_at(index) {
        if let Some(target) = use_target(walk.graph, edge) {
            found.insert(target);
        }
    }
    if index == walk.seed {
        found.extend(walk.handlers.iter().copied());
    }
    found
        .into_iter()
        .filter(|target| *target != index)
        .collect()
}

fn classify(walk: &Walk<'_>, target: NodeIndex, selected: &BTreeSet<NodeIndex>) -> Verdict {
    let mut verdict = Verdict {
        blocking: Vec::new(),
        absorbable: Vec::new(),
        unresolved: false,
    };
    let mut seen = BTreeSet::new();
    for edge in walk.graph.incoming_at(target) {
        if !is_use(&edge.kind) {
            continue;
        }
        let Some(source) = walk.graph.node_index(edge.source.as_str()) else {
            verdict.unresolved = true;
            continue;
        };
        if source == target || selected.contains(&source) {
            continue;
        }
        let Some(node) = walk.graph.node_at(source) else {
            verdict.unresolved = true;
            continue;
        };
        if is_container(&node.kind) || encloses(walk.graph, source, target) {
            continue;
        }
        if let Some(span) = absorbable_span(walk, edge, target) {
            verdict.absorbable.push(span);
            continue;
        }
        if seen.insert(source) {
            verdict.blocking.push(outsider(walk.graph, edge, source));
        }
    }
    verdict
}

fn absorbable_span(walk: &Walk<'_>, edge: &Edge, target: NodeIndex) -> Option<SourceSpan> {
    let region = walk.region.as_ref()?;
    let span = edge.provenance.span.clone()?;
    if span.file != region.file || span.start.line < region.start || span.start.line >= region.end {
        return None;
    }
    if covers_other_endpoint(walk, &span) || covers_other_function(walk.graph, &span, target) {
        return None;
    }
    Some(span)
}

fn covers_other_endpoint(walk: &Walk<'_>, span: &SourceSpan) -> bool {
    walk.graph.nodes().iter().any(|node| {
        node.kind == NodeKind::Endpoint
            && walk.graph.node_index(node.id.as_str()) != Some(walk.seed)
            && node
                .span
                .as_ref()
                .is_some_and(|other| spans_overlap(span, other))
    })
}

fn covers_other_function(graph: &Graph, span: &SourceSpan, target: NodeIndex) -> bool {
    graph.nodes().iter().any(|node| {
        if !is_handler_kind(&node.kind) {
            return false;
        }
        let Some(index) = graph.node_index(node.id.as_str()) else {
            return false;
        };
        index != target
            && node
                .span
                .as_ref()
                .is_some_and(|other| span_contains(span, other))
    })
}

fn handler_candidates(
    graph: &Graph,
    endpoint: NodeIndex,
    region: Option<&RouteRegion>,
    source: Option<&str>,
) -> Vec<NodeIndex> {
    let Some(region) = region else {
        return Vec::new();
    };
    let mut found = BTreeSet::new();
    if let Some(dedicated) = dedicated_handler(graph, endpoint) {
        found.insert(dedicated);
    }
    if let Some(text) = source {
        found.extend(lexical_handlers(graph, endpoint, text));
    }
    for edge in graph.edges() {
        if !is_use(&edge.kind) {
            continue;
        }
        let Some(span) = edge.provenance.span.as_ref() else {
            continue;
        };
        if span.file != region.file
            || span.start.line < region.start
            || span.start.line >= region.end
        {
            continue;
        }
        let Some(target) = use_target(graph, edge) else {
            continue;
        };
        if target == endpoint || encloses(graph, target, endpoint) {
            continue;
        }
        let Some(node) = graph.node_at(target) else {
            continue;
        };
        if is_handler_kind(&node.kind) {
            found.insert(target);
        }
    }
    found.into_iter().collect()
}

/// Route arguments are often not call edges. A function named on this route's line, and not on
/// another route's line, is the handler. The registration callee (`get(`, `post(`, ...) is not.
fn lexical_handlers(graph: &Graph, endpoint: NodeIndex, text: &str) -> Vec<NodeIndex> {
    let Some(span) = graph.node_at(endpoint).and_then(|node| node.span.clone()) else {
        return Vec::new();
    };
    let statement = route_statement(text, span.start.line);
    let others = other_route_lines(graph, endpoint, &span.file, text);
    let mut found = BTreeSet::new();
    let mut same_file_names = BTreeSet::new();
    let mut elsewhere: BTreeMap<String, Vec<NodeIndex>> = BTreeMap::new();
    for node in graph.nodes() {
        if !is_handler_kind(&node.kind) {
            continue;
        }
        let Some(body) = node.span.as_ref() else {
            continue;
        };
        let name = node.label.trim_end_matches("()");
        if !is_identifier(name)
            || !handler_mention(&statement, name)
            || route_callee_only(&statement, name)
        {
            continue;
        }
        if others.iter().any(|other| mentioned(other, name)) {
            continue;
        }
        let Some(index) = graph.node_index(node.id.as_str()) else {
            continue;
        };
        if index == endpoint || encloses(graph, index, endpoint) {
            continue;
        }
        if body.file == span.file {
            same_file_names.insert(name.to_owned());
            found.insert(index);
        } else {
            elsewhere.entry(name.to_owned()).or_default().push(index);
        }
    }
    for (name, indexes) in elsewhere {
        if same_file_names.contains(&name) || indexes.len() != 1 {
            continue;
        }
        if let Some(index) = indexes.first() {
            found.insert(*index);
        }
    }
    found.into_iter().collect()
}

fn other_route_lines(graph: &Graph, endpoint: NodeIndex, file: &str, text: &str) -> Vec<String> {
    graph
        .nodes()
        .iter()
        .filter(|node| {
            node.kind == NodeKind::Endpoint && graph.node_index(node.id.as_str()) != Some(endpoint)
        })
        .filter_map(|node| {
            let span = node.span.as_ref()?;
            (span.file == file).then(|| route_statement(text, span.start.line))
        })
        .collect()
}

/// The route call, including the following lines while `(` is still open.
fn route_statement(text: &str, start: u32) -> String {
    let mut lines = Vec::new();
    let mut debt = 0_i32;
    let mut line_no = start;
    for _ in 0..8 {
        let Some(line) = nth_line(text, line_no) else {
            break;
        };
        lines.push(line.to_owned());
        debt += paren_debt(line);
        line_no = line_no.saturating_add(1);
        if debt <= 0 {
            break;
        }
    }
    lines.join("\n")
}

fn paren_debt(line: &str) -> i32 {
    let mut debt = 0_i32;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '(' => debt += 1,
            ')' => debt -= 1,
            '/' if chars.peek() == Some(&'/') => break,
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                while let Some(current) = chars.next() {
                    if current == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        break;
                    }
                }
            }
            '"' | '\'' | '`' => skip_quoted(&mut chars, character),
            _ => {}
        }
    }
    debt
}

fn nth_line(text: &str, line: u32) -> Option<&str> {
    let index = usize::try_from(line.saturating_sub(1)).ok()?;
    text.split('\n')
        .nth(index)
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

fn mentioned(line: &str, name: &str) -> bool {
    word_hits(line, name).next().is_some()
}

/// Endpoints whose line passes `function` as a handler, not merely as a quoted path segment.
fn lexical_routes(graph: &Graph, function: NodeIndex, text: &str) -> Vec<NodeIndex> {
    let Some(node) = graph.node_at(function) else {
        return Vec::new();
    };
    if !is_handler_kind(&node.kind) {
        return Vec::new();
    }
    let name = node.label.trim_end_matches("()");
    if !is_identifier(name) {
        return Vec::new();
    }
    let Some(body) = node.span.as_ref() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for endpoint in graph.nodes() {
        if endpoint.kind != NodeKind::Endpoint {
            continue;
        }
        let Some(span) = endpoint.span.as_ref() else {
            continue;
        };
        if span.file != body.file {
            continue;
        }
        let statement = route_statement(text, span.start.line);
        if !handler_mention(&statement, name) {
            continue;
        }
        let Some(index) = graph.node_index(endpoint.id.as_str()) else {
            continue;
        };
        found.push(index);
    }
    found.sort();
    found.dedup();
    found
}

fn route_outsiders(graph: &Graph, routes: &[NodeIndex]) -> Vec<Outsider> {
    routes
        .iter()
        .filter_map(|index| {
            let node = graph.node_at(*index)?;
            let span = node.span.as_ref();
            Some(Outsider {
                source: *index,
                relation: "exposes".to_owned(),
                file: span.map(|item| item.file.clone()),
                line: span.map(|item| item.start.line),
            })
        })
        .collect()
}

/// A handler argument, as opposed to the same word inside the route string.
fn handler_mention(line: &str, name: &str) -> bool {
    word_hits(line, name).any(|start| !quoted(line, start) && !call_shaped(line, start, name))
}

fn quoted(line: &str, at: usize) -> bool {
    let mut single = false;
    let mut double = false;
    let mut template = false;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if index >= at {
            break;
        }
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && (single || double || template) {
            escaped = true;
            continue;
        }
        match character {
            '\'' if !double && !template => single = !single,
            '"' if !single && !template => double = !double,
            '`' if !single && !double => template = !template,
            _ => {}
        }
    }
    single || double || template
}

fn route_callee_only(line: &str, name: &str) -> bool {
    const VERBS: &[&str] = &[
        "get",
        "post",
        "put",
        "patch",
        "delete",
        "head",
        "options",
        "all",
        "use",
        "route",
        "handle",
        "handlefunc",
    ];
    if !VERBS.iter().any(|verb| verb.eq_ignore_ascii_case(name)) {
        return false;
    }
    word_hits(line, name).all(|start| call_shaped(line, start, name))
}

fn word_hits<'line>(line: &'line str, name: &'line str) -> impl Iterator<Item = usize> + 'line {
    let mut from = 0_usize;
    std::iter::from_fn(move || {
        while let Some(found) = line[from..].find(name) {
            let start = from + found;
            let end = start + name.len();
            from = start + 1;
            let before = line[..start].chars().next_back();
            let after = line[end..].chars().next();
            let boundary = |character: Option<char>| {
                character.is_none_or(|character| !character.is_alphanumeric() && character != '_')
            };
            if boundary(before) && boundary(after) {
                return Some(start);
            }
        }
        None
    })
}

fn call_shaped(line: &str, start: usize, name: &str) -> bool {
    line[start + name.len()..].trim_start().starts_with('(')
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|first| first.is_alphabetic() || first == '_')
        && name
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_')
}

fn dedicated_handler(graph: &Graph, endpoint: NodeIndex) -> Option<NodeIndex> {
    let inner = graph.node_at(endpoint)?.span.clone()?;
    let mut best: Option<NodeIndex> = None;
    for node in graph.nodes() {
        if !is_handler_kind(&node.kind) {
            continue;
        }
        let Some(body) = node.span.clone() else {
            continue;
        };
        if !span_contains(&body, &inner) {
            continue;
        }
        let Some(index) = graph.node_index(node.id.as_str()) else {
            continue;
        };
        let replace = match best {
            None => true,
            Some(current) => graph
                .node_at(current)
                .and_then(|node| node.span.clone())
                .is_some_and(|current_span| span_contains(&current_span, &body)),
        };
        if replace {
            best = Some(index);
        }
    }
    let index = best?;
    let body = graph.node_at(index)?.span.clone()?;
    let shares = graph.nodes().iter().any(|node| {
        node.kind == NodeKind::Endpoint
            && graph.node_index(node.id.as_str()) != Some(endpoint)
            && node
                .span
                .as_ref()
                .is_some_and(|span| span_contains(&body, span))
    });
    (!shares).then_some(index)
}

fn route_region(graph: &Graph, index: NodeIndex) -> Option<RouteRegion> {
    let node = graph.node_at(index)?;
    if node.kind != NodeKind::Endpoint {
        return None;
    }
    let span = node.span.clone()?;
    let end = container_end(graph, &span);
    Some(RouteRegion {
        file: span.file.clone(),
        start: span.start.line,
        end,
    })
}

fn container_end(graph: &Graph, endpoint: &SourceSpan) -> u32 {
    let Some(container) = tightest_span(graph, endpoint) else {
        return exclusive_end_line(endpoint);
    };
    graph
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::Endpoint)
        .filter_map(|node| node.span.as_ref())
        .filter(|span| {
            span.file == endpoint.file
                && span.start > endpoint.start
                && span_contains(&container, span)
        })
        .map(|span| span.start.line)
        .min()
        .unwrap_or_else(|| exclusive_end_line(&container))
}

fn tightest_span(graph: &Graph, inner: &SourceSpan) -> Option<SourceSpan> {
    let mut best: Option<SourceSpan> = None;
    for node in graph.nodes() {
        if !is_handler_kind(&node.kind) {
            continue;
        }
        let Some(body) = node.span.clone() else {
            continue;
        };
        if !span_contains(&body, inner) {
            continue;
        }
        let replace = match &best {
            None => true,
            Some(current) => span_contains(current, &body),
        };
        if replace {
            best = Some(body);
        }
    }
    best
}

fn exclusive_end_line(span: &SourceSpan) -> u32 {
    if span.end.line > span.start.line && span.end.column <= 1 {
        span.end.line
    } else {
        span.end.line.saturating_add(1)
    }
}

/// Symbols declared inside a declaration or route statement the plan cuts — a method of a
/// deleted class, a nested function, an inline handler's helper — that the walk did not reach.
/// They go with it. A symbol the walk keeps is not taken; [`damaged`] then refuses the cut that
/// would remove it.
fn contained(
    walk: &Walk<'_>,
    closure: &Closure,
    kept: &BTreeMap<NodeIndex, Keep>,
    members: &[Cut],
    sources: &Sources,
) -> Vec<NodeIndex> {
    walk.graph
        .nodes()
        .iter()
        .filter_map(|node| {
            if is_container(&node.kind) {
                return None;
            }
            let index = walk.graph.node_index(node.id.as_str())?;
            if closure.set.contains(&index) || kept.contains_key(&index) {
                return None;
            }
            let (file, start, end) = located(node, sources)?;
            members
                .iter()
                .any(|cut| cut.file == file && cut.start <= start && end <= cut.end)
                .then_some(index)
        })
        .collect()
}

/// A node's graph span in bytes, when its file is one the plan read.
fn located<'n>(
    node: &'n weavatrix_graph::Node,
    sources: &Sources,
) -> Option<(&'n str, usize, usize)> {
    let span = node.span.as_ref()?;
    let text = sources.text(&span.file)?;
    let start = extent::byte_at(text, span.start)?;
    let end = extent::byte_at(text, span.end)?.max(start);
    Some((span.file.as_str(), start, end))
}

/// A cut that reaches into a symbol the plan keeps, without lying wholly inside it.
fn damaged(call: &Call<'_>, closure: &Closure, cuts: &[Cut], sources: &Sources) -> Option<Value> {
    let graph = call.walk.graph;
    for node in graph.nodes() {
        if is_container(&node.kind) {
            continue;
        }
        let Some(index) = graph.node_index(node.id.as_str()) else {
            continue;
        };
        if closure.set.contains(&index) {
            continue;
        }
        let Some((file, start, end)) = located(node, sources) else {
            continue;
        };
        let hit = cuts
            .iter()
            .any(|cut| cut.overlaps(file, start, end) && !(start <= cut.start && cut.end <= end));
        if hit {
            let span = node.span.as_ref();
            return Some(blocked(
                graph,
                call.scope,
                call.label,
                "a deleted range also covers a symbol this plan keeps, so nothing was planned",
                &[Outsider {
                    source: index,
                    relation: "overlaps".to_owned(),
                    file: span.map(|span| span.file.clone()),
                    line: span.map(|span| span.start.line),
                }],
            ));
        }
    }
    None
}

/// Named imports of deleted symbols, as cuts.
fn import_cuts(
    call: &Call<'_>,
    closure: &Closure,
    cuts: &[Cut],
    sources: &mut Sources,
) -> Result<Vec<Cut>, Value> {
    let occupied = cuts
        .iter()
        .filter_map(|cut| extent::span_of(sources.text(&cut.file)?, cut))
        .collect::<Vec<_>>();
    let spans = super::delete_imports::statement_spans(
        call.state,
        &[],
        &removed_symbols(call.walk, closure),
        &occupied,
    );
    spans_to_cuts(call.state, &spans, sources)
}

fn spans_to_cuts(
    state: &RepositoryState,
    spans: &[SourceSpan],
    sources: &mut Sources,
) -> Result<Vec<Cut>, Value> {
    let mut found = Vec::with_capacity(spans.len());
    for span in spans {
        if !sources.load(state.root(), &span.file) {
            return Err(source_unavailable(&span.file));
        }
        let cut = sources
            .text(&span.file)
            .and_then(|text| extent::cut_of(text, span))
            .ok_or_else(|| super::stale_graph(&span.file))?;
        found.push(cut);
    }
    Ok(found)
}

/// The refusal the apply gate would give, given here instead of after a preview round trip.
fn gate(scope: Scope, label: &str, cuts: &[Cut], sources: &Sources) -> Option<Value> {
    let files = cuts
        .iter()
        .map(|cut| cut.file.as_str())
        .collect::<BTreeSet<_>>();
    let mut regressions = Vec::new();
    for file in files {
        let Some(text) = sources.text(file) else {
            return Some(source_unavailable(file));
        };
        let Some(after) = extent::without(text, file, cuts) else {
            return Some(super::stale_graph(file));
        };
        if let Some(message) = regression(file, text, &after) {
            regressions.push(json!({
                "path": file,
                "message": message,
            }));
        }
    }
    let first = regressions.first()?;
    Some(json!({
        "status": "BLOCKED",
        "scope": scope_name(scope),
        "symbol": label,
        "reason": format!(
            "the deletion would leave {} that does not parse ({}: {}); nothing was planned",
            if regressions.len() == 1 { "a file" } else { "files" },
            first.get("path").and_then(Value::as_str).unwrap_or_default(),
            first.get("message").and_then(Value::as_str).unwrap_or_default(),
        ),
        "syntaxRegressions": regressions,
        "outsiders": [],
    }))
}

fn planned(
    call: &Call<'_>,
    closure: &Closure,
    kept: &BTreeMap<NodeIndex, Keep>,
    cuts: &[Cut],
    sources: &Sources,
    findings: review::Findings,
) -> Value {
    let plan = match plan_of(cuts, sources) {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    if plan_files(&plan) == 0 {
        return json!({
            "status": "NO_CHANGE",
            "reason": "the closure produced no edit",
            "scope": scope_name(call.scope),
            "symbol": call.label,
        });
    }
    let mut affected = if call.scope == Scope::Connected {
        affected_uses(call.walk, closure)
    } else {
        Vec::new()
    };
    affected.extend(findings.affected);
    let exported = exported_members(call.walk, closure);
    let mut completeness = completeness(cuts, sources, !affected.is_empty(), &findings.notes);
    completeness.open_if(!exported.is_empty(), "EXTERNAL_CONSUMERS_POSSIBLE");
    json!({
        "status": "PLANNED",
        "scope": scope_name(call.scope),
        "completeness": completeness.label(),
        "symbol": call.label,
        "deleted": member_rows(call.walk, closure),
        "kept": kept_rows(call.walk, kept),
        "affected": outsider_rows(call.walk, &affected),
        "unexplainedOccurrences": findings.notes,
        "externalConsumers": exported,
        "plan": plan,
        "warnings": completeness.warnings(),
        "next": "apply with apply_edit_plan (preview -> confirm). Review kept, affected, \
                 unexplainedOccurrences and externalConsumers before confirming.",
    })
}

/// The callees and handlers the walk took in that are exported (`pub`, `export`): no use edge
/// in the repository reaches them from outside the closure, but a consumer outside the
/// repository is invisible, so that they serve the closure alone is not proven. They are deleted
/// as the closure asks, and the plan stays `PARTIAL` (`EXTERNAL_CONSUMERS_POSSIBLE`) — the
/// evidence `remove_duplicates` keeps such a copy for and `extract_duplicate` refuses it on.
fn exported_members(walk: &Walk<'_>, closure: &Closure) -> Vec<Value> {
    closure
        .order
        .iter()
        .filter(|index| {
            matches!(
                closure.roles.get(*index).copied(),
                Some("callee" | "handler")
            )
        })
        .filter_map(|index| {
            let node = walk.graph.node_at(*index)?;
            let exported = crate::evidence::Risk::assess(node, None)
                .blocking()
                .contains(&"EXTERNAL_CONSUMERS");
            let span = node.span.as_ref()?;
            exported.then(|| {
                json!({
                    "id": node.id.as_str(),
                    "symbol": node.label.as_str(),
                    "kind": node.kind.as_str(),
                    "role": closure.roles.get(index).copied().unwrap_or("callee"),
                    "file": span.file.as_str(),
                    "line": span.start.line,
                    "reason": "exported: no use inside this repository reaches it from outside \
                               the closure, but consumers outside the repository are invisible",
                })
            })
        })
        .collect()
}

/// The plan's completeness. Every deletion already stands on its evidence — a proven extent, no
/// use edge from outside the closure, no unexplained use of its name — or the plan was refused or
/// the member kept. What can still be open: a file whose result only the lexical gate checked
/// (or that does not parse at all), uses the plan leaves behind (`affected`: callers of a
/// `connected` referrer, file-level uses), and the occurrences reported alongside the plan
/// (`unexplainedOccurrences`: a referrer's other uses, a comment or string naming a deleted
/// symbol, a file nobody read). The framework binding a deleted declaration carried goes with
/// it, as asked, and is not open.
fn completeness(
    cuts: &[Cut],
    sources: &Sources,
    affected: bool,
    notes: &[Value],
) -> super::name_net::Completeness {
    let mut completeness = super::name_net::Completeness::new();
    let files = cuts
        .iter()
        .map(|cut| cut.file.as_str())
        .collect::<BTreeSet<_>>();
    for file in files {
        match sources
            .text(file)
            .and_then(|text| extent::without(text, file, cuts))
        {
            Some(after) => completeness.syntax(file, &after),
            None => completeness.open(super::name_net::SYNTAX_CHECK_FAILED),
        };
    }
    completeness.open_if(affected, "AFFECTED_USES_REMAIN");
    let count = |note: &Value, key: &str| note.get(key).and_then(Value::as_u64).unwrap_or(0);
    for note in notes {
        let unread = note
            .get("unreadableFiles")
            .and_then(Value::as_array)
            .is_some_and(|files| !files.is_empty());
        completeness
            .open_if(
                count(note, "unexplainedCodeCount") > 0,
                "UNEXPLAINED_OCCURRENCES",
            )
            .open_if(count(note, "uncertainTextCount") > 0, "UNCERTAIN_TEXT")
            .open_if(unread, "UNREADABLE_FILES");
    }
    completeness
}

fn plan_of(cuts: &[Cut], sources: &Sources) -> Result<Value, Value> {
    plan_into(PlanBuilder::new("delete_closure"), cuts, sources).map(PlanBuilder::build)
}

fn plan_into(
    mut builder: PlanBuilder,
    cuts: &[Cut],
    sources: &Sources,
) -> Result<PlanBuilder, Value> {
    for cut in cuts {
        let Some(text) = sources.text(&cut.file) else {
            return Err(source_unavailable(&cut.file));
        };
        let Some((start_line, start_char, end_line, end_char, before)) = extent::edit_of(text, cut)
        else {
            return Err(super::stale_graph(&cut.file));
        };
        builder = builder.file(&cut.file, &sha256_of(text)).edit(
            start_line, start_char, end_line, end_char, before, "", "RESOLVED",
        );
    }
    Ok(builder)
}

fn affected_uses(walk: &Walk<'_>, closure: &Closure) -> Vec<Outsider> {
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for index in &closure.order {
        for outsider in classify(walk, *index, &closure.set).blocking {
            if seen.insert(outsider.source) {
                rows.push(outsider);
            }
        }
    }
    rows
}

fn skip_quoted(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, quote: char) {
    let mut escaped = false;
    for character in chars.by_ref() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if character == quote {
            break;
        }
    }
}

fn removed_symbols(
    walk: &Walk<'_>,
    closure: &Closure,
) -> Vec<super::delete_imports::RemovedSymbol> {
    closure
        .order
        .iter()
        .filter_map(|index| {
            let node = walk.graph.node_at(*index)?;
            if is_container(&node.kind) {
                return None;
            }
            let file = node.span.as_ref()?.file.clone();
            let name = node.label.trim_end_matches("()").to_owned();
            (!name.is_empty()).then_some(super::delete_imports::RemovedSymbol { name, file })
        })
        .collect()
}

fn plan_files(plan: &Value) -> usize {
    plan.get("files")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn member_rows(walk: &Walk<'_>, closure: &Closure) -> Vec<Value> {
    closure
        .order
        .iter()
        .filter_map(|index| {
            let node = walk.graph.node_at(*index)?;
            let span = node.span.as_ref()?;
            Some(json!({
                "id": node.id.as_str(),
                "symbol": node.label.as_str(),
                "kind": node.kind.as_str(),
                "role": closure.roles.get(index).copied().unwrap_or("callee"),
                "file": span.file.as_str(),
                "line": span.start.line,
            }))
        })
        .collect()
}

fn kept_rows(walk: &Walk<'_>, kept: &BTreeMap<NodeIndex, Keep>) -> Vec<Value> {
    kept.iter()
        .filter_map(|(index, keep)| {
            let node = walk.graph.node_at(*index)?;
            let mut row = json!({
                "id": node.id.as_str(),
                "symbol": node.label.as_str(),
                "kind": node.kind.as_str(),
                "reason": keep.reason.as_str(),
                "file": node.span.as_ref().map(|span| span.file.as_str()),
                "line": node.span.as_ref().map(|span| span.start.line),
            });
            if let (Some(evidence), Some(object)) = (keep.evidence.as_ref(), row.as_object_mut()) {
                object.insert("unexplainedOccurrences".to_owned(), evidence.clone());
            }
            Some(row)
        })
        .collect()
}

fn outsider_rows(walk: &Walk<'_>, outsiders: &[Outsider]) -> Vec<Value> {
    outsiders
        .iter()
        .filter_map(|outsider| {
            let node = walk.graph.node_at(outsider.source)?;
            Some(json!({
                "id": node.id.as_str(),
                "symbol": node.label.as_str(),
                "kind": node.kind.as_str(),
                "relation": outsider.relation.as_str(),
                "file": outsider.file.as_deref(),
                "line": outsider.line,
            }))
        })
        .collect()
}

fn outsider(graph: &Graph, edge: &Edge, source: NodeIndex) -> Outsider {
    let span = edge
        .provenance
        .span
        .as_ref()
        .or_else(|| graph.node_at(source).and_then(|node| node.span.as_ref()));
    Outsider {
        source,
        relation: edge.kind.as_str().to_owned(),
        file: span.map(|item| item.file.clone()),
        line: span.map(|item| item.start.line),
    }
}

fn delete_contained_files(state: &RepositoryState, label: &str, scope: Scope) -> Value {
    let graph = state.graph();
    let paths = vec![label.to_owned()];
    let inside = indexes_in_files(graph, &paths);
    let outsiders = external_uses(graph, &inside);
    if scope == Scope::Exclusive && !outsiders.is_empty() {
        return blocked(
            graph,
            scope,
            label,
            "another symbol still uses this file; exclusive mode refuses so other contracts stay intact",
            &outsiders,
        );
    }
    let root = roots::crate_root(state, label);
    if scope == Scope::Exclusive
        && let Some(reason) = root.as_deref()
    {
        return blocked(
            graph,
            scope,
            label,
            &format!(
                "{reason}: Cargo builds it with no `mod` line or graph edge naming it, so \
                 deleting it removes that target, and a manifest left with no target does not \
                 build. Exclusive mode refuses so other contracts stay intact. Nothing was planned."
            ),
            &[],
        );
    }
    let mut builder = PlanBuilder::new("delete_closure");
    let mut children = Vec::new();
    for path in &paths {
        let Some(text) = crate::evidence::read_source(state.root(), path) else {
            return json!({
                "status": "SOURCE_UNAVAILABLE",
                "reason": format!("{path} could not be read, so no deletion was planned"),
            });
        };
        children.extend(roots::out_of_line_modules(path, &text));
        builder = builder.delete_path(path, &sha256_of(&text));
    }
    let imports = super::delete_imports::statement_spans(state, &paths, &[], &[]);
    let mut sources = Sources::default();
    let cuts = match spans_to_cuts(state, &imports, &mut sources) {
        Ok(cuts) => extent::merged(cuts),
        Err(refusal) => return refusal,
    };
    let (module, net) = module_net(state, label, &cuts);
    if scope == Scope::Exclusive && module_in_use(&net) {
        return module_unproven(scope, label, &module, &net);
    }
    if let Some(refusal) = gate(scope, label, &cuts, &sources) {
        return refusal;
    }
    builder = match plan_into(builder, &cuts, &sources) {
        Ok(builder) => builder,
        Err(refusal) => return refusal,
    };
    let affected = if scope == Scope::Connected {
        outsider_values(graph, &outsiders)
    } else {
        Vec::new()
    };
    let notes = module_notes(&module, &net);
    let mut completeness = completeness(&cuts, &sources, !affected.is_empty(), &notes);
    completeness
        .open_if(root.is_some(), "CRATE_ROOT")
        .open_if(!children.is_empty(), "CHILD_MODULES_LEFT");
    let mut answer = json!({
        "status": "PLANNED",
        "scope": scope_name(scope),
        "completeness": completeness.label(),
        "symbol": label,
        "deleted": file_rows(graph, &inside),
        "kept": [],
        "affected": affected,
        "unexplainedOccurrences": notes,
        "plan": builder.build(),
        "warnings": completeness.warnings(),
        "next": "apply with apply_edit_plan (preview -> confirm). Review affected and unexplainedOccurrences before confirming.",
    });
    if let Some(object) = answer.as_object_mut() {
        if let Some(reason) = root {
            object.insert("crateRoot".to_owned(), reason.into());
        }
        if !children.is_empty() {
            object.insert("childModules".to_owned(), Value::from(children));
        }
    }
    answer
}

/// The answer for an exclusive file delete whose module name occurs where no edge explains it.
fn module_unproven(
    scope: Scope,
    label: &str,
    module: &str,
    net: &super::name_net::NameNet,
) -> Value {
    json!({
        "status": "UNPROVEN",
        "scope": scope_name(scope),
        "symbol": label,
        "reason": format!(
            "no graph edge from outside uses this file, but its module name `{module}` occurs \
             where the graph cannot see: {}. Nothing was planned.",
            net.summary(module)
        ),
        "unexplainedOccurrences": net.report(),
        "outsiders": [],
    })
}

/// The module name's occurrences reported with a file delete, when there are any.
fn module_notes(module: &str, net: &super::name_net::NameNet) -> Vec<Value> {
    if net.is_clear() {
        return Vec::new();
    }
    let mut note = net.report();
    if let Some(object) = note.as_object_mut() {
        object.insert("symbol".to_owned(), module.into());
        object.insert("role".to_owned(), "module".into());
    }
    vec![note]
}

/// The name other code reaches a file's module by, and its occurrences that neither the file
/// itself nor the plan's import cuts explain.
///
/// Graph edges miss a Rust path inside a macro argument, a dynamic `import()` or `require()` of a
/// computed path, a plugin list that names the module in a string, an `importlib` call. The name
/// is the file's stem, or its directory's for a `mod.rs`, `index.*` or `__init__.py`; a stem
/// that is no identifier (`my-module`) is searched by its longest identifier part.
fn module_net(
    state: &RepositoryState,
    path: &str,
    cuts: &[Cut],
) -> (String, super::name_net::NameNet) {
    let normalized = path.replace('\\', "/");
    let mut parts = normalized.rsplit('/');
    let file = parts.next().unwrap_or_default();
    let stem = file.split_once('.').map_or(file, |(stem, _)| stem);
    let stem = if matches!(stem, "mod" | "index" | "__init__") {
        parts.next().unwrap_or(stem)
    } else {
        stem
    };
    let module = stem
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .max_by_key(|part| part.len())
        .unwrap_or(stem)
        .to_owned();
    let mut explained = super::name_net::Explained::new();
    explained.range(&normalized, 0, usize::MAX);
    for cut in cuts {
        explained.range(&cut.file, cut.start, cut.end);
    }
    let net = super::name_net::NameNet::scan(state, &module, &explained);
    (module, net)
}

/// Code, a string, or a file nobody read: the module may still be reached. A comment is not a
/// use; it is reported with the plan.
fn module_in_use(net: &super::name_net::NameNet) -> bool {
    !net.unexplained.is_empty()
        || !net.unreadable.is_empty()
        || net
            .text
            .iter()
            .any(|found| found.occurrence.context == crate::lexical::Context::StringText)
}

fn indexes_in_files(graph: &Graph, paths: &[String]) -> BTreeSet<NodeIndex> {
    let mut inside = BTreeSet::new();
    for node in graph.nodes() {
        let listed = (node.kind == NodeKind::File && paths.iter().any(|path| path == &node.label))
            || node
                .span
                .as_ref()
                .is_some_and(|span| paths.iter().any(|path| path == &span.file));
        if !listed {
            continue;
        }
        if let Some(index) = graph.node_index(node.id.as_str()) {
            inside.insert(index);
        }
    }
    inside
}

fn external_uses(graph: &Graph, inside: &BTreeSet<NodeIndex>) -> Vec<Outsider> {
    let mut found = Vec::new();
    for edge in graph.edges() {
        if !is_external_use(&edge.kind) {
            continue;
        }
        let Some(target) = graph.node_index(edge.target.as_str()) else {
            continue;
        };
        if !inside.contains(&target) {
            continue;
        }
        let Some(source) = graph.node_index(edge.source.as_str()) else {
            continue;
        };
        if inside.contains(&source) {
            continue;
        }
        found.push(outsider(graph, edge, source));
    }
    found
}

fn file_rows(graph: &Graph, inside: &BTreeSet<NodeIndex>) -> Vec<Value> {
    inside
        .iter()
        .filter_map(|index| {
            let node = graph.node_at(*index)?;
            Some(json!({
                "id": node.id.as_str(),
                "symbol": node.label.as_str(),
                "kind": node.kind.as_str(),
                "role": if node.kind == NodeKind::File { "file" } else { "contained" },
                "file": node.span.as_ref().map_or(node.label.as_str(), |span| span.file.as_str()),
                "line": node.span.as_ref().map(|span| span.start.line),
            }))
        })
        .collect()
}

fn outsider_values(graph: &Graph, outsiders: &[Outsider]) -> Vec<Value> {
    outsiders
        .iter()
        .filter_map(|item| {
            let node = graph.node_at(item.source)?;
            Some(json!({
                "id": node.id.as_str(),
                "symbol": node.label.as_str(),
                "kind": node.kind.as_str(),
                "relation": item.relation.as_str(),
                "file": item.file.as_deref(),
                "line": item.line,
            }))
        })
        .collect()
}

const fn is_external_use(kind: &EdgeKind) -> bool {
    is_use(kind) || matches!(kind, EdgeKind::Imports | EdgeKind::ReExports)
}

fn blocked(
    graph: &Graph,
    scope: Scope,
    symbol: &str,
    reason: &str,
    outsiders: &[Outsider],
) -> Value {
    json!({
        "status": "BLOCKED",
        "scope": scope_name(scope),
        "symbol": symbol,
        "reason": reason,
        "outsiders": outsiders.iter().filter_map(|outsider| {
            let node = graph.node_at(outsider.source)?;
            Some(json!({
                "id": node.id.as_str(),
                "symbol": node.label.as_str(),
                "kind": node.kind.as_str(),
                "relation": outsider.relation.as_str(),
                "file": outsider.file.as_deref(),
                "line": outsider.line,
            }))
        }).collect::<Vec<_>>(),
    })
}

fn too_large(scope: Scope, symbol: &str) -> Value {
    json!({
        "status": "BLOCKED",
        "scope": scope_name(scope),
        "symbol": symbol,
        "reason": "the closure exceeds 200 symbols; narrow the selection. Nothing was planned.",
        "outsiders": [],
    })
}

fn use_target(graph: &Graph, edge: &Edge) -> Option<NodeIndex> {
    if !is_use(&edge.kind) {
        return None;
    }
    let index = graph.node_index(edge.target.as_str())?;
    let node = graph.node_at(index)?;
    (!is_container(&node.kind)).then_some(index)
}

fn encloses(graph: &Graph, outer: NodeIndex, inner: NodeIndex) -> bool {
    match (
        graph.node_at(outer).and_then(|node| node.span.clone()),
        graph.node_at(inner).and_then(|node| node.span.clone()),
    ) {
        (Some(outer), Some(inner)) => span_contains(&outer, &inner),
        _ => false,
    }
}

fn span_contains(outer: &SourceSpan, inner: &SourceSpan) -> bool {
    outer.file == inner.file
        && outer.start <= inner.start
        && outer.end >= inner.end
        && (outer.start != inner.start || outer.end != inner.end)
}

fn spans_overlap(left: &SourceSpan, right: &SourceSpan) -> bool {
    left.file == right.file && left.start < right.end && right.start < left.end
}

const fn is_use(kind: &EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls
            | EdgeKind::References
            | EdgeKind::Exposes
            | EdgeKind::Reads
            | EdgeKind::Writes
    )
}

const fn is_container(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::File | NodeKind::Module | NodeKind::Package | NodeKind::Repository
    )
}

const fn is_handler_kind(kind: &NodeKind) -> bool {
    matches!(kind, NodeKind::Function | NodeKind::Method)
}

/// Kinds whose source is a declaration [`crate::declaration::locate`] can bound.
const fn is_declaration(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Function
            | NodeKind::Method
            | NodeKind::Struct
            | NodeKind::Enum
            | NodeKind::Trait
            | NodeKind::TypeAlias
            | NodeKind::Constant
            | NodeKind::Static
    )
}

const fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Exclusive => "exclusive",
        Scope::Connected => "connected",
    }
}

/// `NOT_FOUND` with the resolver's candidates, and — for a bare route path such as `/health`,
/// which names no symbol — the endpoints that serve that path.
fn not_found(graph: &Graph, symbol: &str) -> Value {
    let mut answer = super::not_found(graph, symbol);
    let counted = answer
        .get("candidateCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if counted > 0 || !symbol.starts_with('/') {
        return answer;
    }
    let routes = graph
        .nodes()
        .iter()
        .filter(|node| {
            node.kind == NodeKind::Endpoint
                && node
                    .label
                    .split_once(' ')
                    .is_some_and(|(_, path)| path == symbol)
        })
        .map(|node| Value::from(node.id.as_str()))
        .collect::<Vec<_>>();
    if routes.is_empty() {
        return answer;
    }
    answer["reason"] = Value::from(
        "a bare path names no symbol; the endpoints below serve it. Pass one of their ids, or \
         its METHOD /path label",
    );
    answer["candidateCount"] = Value::from(routes.len());
    answer["truncated"] = Value::from(false);
    answer["candidates"] = Value::Array(routes);
    answer
}

#[cfg(test)]
mod tests {
    use super::extent::{Cut, Declared, Sources};
    use super::{Closure, gate_culprits};
    use std::collections::BTreeMap;
    use weavatrix_graph::NodeIndex;

    fn member(text: &str, from: &str, through: &str) -> Declared {
        let start = text.find(from).expect("start");
        let end = text.find(through).expect("end") + through.len();
        Declared {
            cut: Cut {
                file: "src/a.mjs".to_owned(),
                start,
                end,
            },
            leading: String::new(),
            start,
            signature_end: end,
            body: None,
            default_export: false,
        }
    }

    #[test]
    fn the_callee_whose_own_cut_breaks_the_file_is_the_one_kept() {
        let text = "export const api = {\n  seed() {\n    return 1\n  },\n  other() {\n    return 2\n  },\n}\n";
        let sources = Sources::with("src/a.mjs", text);
        let mut closure = Closure::seed(NodeIndex::new(0));
        closure.insert(NodeIndex::new(1), "callee");
        closure.insert(NodeIndex::new(2), "callee");
        closure.insert(NodeIndex::new(3), "referrer");
        let declared = BTreeMap::from([
            // `seed() {...}` without its comma leaves `{\n,\n  other()`.
            (NodeIndex::new(1), member(text, "  seed", "1\n  }")),
            (NodeIndex::new(2), member(text, "  other", "2\n  },\n")),
            (NodeIndex::new(3), member(text, "  seed", "1\n  }")),
        ]);
        let culprits = gate_culprits(&closure, &declared, &sources);
        assert_eq!(
            culprits.keys().copied().collect::<Vec<_>>(),
            vec![NodeIndex::new(1)],
            "only a callee is kept, and only the one whose cut breaks the file"
        );
        let reason = culprits
            .get(&NodeIndex::new(1))
            .map(|keep| keep.reason.clone())
            .unwrap_or_default();
        assert!(reason.contains("does not parse"), "{reason}");
    }
}
