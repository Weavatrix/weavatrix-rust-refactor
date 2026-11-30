//! What moving a declaration to another file would do, and the edit plan that does it.
//!
//! The answer has two halves. The cycle projection says which file dependencies the move puts on
//! a cycle. For Rust it simulates the moved symbol's graph edges in their new file, and a cycle
//! is informational: modules of one crate may depend on each other. For an ES module it reads the
//! static imports of the files as the plan leaves them, and a cycle bears on the verdict: one of
//! whose modules reads another's binding while it loads is refused (see `script_cycles`). The
//! plan is the mechanical half: cut
//! the declaration with its attached docs and attributes (and a Rust type's `impl` blocks),
//! insert it into `to_file` — creating the file, and the `mod` declaration Rust needs, when it
//! does not exist — import what the moved code uses, and keep every reference to the old place
//! resolving.
//!
//! A move is planned only where the planner can prove it neither loses code nor breaks a
//! reference: Rust modules of one crate, and ES-module JavaScript/TypeScript. Anything it cannot
//! prove is refused (`BLOCKED`, `CONFLICT`, `NOT_SUPPORTED`) or labelled `PARTIAL` with
//! `uncertainReferences`. The repository-wide name scan ([`NameNet`]) has the last word: an
//! occurrence of the name the language planner did not account for keeps the plan `PARTIAL`,
//! never `COMPLETE`.
//!
//! The planned result of every touched file is run through the same syntax gate the applier
//! uses; a plan whose result would not parse is refused here rather than at preview.

#[cfg(test)]
mod cycle_tests;
mod load_time;
mod rust;
mod rust_globs;
mod rust_items;
mod rust_modules;
mod rust_needs;
mod rust_private;
mod rust_refs;
mod rust_traits;
mod script;
mod script_cycles;
mod target;
mod text;

use crate::declaration::{DeclarationRange, locate};
use crate::evidence::{declaring_file, read_source};
use crate::operations::name_net::{Completeness, Explained, NameNet, bare_name};
use crate::plan::PlanBuilder;
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use target::Family;
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// Which file each symbol lives in, by node id.
fn owners(state: &RepositoryState) -> BTreeMap<String, String> {
    state
        .graph()
        .nodes()
        .iter()
        .filter_map(|node| {
            let file = node
                .span
                .as_ref()
                .map_or_else(|| node.label.clone(), |span| span.file.clone());
            (!file.is_empty()).then(|| (node.id.as_str().to_owned(), file))
        })
        .collect()
}

/// File-level dependency edges, with the moved symbol's own edges redirected.
///
/// Only relations that make one file need another take part. Containment says where a symbol
/// lives, which is exactly what the move changes, so counting it would report the move as its
/// own consequence.
fn file_edges(
    state: &RepositoryState,
    owners: &BTreeMap<String, String>,
    moved: Option<(&str, &str)>,
) -> BTreeSet<(String, String)> {
    let owner = |id: &str| -> Option<String> {
        // The moved symbol is treated as already living in its destination.
        match moved {
            Some((moved_id, destination)) if id == moved_id => Some(destination.to_owned()),
            _ => owners.get(id).cloned(),
        }
    };
    let mut edges = BTreeSet::new();
    for edge in state.graph().edges() {
        if matches!(edge.kind, EdgeKind::Contains) {
            continue;
        }
        let (Some(source), Some(target)) =
            (owner(edge.source.as_str()), owner(edge.target.as_str()))
        else {
            continue;
        };
        if source != target {
            edges.insert((source, target));
        }
    }
    edges
}

/// Files reachable from `start`, for cycle detection.
fn reaches(edges: &BTreeSet<(String, String)>, start: &str, goal: &str) -> bool {
    let mut adjacency: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (source, target) in edges {
        adjacency
            .entry(source.as_str())
            .or_default()
            .push(target.as_str());
    }
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([start]);
    while let Some(current) = queue.pop_front() {
        if current == goal && !seen.is_empty() {
            return true;
        }
        if !seen.insert(current.to_owned()) {
            continue;
        }
        for next in adjacency.get(current).into_iter().flatten() {
            if *next == goal {
                return true;
            }
            queue.push_back(next);
        }
    }
    false
}

