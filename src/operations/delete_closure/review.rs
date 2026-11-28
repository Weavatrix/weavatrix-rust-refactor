//! What the graph cannot see, checked before anything is deleted.
//!
//! The walk trusts edges, and edges miss uses: a call inside `assert_eq!(...)`, a function
//! passed as a value (`values.map(double)`, `map(bump, xs)`), a `getattr(m, "name")` string, a
//! call from module-level code or from an anonymous callback (the graph attributes those to the
//! file, and the walk does not treat a file as a caller). Before a plan is answered every
//! deleted symbol's name is looked up across every indexed file ([`NameNet`]), with the plan's
//! own cuts as the only explanation, and every file-level use edge is checked against the cuts.
//!
//! * The selection: an unexplained code or string occurrence makes the answer `UNPROVEN`; a
//!   file-level use, a use through the module surface (a default import, an alias that is
//!   still used), a program entry point, or a declaration the language calls by role (a trait
//!   impl method, a dunder, a constructor) makes it `BLOCKED`.
//! * A callee or handler the walk took in: any of those keeps it, with the reason, and the walk
//!   runs again without it — its own callees may now be used by it. A callee bound by a
//!   framework attribute or decorator (`@pytest.fixture`, `#[no_mangle]`) is kept as well: the
//!   framework may call it beyond the closure's own calls. A decorator that only wraps the
//!   function (`@contextmanager`, `#[tracing::instrument]`) binds nothing.
//! * A direct referrer `connected` deletes: an entry point or a by-role declaration blocks; its
//!   other uses are reported with the plan, as its graph callers are.
//!
//! A code occurrence in a file of another language family is not a use: TypeScript cannot
//! call a Python function by name, and the bindings that cross languages (`#[pyfunction]`,
//! `#[wasm_bindgen]`, `#[no_mangle]`) are attributes the binding check reads. A string in
//! another language still counts. A comment that names a deleted symbol is never a use. It
//! is reported for review.

use super::extent::{Cut, Declared, Sources, byte_at};
use super::surface::{self, Modules, Use};
use super::{Closure, Keep, Outsider, Scope, Walk, is_container, is_use, outsider};
use crate::lexical::{Context, RepoOccurrence, repository_occurrences};
use crate::operations::name_net::{Explained, NameNet, bare_name, binding};
use blazingly_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use weavatrix_graph::{Graph, NodeIndex};
use weavatrix_rust::{NodeKind, RepositoryState};

/// Decorators and attributes that wrap a function and register it nowhere.
const WRAPPERS: [&str; 5] = [
    "contextmanager",
    "asynccontextmanager",
    "instrument",
    "wraps",
    "retry",
];

/// Every name's occurrences, scanned once per call however often the walk reruns, and every
/// module file's imports.
#[derive(Default)]
pub(super) struct Names {
    scanned: BTreeMap<String, (Vec<RepoOccurrence>, Vec<String>)>,
    modules: Modules,
}

impl Names {
    /// The occurrences of `name` the cuts do not explain, for a symbol declared in `declaring`.
    fn net(
        &mut self,
        state: &RepositoryState,
        name: &str,
        explained: &Explained,
        declaring: &str,
    ) -> NameNet {
        let (found, unreadable) = self.scanned.entry(name.to_owned()).or_insert_with(|| {
            let (found, mut unreadable) = repository_occurrences(state, name);
            // A file the graph still lists but that is gone from disk holds no use. One that is
            // there and could not be read (too large, not UTF-8) may.
            unreadable.retain(|file| state.root().join(file).exists());
            (found, unreadable)
        });
        let home = family(declaring);
        let mut net = NameNet {
            unreadable: unreadable.clone(),
            ..NameNet::default()
        };
        for occurrence in found.iter() {
            if explained.covers(occurrence) {
                continue;
            }
            if occurrence.occurrence.context.is_code() {
                let foreign = home
                    .zip(family(&occurrence.file))
                    .is_some_and(|(home, there)| home != there);
                if !foreign {
                    net.unexplained.push(occurrence.clone());
                }
            } else {
                net.text.push(occurrence.clone());
            }
        }
        net
    }
}