/// Every file-to-file cycle the edge set contains, as ordered pairs.
fn cycles(edges: &BTreeSet<(String, String)>) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (source, target) in edges {
        if source < target && edges.contains(&(target.clone(), source.clone())) {
            found.push((source.clone(), target.clone()));
        } else if source != target && reaches(edges, target, source) {
            let pair = (source.clone(), target.clone());
            if !found.contains(&pair) {
                found.push(pair);
            }
        }
    }
    found
}

/// One move, resolved and read.
struct Request<'a> {
    state: &'a RepositoryState,
    label: &'a str,
    from: &'a str,
    to: &'a str,
    name: &'a str,
    source: &'a str,
    /// The declaration as [`locate`] found it: attached trivia, start and end.
    range: DeclarationRange,
    /// The destination's text; `None` when the file does not exist yet.
    destination: Option<&'a str>,
}

impl Request<'_> {
    /// A refusal under `status`, naming the move, why, and the details behind it.
    fn refuse(&self, status: &str, reason: impl Into<String>, details: Vec<Value>) -> Value {
        json!({
            "status": status,
            "reason": reason.into(),
            "move": {"symbol": self.label, "from": self.from, "to": self.to},
            "details": Value::Array(details),
        })
    }
}

/// What a language planner decided.
#[derive(Default)]
struct Planned {
    edits: text::Edits,
    /// New files, `(path, content)`.
    creates: Vec<(String, String)>,
    /// References the plan could not prove, each `{file, reason}`.
    uncertain: Vec<Value>,
    /// What the plan changed beyond cutting and inserting, in words.
    adjustments: Vec<String>,
    /// Occurrences of the name the plan accounts for.
    explained: Explained,
    /// Files other than the destination whose import of the symbol now names the new file.
    rewritten: BTreeSet<String>,
    /// The cycles the planner projected itself, from the files as the plan leaves them; `None`
    /// takes them from the graph's edges.
    cycles: Option<Cycles>,
}

/// What a move does to the dependency cycles between files.
struct Cycles {
    /// Dependencies `(from, to)` that lie on a cycle after the move and did not before.
    introduced: Vec<(String, String)>,
    /// Dependencies that lay on a cycle before the move and no longer do.
    removed: Vec<(String, String)>,
    /// How many dependencies lie on a cycle, before and after.
    before: usize,
    after: usize,
    /// Dependencies the move adds.
    new_dependencies: Vec<(String, String)>,
    /// One cycle the move creates or lengthens per group of files it ties together, as the
    /// files around it, the first repeated at the end. Empty for a projection from the graph.
    paths: Vec<Vec<String>>,
}

impl Cycles {
    /// The projection from the graph: the moved symbol's edges redirected to its new file.
    fn from_graph(state: &RepositoryState, id: &str, to: &str) -> Self {
        let owners = owners(state);
        let before = file_edges(state, &owners, None);
        let after = file_edges(state, &owners, Some((id, to)));
        let cycles_before = cycles(&before);
        let cycles_after = cycles(&after);
        Self {
            introduced: cycles_after
                .iter()
                .filter(|cycle| !cycles_before.contains(cycle))
                .cloned()
                .collect(),
            removed: cycles_before
                .iter()
                .filter(|cycle| !cycles_after.contains(cycle))
                .cloned()
                .collect(),
            before: cycles_before.len(),
            after: cycles_after.len(),
            new_dependencies: after
                .iter()
                .filter(|edge| !before.contains(*edge))
                .cloned()
                .collect(),
            paths: Vec::new(),
        }
    }

    fn pairs(pairs: &[(String, String)]) -> Vec<Value> {
        pairs.iter().map(|(a, b)| json!([a, b])).collect()
    }

    /// The answer's `cycles` member.
    fn report(&self, rust: bool) -> Value {
        json!({
            "introduced": Self::pairs(&self.introduced),
            "removed": Self::pairs(&self.removed),
            "before": self.before,
            "after": self.after,
            "paths": self.paths,
            "bearing": if rust { "INFORMATIONAL" } else { "VERDICT" },
        })
    }

    /// Each cycle the move creates or lengthens, written `a -> b -> a`: the paths, or the
    /// dependencies when the projection has no paths.
    fn written(&self) -> Vec<(String, Vec<String>)> {
        if self.paths.is_empty() {
            return self
                .introduced
                .iter()
                .map(|(from, to)| (format!("{from} -> {to}"), vec![from.clone(), to.clone()]))
                .collect();
        }
        self.paths
            .iter()
            .map(|path| (path.join(" -> "), path.clone()))
            .collect()
    }

    /// One `uncertainReferences` entry per cycle a planned move creates or lengthens. A cycle
    /// one of whose modules reads another's binding while loading was refused before it got
    /// here, so each of these carries functions and types used after loading only; the plan
    /// applies, but whether the cycle may stay is the agent's call, so it is never `COMPLETE`.
    fn doubts(&self) -> Vec<Value> {
        self.written()
            .into_iter()
            .map(|(written, path)| {
                json!({
                    "file": path.first().cloned().unwrap_or_default(),
                    "kind": "IMPORT_CYCLE",
                    "cycle": path,
                    "reason": format!(
                        "the move creates or lengthens the ES-module import cycle {written}. No \
                         module of it reads another's binding while it loads (they use them \
                         inside functions, or as types), so import order does not break it \
                         now; a top-level read of one of them added later would be a TDZ \
                         ReferenceError"
                    ),
                })
            })
            .collect()
    }

    /// One warning per cycle, naming it.
    fn warnings(&self) -> Vec<String> {
        self.written()
            .into_iter()
            .map(|(written, _)| format!("IMPORT_CYCLE: {written}"))
            .collect()
    }
}

/// The answer's `next`, agreeing with its verdict and completeness: a cycle is named first.
fn next_step(cycles: Option<&Cycles>, uncertain: &[Value]) -> String {
    if let Some((written, _)) = cycles.and_then(|cycles| cycles.written().into_iter().next()) {
        return format!(
            "the plan is PARTIAL: it creates the import cycle {written}, which no module of it \
             reads while loading. Apply it with apply_edit_plan (preview -> confirm) only if \
             that cycle may stay, review uncertainReferences, and run the program afterwards"
        );
    }
    if uncertain.is_empty() {
        "apply the plan with apply_edit_plan (preview -> confirm); every occurrence of the name \
         is accounted for"
            .to_owned()
    } else {
        "the plan is PARTIAL: review uncertainReferences before applying it with \
         apply_edit_plan, and build the project afterwards"
            .to_owned()
    }
}

pub(super) fn move_symbol(state: &RepositoryState, arguments: &Value) -> Value {
    let symbol = arguments.get("symbol").and_then(Value::as_str);
    let to_file = arguments.get("to_file").and_then(Value::as_str);
    let (Some(symbol), Some(to_file)) = (symbol, to_file) else {
        return super::invalid_args("move_symbol", &["symbol", "to_file"]);
    };
    let to = match target::normalize(to_file) {
        Ok(to) => to,
        Err(reason) => {
            return json!({
                "status": "INVALID_ARGS",
                "operation": "move_symbol",
                "invalid": ["to_file"],
                "reason": format!("{reason}. Nothing was read or planned."),
            });
        }
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return super::not_found(state.graph(), symbol);
    };
    let Some(node) = state.graph().node_at(index) else {
        return super::not_found(state.graph(), symbol);
    };
    let Some(from) = declaring_file(node).map(|file| file.replace('\\', "/")) else {
        return json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the selected node has no declaring file, so there is nothing to move",
            "symbol": symbol,
        });
    };
    if from == to {
        return json!({
            "status": "NO_CHANGE",
            "reason": format!("{symbol} already lives in {to}"),
        });
    }
    let name = bare_name(&node.label).to_owned();
    let read = match read_move(state, node, &from, &to, &name) {
        Ok(read) => read,
        Err(refusal) => return refusal,
    };
    let request = Request {
        state,
        label: &node.label,
        from: &from,
        to: &to,
        name: &name,
        source: &read.source,
        range: read.range,
        destination: read.destination.as_deref(),
    };
    let planned = match read.family {
        Family::Rust => rust::plan(&request),
        Family::Script => script::plan(&request),
    };
    match planned {
        Ok(planned) => answer(node, &request, read.family, planned),
        Err(refusal) => refusal,
    }
}