/// The language family whose code can name a declaration of `path` without a binding, or
/// `None` when that is not known (HTML, templates, configuration).
fn family(path: &str) -> Option<&'static str> {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "rs" => Some("rust"),
        "py" | "pyi" | "pyw" => Some("python"),
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => Some("javascript"),
        _ => None,
    }
}

/// What the review found.
#[derive(Default)]
pub(super) struct Findings {
    /// The whole answer, when the selection itself cannot be deleted.
    pub(super) refusal: Option<Value>,
    /// Members the walk must keep on its next run.
    pub(super) vetoes: BTreeMap<NodeIndex, Keep>,
    /// Occurrences reported with the plan without blocking it.
    pub(super) notes: Vec<Value>,
    /// File-level uses of a `connected` referrer, reported with its graph callers.
    pub(super) affected: Vec<Outsider>,
}

/// The inputs every member's review reads.
pub(super) struct Plan<'a> {
    pub(super) state: &'a RepositoryState,
    pub(super) walk: &'a Walk<'a>,
    pub(super) closure: &'a Closure,
    pub(super) declared: &'a BTreeMap<NodeIndex, Declared>,
    pub(super) cuts: &'a [Cut],
    pub(super) sources: &'a Sources,
    pub(super) scope: Scope,
    /// The selection's graph label, for a refusal.
    pub(super) label: &'a str,
}

/// One member's evidence.
struct Evidence {
    name: String,
    /// Any binding the leading trivia carries, wrappers included, for the reviewer's notes.
    binding: Option<String>,
    /// A binding that registers it with a framework: something beyond the closure calls it.
    registers: Option<String>,
    entry: bool,
    /// Why the language calls it by role: a trait impl method, a dunder, a constructor.
    implicit: Option<String>,
    file_uses: Vec<Outsider>,
    /// Uses through the module surface the name net cannot see, with their sites.
    surface: Vec<Use>,
    net: NameNet,
}

pub(super) fn review(plan: &Plan<'_>, names: &mut Names) -> Findings {
    let mut explained = Explained::new();
    for cut in plan.cuts {
        explained.range(&cut.file, cut.start, cut.end);
    }
    let mut findings = Findings::default();
    for member in &plan.closure.order {
        let role = plan.closure.roles.get(member).copied().unwrap_or("callee");
        if matches!(role, "route" | "contained") || nested(plan, *member) {
            continue;
        }
        let Some(evidence) = evidence(plan, *member, &explained, names) else {
            continue;
        };
        match role {
            "seed" => seed(plan, &evidence, &mut findings),
            "referrer" => referrer(plan, *member, evidence, &mut findings),
            _ => taken_in(*member, role, evidence, &mut findings),
        }
        if findings.refusal.is_some() {
            return findings;
        }
    }
    if plan.scope == Scope::Exclusive {
        findings.refusal = contained_in_use(plan);
    }
    findings
}

/// A member declared inside another member's cut goes with it whatever its own name shows.
fn nested(plan: &Plan<'_>, member: NodeIndex) -> bool {
    let Some(own) = plan.declared.get(&member) else {
        return false;
    };
    plan.declared.iter().any(|(other, found)| {
        *other != member
            && found.cut.file == own.cut.file
            && found.cut.start <= own.cut.start
            && own.cut.end <= found.cut.end
            && (found.cut.start, found.cut.end) != (own.cut.start, own.cut.end)
    })
}