/// The files of a move, read; or the refusal that says why it cannot be planned.
struct Read {
    family: Family,
    source: String,
    range: DeclarationRange,
    destination: Option<String>,
}

fn read_move(
    state: &RepositoryState,
    node: &weavatrix_rust::Node,
    from: &str,
    to: &str,
    name: &str,
) -> Result<Read, Value> {
    let refuse = |status: &str, reason: String| {
        json!({
            "status": status,
            "reason": reason,
            "move": {"symbol": node.label, "from": from, "to": to},
        })
    };
    let family = match (target::family(from), target::family(to)) {
        (Some(left), Some(right)) if left == right => left,
        _ => {
            return Err(refuse(
                "NOT_SUPPORTED",
                format!(
                    "move_symbol plans moves between Rust modules of one crate and between ES \
                     modules (JavaScript/TypeScript); {from} -> {to} is neither, and imports \
                     written in another language's syntax would not run"
                ),
            ));
        }
    };
    if !matches!(
        node.kind,
        NodeKind::Function
            | NodeKind::Struct
            | NodeKind::Enum
            | NodeKind::Trait
            | NodeKind::TypeAlias
            | NodeKind::Constant
            | NodeKind::Static
    ) {
        return Err(refuse(
            "NOT_SUPPORTED",
            format!(
                "{} is a {}; only top-level functions, types, traits, constants and statics \
                 move (a method moves with its type)",
                node.label,
                node.kind.as_str()
            ),
        ));
    }
    let source = read_source(state.root(), from).ok_or_else(|| {
        refuse(
            "SOURCE_UNAVAILABLE",
            format!("{from} cannot be read (missing, too large or not UTF-8)"),
        )
    })?;
    let line = node.span.as_ref().map_or(1, |span| span.start.line);
    let range = locate(&source, from, name, line).ok_or_else(|| super::stale_graph(from))?;
    let path = state.root().join(to);
    let destination = if path.is_dir() {
        return Err(refuse(
            "BLOCKED",
            format!("{to} is a directory, not a file"),
        ));
    } else if path.exists() || path.is_symlink() {
        Some(read_source(state.root(), to).ok_or_else(|| {
            refuse(
                "BLOCKED",
                format!("{to} exists but cannot be read (too large or not UTF-8)"),
            )
        })?)
    } else {
        None
    };
    Ok(Read {
        family,
        source,
        range,
        destination,
    })
}