fn evidence(
    plan: &Plan<'_>,
    member: NodeIndex,
    explained: &Explained,
    names: &mut Names,
) -> Option<Evidence> {
    let node = plan.walk.graph.node_at(member)?;
    if is_container(&node.kind) || node.kind == NodeKind::Endpoint {
        return None;
    }
    let name = bare_name(&node.label).to_owned();
    if name.is_empty() {
        return None;
    }
    let file = node.span.as_ref()?.file.clone();
    let declared = plan.declared.get(&member);
    let leading = declared.map_or("", |declared| declared.leading.as_str());
    let found = binding(&name, leading);
    let registers = registering(&name, leading, found.clone());
    let entry = name == "main" || name == "__main__";
    let implicit = declared.and_then(|declared| {
        let source = plan.sources.text(&file)?;
        super::implicit::implicit(&file, source, &name, declared.start)
    });
    let surface = declared
        .filter(|_| surface::is_module_file(&file))
        .map(|declared| surface_uses(plan, names, &name, &file, declared, explained))
        .unwrap_or_default();
    Some(Evidence {
        binding: found,
        registers,
        entry,
        implicit,
        file_uses: file_uses(plan, member),
        surface,
        net: names.net(plan.state, &name, explained, &file),
        name,
    })
}

/// A JavaScript or TypeScript declaration's uses the name net cannot see: imports of its
/// module's default export, and aliases (`import { name as other }`,
/// `export { name as other } from`) whose own name is still used outside the plan's cuts.
fn surface_uses(
    plan: &Plan<'_>,
    names: &mut Names,
    name: &str,
    file: &str,
    declared: &Declared,
    explained: &Explained,
) -> Vec<Use> {
    let mut found = Vec::new();
    if declared.default_export {
        found.extend(surface::default_imports(
            &mut names.modules,
            plan.state,
            file,
        ));
    }
    for alias in surface::aliases(&mut names.modules, plan.state, file, name) {
        if alias.local == "default" {
            found.push(Use {
                reason: format!(
                    "{} re-exports `{name}` as its own default export",
                    alias.file
                ),
                file: alias.file,
                line: alias.line,
            });
            continue;
        }
        let net = names.net(plan.state, &alias.local, explained, file);
        if blocks(&net) {
            found.push(Use {
                reason: format!(
                    "{}:{} imports or re-exports `{name}` as `{}`, and {}",
                    alias.file,
                    alias.line,
                    alias.local,
                    net.summary(&alias.local)
                ),
                file: alias.file,
                line: alias.line,
            });
        }
    }
    found
}

/// Surface uses as outsider rows, against the importing file's node.
fn surface_outsiders(graph: &Graph, uses: &[Use]) -> Vec<Outsider> {
    uses.iter()
        .filter_map(|found| {
            let source = graph.nodes().iter().find_map(|node| {
                (node.kind == NodeKind::File && node.label.replace('\\', "/") == found.file)
                    .then(|| graph.node_index(node.id.as_str()))
                    .flatten()
            })?;
            Some(Outsider {
                source,
                relation: "imports".to_owned(),
                file: Some(found.file.clone()),
                line: Some(found.line),
            })
        })
        .collect()
}

/// The binding that registers a declaration, ignoring decorators and attributes that only wrap
/// it (`@contextmanager`, `#[tracing::instrument]`).
fn registering(name: &str, leading: &str, found: Option<String>) -> Option<String> {
    found?;
    let kept = leading
        .lines()
        .filter(|line| {
            let line = line.trim();
            let path = line
                .strip_prefix("#[")
                .or_else(|| line.strip_prefix('@'))
                .map(|rest| rest.split(['(', ']', ' ', '=']).next().unwrap_or_default());
            !path.is_some_and(|path| {
                let tail = path.rsplit(['.', ':']).next().unwrap_or(path);
                WRAPPERS.contains(&tail)
            })
        })
        .collect::<Vec<_>>()
        .join("\n");
    binding(name, &kept)
}

/// Use edges from a file or module — module-level code, an anonymous callback — whose site the
/// plan does not cut.
fn file_uses(plan: &Plan<'_>, member: NodeIndex) -> Vec<Outsider> {
    let graph = plan.walk.graph;
    graph
        .incoming_at(member)
        .filter(|edge| is_use(&edge.kind))
        .filter_map(|edge| {
            let source = graph.node_index(edge.source.as_str())?;
            let node = graph.node_at(source)?;
            if !is_container(&node.kind) {
                return None;
            }
            let cut = edge.provenance.span.as_ref().is_some_and(|span| {
                plan.sources
                    .text(&span.file)
                    .and_then(|text| byte_at(text, span.start))
                    .is_some_and(|offset| {
                        plan.cuts.iter().any(|cut| cut.covers(&span.file, offset))
                    })
            });
            (!cut).then(|| outsider(graph, edge, source))
        })
        .collect()
}

/// Code, a string, or a file nobody read: the name may still be used.
fn blocks(net: &NameNet) -> bool {
    !net.unexplained.is_empty()
        || !net.unreadable.is_empty()
        || net
            .text
            .iter()
            .any(|found| found.occurrence.context == Context::StringText)
}

fn comments_only(net: &NameNet) -> NameNet {
    NameNet {
        text: net
            .text
            .iter()
            .filter(|found| found.occurrence.context == Context::Comment)
            .cloned()
            .collect(),
        ..NameNet::default()
    }
}

fn note(name: &str, role: &str, net: &NameNet) -> Value {
    let mut row = net.report();
    if let Some(object) = row.as_object_mut() {
        object.insert("symbol".to_owned(), name.into());
        object.insert("role".to_owned(), role.into());
    }
    row
}

/// The selection the agent named. Its own binding (`#[test]`, `@app.route`) goes with it — that
/// is what deleting it means — and is reported; an entry point is refused.
fn seed(plan: &Plan<'_>, evidence: &Evidence, findings: &mut Findings) {
    let name = evidence.name.as_str();
    if evidence.entry {
        let reason = evidence
            .binding
            .clone()
            .unwrap_or_else(|| format!("`{name}` is a program entry point"));
        findings.refusal = Some(super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            &format!("{reason}; deleting it breaks the program. Nothing was planned."),
            &[],
        ));
        return;
    }
    if let Some(reason) = evidence.implicit.as_deref() {
        findings.refusal = Some(super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            &format!(
                "{reason}; deleting it breaks or silently changes that contract. Nothing was \
                 planned."
            ),
            &[],
        ));
        return;
    }
    if let Some(first) = evidence.surface.first() {
        findings.refusal = Some(super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            &format!(
                "another module still uses this selection under another name ({}); nothing was \
                 planned",
                first.reason
            ),
            &surface_outsiders(plan.walk.graph, &evidence.surface),
        ));
        return;
    }
    if !evidence.file_uses.is_empty() {
        findings.refusal = Some(super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            "module-level code or an anonymous callback still uses this selection; nothing was \
             planned",
            &evidence.file_uses,
        ));
        return;
    }
    if blocks(&evidence.net) {
        findings.refusal = Some(json!({
            "status": "UNPROVEN",
            "scope": super::scope_name(plan.scope),
            "symbol": plan.label,
            "reason": format!(
                "no graph edge outside the closure uses it, but the name occurs where the graph \
                 cannot see: {}. Nothing was planned.",
                evidence.net.summary(name)
            ),
            "unexplainedOccurrences": evidence.net.report(),
            "outsiders": [],
        }));
        return;
    }
    bound(evidence, "seed", findings);
    let comments = comments_only(&evidence.net);
    if !comments.text.is_empty() {
        findings.notes.push(note(name, "seed", &comments));
    }
}

/// A binding that goes with a deleted declaration, reported so the reviewer sees the test,
/// route or fixture that disappears with it.
fn bound(evidence: &Evidence, role: &str, findings: &mut Findings) {
    if let Some(binding) = evidence.binding.as_deref() {
        findings.notes.push(json!({
            "symbol": evidence.name,
            "role": role,
            "binding": binding,
            "note": "the declaration is bound by a framework or entry point; deleting it removes that binding too",
        }));
    }
}