fn answer(
    node: &weavatrix_rust::Node,
    request: &Request<'_>,
    family: Family,
    mut planned: Planned,
) -> Value {
    let state = request.state;
    let id = node.id.as_str();
    let cycles = planned
        .cycles
        .take()
        .unwrap_or_else(|| Cycles::from_graph(state, id, request.to));
    let new_dependencies = cycles
        .new_dependencies
        .iter()
        .map(|(source, target)| json!({"from": source, "to": target}))
        .collect::<Vec<_>>();
    let owners = owners(state);
    let importers = state
        .graph()
        .edges()
        .iter()
        .filter(|edge| edge.kind != EdgeKind::Contains && edge.target.as_str() == id)
        .filter_map(|edge| owners.get(edge.source.as_str()).cloned())
        .filter(|file| file != request.from)
        .collect::<BTreeSet<_>>();
    // An intra-crate Rust module cycle is legal; an ES-module cycle can leave a binding
    // uninitialized at load time.
    let rust = family == Family::Rust;
    let violates = !cycles.introduced.is_empty() && !rust;
    let mut net = NameNet::scan(state, request.name, &planned.explained);
    // A doc test that names the symbol by its old path fails `cargo test --doc` after the move.
    net.promote_doc_tests(state);
    let mut uncertain = planned.uncertain;
    uncertain.extend(net.open_references(request.name));
    // A cycle the verdict names is a doubt the plan carries, so the label, the verdict and the
    // next step agree: `WOULD_VIOLATE` is never `COMPLETE`.
    let warnings = if violates {
        uncertain.extend(cycles.doubts());
        cycles.warnings()
    } else {
        Vec::new()
    };
    // Every edit is placed by a parser (the declaration's extent, a parsed `use` tree or import
    // statement, the destination's own items), so none rests on a text match: completeness
    // turns on what the planner and the net leave open.
    let completeness = Completeness::from_evidence(0, uncertain.len()).as_str();
    let plan = match build_plan(
        request,
        planned.edits,
        &planned.creates,
        completeness,
        &uncertain,
    ) {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    let mut answer = json!({
        "status": "EVALUATED",
        "verdict": if violates { "WOULD_VIOLATE" } else { "FEASIBLE" },
        "completeness": completeness,
        "move": {
            "symbol": node.label,
            "from": request.from,
            "to": request.to,
            "createsFile": request.destination.is_none(),
        },
        "cycles": cycles.report(rust),
        "architecture": {
            "evaluated": false,
            "reason": if rust {
                "move_symbol evaluates no architecture rules; only file-level dependency \
                 cycles are projected"
            } else {
                "move_symbol evaluates no architecture rules; only the import cycles of the \
                 modules as the plan leaves them are projected"
            },
        },
        "blastRadius": {
            "importers": importers.iter().collect::<Vec<_>>(),
            "newDependencies": new_dependencies,
        },
        "fidelity": "PROJECTED_FROM_GRAPH_EDGES",
        "plan": plan,
        "uncertainReferences": uncertain,
        "unexplainedOccurrences": net.report(),
        "adjustments": planned.adjustments,
        "next": next_step(violates.then_some(&cycles), &uncertain),
    });
    if !warnings.is_empty() {
        answer["warnings"] = Value::Array(warnings.into_iter().map(Value::from).collect());
    }
    answer
}

/// The edit plan, after checking that every planned file still parses.
fn build_plan(
    request: &Request<'_>,
    edits: text::Edits,
    creates: &[(String, String)],
    completeness: &str,
    uncertain: &[Value],
) -> Result<Value, Value> {
    let results = edits.results().map_err(|file| {
        request.refuse(
            "BLOCKED",
            format!("the planned edits of {file} overlap; nothing was planned"),
            Vec::new(),
        )
    })?;
    let mut broken = Vec::new();
    let new_files = creates
        .iter()
        .map(|(path, content)| (path.clone(), String::new(), content.clone()));
    for (path, before, after) in results.into_iter().chain(new_files) {
        if let Some(refusal) = super::syntax_gate::regression(&path, &before, &after) {
            broken.push(json!({"path": path, "message": refusal.get("message").cloned()}));
        }
    }
    if !broken.is_empty() {
        return Err(request.refuse(
            "BLOCKED",
            "the planned result would not parse, so nothing was planned",
            broken,
        ));
    }
    let mut builder = edits.into_plan(PlanBuilder::new("move_symbol"))?;
    for (path, content) in creates {
        builder = builder.create(path, content.clone());
    }
    let mut plan = builder.build();
    plan["completeness"] = Value::from(completeness);
    plan["uncertainReferences"] = Value::Array(uncertain.to_vec());
    Ok(plan)
}