fn referrer(plan: &Plan<'_>, member: NodeIndex, evidence: Evidence, findings: &mut Findings) {
    if evidence.entry {
        findings.refusal = Some(super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            "a direct referrer is a program entry point; deleting it breaks the program. \
             Nothing was planned.",
            &[outsider_of(plan, member)],
        ));
        return;
    }
    if let Some(reason) = evidence.implicit.as_deref() {
        findings.refusal = Some(super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            &format!(
                "a direct referrer is called by role ({reason}); deleting it breaks or silently \
                 changes that contract. Nothing was planned."
            ),
            &[outsider_of(plan, member)],
        ));
        return;
    }
    bound(&evidence, "referrer", findings);
    findings.affected.extend(evidence.file_uses);
    findings
        .affected
        .extend(surface_outsiders(plan.walk.graph, &evidence.surface));
    if !evidence.net.is_clear() {
        findings
            .notes
            .push(note(&evidence.name, "referrer", &evidence.net));
    }
}

/// A callee or handler the walk absorbed because no graph edge from outside reaches it.
fn taken_in(member: NodeIndex, role: &str, evidence: Evidence, findings: &mut Findings) {
    let reason = if evidence.entry {
        Some(format!("`{}` is a program entry point", evidence.name))
    } else if let Some(implicit) = evidence.implicit {
        Some(implicit)
    } else if let Some(bound) = evidence.registers.filter(|_| role == "callee") {
        Some(format!(
            "{bound}; the framework may call it beyond the closure's own calls"
        ))
    } else if let Some(first) = evidence.surface.first() {
        Some(format!(
            "another module uses it under another name ({})",
            first.reason
        ))
    } else if let Some(first) = evidence.file_uses.first() {
        Some(format!(
            "module-level code or an anonymous callback uses it ({}:{})",
            first.file.as_deref().unwrap_or("?"),
            first.line.unwrap_or(0)
        ))
    } else if blocks(&evidence.net) {
        Some(format!(
            "the name occurs where the graph cannot see: {}",
            evidence.net.summary(&evidence.name)
        ))
    } else {
        None
    };
    if let Some(reason) = reason {
        findings.vetoes.insert(
            member,
            Keep {
                reason,
                evidence: Some(evidence.net.report()),
            },
        );
        return;
    }
    let comments = comments_only(&evidence.net);
    if !comments.text.is_empty() {
        findings.notes.push(note(&evidence.name, role, &comments));
    }
}

/// In `exclusive` mode, a symbol declared inside a deleted declaration — a method of a deleted
/// class, a nested function — that something outside still uses blocks the plan.
fn contained_in_use(plan: &Plan<'_>) -> Option<Value> {
    let mut outsiders = Vec::new();
    for member in &plan.closure.order {
        if plan.closure.roles.get(member).copied() != Some("contained") {
            continue;
        }
        let uses = super::classify(plan.walk, *member, &plan.closure.set);
        outsiders.extend(uses.blocking);
        outsiders.extend(file_uses(plan, *member));
    }
    (!outsiders.is_empty()).then(|| {
        super::blocked(
            plan.walk.graph,
            plan.scope,
            plan.label,
            "a symbol declared inside the deletion is still used outside it; exclusive mode \
             refuses so other contracts stay intact",
            &outsiders,
        )
    })
}

fn outsider_of(plan: &Plan<'_>, member: NodeIndex) -> Outsider {
    let span = plan
        .walk
        .graph
        .node_at(member)
        .and_then(|node| node.span.as_ref());
    Outsider {
        source: member,
        relation: "referrer".to_owned(),
        file: span.map(|span| span.file.clone()),
        line: span.map(|span| span.start.line),
    }
}
