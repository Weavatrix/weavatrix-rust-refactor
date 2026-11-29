//! Which occurrences are calls proven to reach the declaration, and why every other one is not.
//!
//! Every whole-word code occurrence of the name in every indexed file is examined (through
//! [`NameNet`]). An import or re-export specifier is not a call; one that renames the declaration
//! (`f as g`, `{ f: g } = require(..)`) gives it a second spelling, whose occurrences in that
//! file and the files importing it are listed. The graph's own call edges add the aliased calls
//! (`import { f as g }`) it linked. An occurrence is rewritten only on evidence:
//!
//! * **a free function** — a bare call with a graph edge on the callee, where no local binding
//!   (a parameter, a variable, a closure) of the spelled name may be what is called
//!   ([`scope`]), and the edge resolved through scope or an exact import binding, or the file
//!   imports exactly this name from the declaring module (`use m::f`, `{ f } = require(..)`, a
//!   glob of it). An edge that only matched "an import of the defining module" is how `join` from
//!   `node:path` and Python's built-in `format` were mistaken for project functions, so it proves
//!   nothing alone. `ns.f(...)` counts when `ns` resolves to a namespace import of the declaring
//!   module.
//! * **a method** — the graph's method edges are name matches, so the receiver is what proves
//!   the call: `this.m` / `self.m` inside a method of the owner, `Owner.m` / `Owner::m` where
//!   `Owner` resolves to its import or declaration, a fresh instance, or a variable whose binding
//!   in effect is `new Owner(...)`, `Owner(...)`, `Owner { .. }` or `: Owner`. A bare `m(...)`
//!   never reaches a method.
//!
//! Everything else — a call with no edge (macro arguments), a shadowed name, a receiver of
//! unknown or other type, `f.call`, `f.apply`, a function passed as a value, a same-named
//! declaration — is listed, never edited.

use super::imports::{self, ImportLine};
use super::params::{Declaration, Receiver as ReceiverParam};
use super::scope::{self, Bindings, Context, Function, Kind, Resolution, innermost};
use super::source::{Family, Source};
use crate::lexical::RepoOccurrence;
use crate::operations::name_net::{
    Explained, NameNet, Provenance, bare_name, doc_test_reference, is_doc_test,
};
use crate::operations::signature::List;
use blazingly_json::{Value, json};
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// A call proven to reach the declaration.
pub(super) struct Site {
    pub file: String,
    pub line: u32,
    pub list: List,
    /// The receiver rides in the call syntax (`x.m(a)`), not in the argument list.
    pub implicit_receiver: bool,
    pub evidence: Evidence,
    /// `CODE`, or `INTERPOLATION` for a call inside a template literal or an f-string.
    pub context: &'static str,
}

/// What proves a call reaches the declaration, which decides the provenance its edit carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Evidence {
    /// A graph edge the resolver bound through scope or an exact imported-name binding.
    GraphEdge,
    /// A graph edge that only matched the name through an import of the declaring module, and
    /// a parsed import of exactly this declaration that binds the name here.
    NameEdgeAndExactImport,
    /// `ns.name(...)`, where `ns` is parsed as a namespace import of the declaring module.
    NamespaceImport,
    /// A graph edge bound through an exact import alias (`import { f as g }`).
    AliasEdge,
    /// `this.m` / `self.m` inside a method of the owning type.
    ReceiverThis,
    /// `Self::m` inside the owning type.
    ReceiverSelfType,
    /// `Owner.m` / `Owner::m`, the owner resolved through its import or declaration.
    ReceiverOwner,
    /// A fresh instance of the owning type.
    ReceiverNewInstance,
    /// A variable whose binding in effect is typed as the owning type.
    ReceiverTypedVariable,
}

impl Evidence {
    /// The words a `callSites` entry reports.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::GraphEdge => "graph edge",
            Self::NameEdgeAndExactImport => {
                "graph edge and an exact import of the declaring module"
            }
            Self::NamespaceImport => "namespace import",
            Self::AliasEdge => "graph edge through an import alias",
            Self::ReceiverThis => "receiver is this/self inside the owning type",
            Self::ReceiverSelfType => "receiver is Self inside the owning type",
            Self::ReceiverOwner => "receiver names the owning type",
            Self::ReceiverNewInstance => "receiver is a new instance of the owning type",
            Self::ReceiverTypedVariable => "receiver variable is bound to the owning type",
        }
    }

    /// `RESOLVED` only when a graph edge's resolver bound this very call; every other proof is
    /// read from the syntax — an import, a namespace, a receiver — and is `EXTRACTED`. A graph
    /// method edge is a name match, so a method call is never `RESOLVED` here.
    pub(super) const fn provenance(self) -> Provenance {
        match self {
            Self::GraphEdge | Self::AliasEdge => Provenance::Resolved,
            Self::NameEdgeAndExactImport
            | Self::NamespaceImport
            | Self::ReceiverThis
            | Self::ReceiverSelfType
            | Self::ReceiverOwner
            | Self::ReceiverNewInstance
            | Self::ReceiverTypedVariable => Provenance::Extracted,
        }
    }
}

/// What discovery found.
pub(super) struct Discovery {
    pub sites: Vec<Site>,
    pub uncertain: Vec<Value>,
    /// Occurrences the language itself rules out: in Rust, `x.name(...)` never calls a free
    /// function and a bare `name(...)` never calls a method.
    pub other: usize,
    pub sources: BTreeMap<String, Source>,
}

/// Why an occurrence is not a proven call.
enum Refusal {
    /// The language rules out that it reaches this declaration.
    Other,
    /// It might; listed with a kind and a reason.
    Unproven(&'static str, String),
}

fn unproven(kind: &'static str, reason: impl Into<String>) -> Refusal {
    Refusal::Unproven(kind, reason.into())
}

/// One graph edge that names the declaration, in byte offsets of its file.
struct EdgeAt {
    start: usize,
    end: usize,
    strong: bool,
    alias: bool,
}

/// What an occurrence looks like at the token level.
enum Shape {
    Call(List),
    Indirect(String),
    Declaration,
    Value,
    Unparsed,
}

/// What sits before `.name` / `::name`.
enum Receiver {
    Bare,
    This,
    SelfType,
    /// An identifier; `chained` when it is itself a member or path segment (`a.b.name`).
    Name {
        token: usize,
        text: String,
        chained: bool,
        colons: bool,
    },
    /// `new T(...)`, `T { .. }`: an instance of T, named at code token `token`.
    Constructed {
        name: String,
        token: usize,
    },
    /// The result of calling `T(...)`: an instance of T only when T is the owner class.
    CallOf {
        name: String,
        token: usize,
    },
    Unknown,
}

/// A second spelling of the declaration, introduced by `as` (or a renaming `require`), or the
/// local name a file imports a default export under.
struct Alias {
    file: String,
    name: String,
    offset: usize,
    /// How the second spelling came about, for the reason its uses are listed with.
    origin: String,
}

fn uncertain(file: &str, line: u32, kind: &str, reason: &str) -> Value {
    json!({"file": file, "line": line, "kind": kind, "reason": reason})
}

/// `entry` with the context its occurrence sits in (`CODE`, `INTERPOLATION`, `STRING`), unless
/// it already names one.
fn in_context(mut entry: Value, context: &str) -> Value {
    if let Some(object) = entry.as_object_mut() {
        object.entry("context").or_insert(Value::from(context));
    }
    entry
}

/// Everything about the repository that proof needs, gathered once.
struct Facts<'a> {
    state: &'a RepositoryState,
    decl: &'a Declaration,
    edges: BTreeMap<String, Vec<EdgeAt>>,
    imports: BTreeMap<String, Vec<ImportLine>>,
    other_declarations: BTreeSet<(String, usize)>,
    owner_files: BTreeSet<String>,
    owner_unique: bool,
    owner_methods: BTreeSet<String>,
    /// Per file, every function's proven range, read on first need.
    functions: RefCell<BTreeMap<String, Rc<Vec<Function>>>>,
    /// Per file and name, every binding of the name, read on first need.
    bindings: RefCell<BTreeMap<(String, String), Rc<Bindings>>>,
    /// Whether the declaring `CommonJS` module exports the declaration under its own name.
    exports_itself: OnceCell<bool>,
    /// Whether the owner's file default-exports the owner.
    owner_default: OnceCell<bool>,
}

/// An incoming use edge with its position, before it is mapped to byte offsets.
struct RawEdge {
    file: String,
    start: (u32, u32),
    end: (u32, u32),
    detail: Option<String>,
}

/// Finds and proves call sites.
pub(super) fn discover(state: &RepositoryState, decl: &Declaration) -> Discovery {
    let imports = import_lines(state);
    let mut explained = Explained::new();
    explained.range(&decl.path, decl.ident.0, decl.list.close + 1);
    let mut net = NameNet::scan(state, &decl.name, &explained);
    net.promote_doc_tests(state);
    let raw_edges = raw_edges(state, decl);

    let mut paths = BTreeSet::new();
    paths.extend(net.unexplained.iter().map(|found| found.file.clone()));
    paths.extend(raw_edges.iter().map(|edge| edge.file.clone()));
    paths.insert(decl.path.clone());
    let sources = paths
        .into_iter()
        .filter_map(|path| Source::open(state.root(), &path).map(|source| (path, source)))
        .collect::<BTreeMap<_, _>>();
    let edges = edges_at(raw_edges, &sources);

    let facts = Facts::gather(state, decl, edges, imports, &sources);
    let mut found = Discovery {
        sites: Vec::new(),
        uncertain: Vec::new(),
        other: 0,
        sources: BTreeMap::new(),
    };
    let mut aliases = Vec::new();
    for occurrence in &net.unexplained {
        if is_doc_test(occurrence) {
            found
                .uncertain
                .push(doc_test_reference(occurrence, &decl.name));
            continue;
        }
        facts.examine(occurrence, &sources, &mut found, &mut aliases);
    }
    let handled = facts.aliases(&sources, &mut found);
    facts.default_imports(&mut found, &mut aliases);
    facts.follow(&aliases, &handled, &sources, &mut found);
    string_lookups(state, &net, &mut found);
    for file in &net.unreadable {
        found.uncertain.push(json!({
            "file": file,
            "kind": "UNREADABLE_FILE",
            "reason": "an indexed file could not be read, so a call in it cannot be ruled out",
        }));
    }
    found.sources = sources;
    found
}

/// The graph's use edges in byte offsets; an edge is strong when it resolved through scope or
/// an exact import binding.
fn edges_at(
    raw: Vec<RawEdge>,
    sources: &BTreeMap<String, Source>,
) -> BTreeMap<String, Vec<EdgeAt>> {
    let mut edges: BTreeMap<String, Vec<EdgeAt>> = BTreeMap::new();
    for RawEdge {
        file,
        start: (line, column),
        end: (end_line, end_column),
        detail,
    } in raw
    {
        let Some(source) = sources.get(&file) else {
            continue;
        };
        let (Some(start), end) = (
            source.offset(line, column),
            source.offset(end_line, end_column),
        ) else {
            continue;
        };
        let strong = Provenance::of_edge(detail.as_deref()) == Provenance::Resolved;
        let alias = detail.as_deref() == Some("resolved through an exact imported-name binding");
        edges.entry(file).or_default().push(EdgeAt {
            start,
            end: end.unwrap_or(start).max(start + 1),
            strong,
            alias,
        });
    }
    edges
}

/// String literals that hold exactly the name. A dynamic lookup — `getattr(x, "name")`,
/// `obj["name"](...)`, a dispatch table — calls the declaration without spelling a call, so its
/// arguments are never rewritten; it is listed. A string that merely mentions the word in a
/// sentence is not a lookup and is left out.
fn string_lookups(state: &RepositoryState, net: &NameNet, found: &mut Discovery) {
    let mut texts: BTreeMap<String, Option<String>> = BTreeMap::new();
    for occurrence in &net.text {
        if occurrence.occurrence.context != crate::lexical::Context::StringText {
            continue;
        }
        let text = texts
            .entry(occurrence.file.clone())
            .or_insert_with(|| crate::evidence::read_source(state.root(), &occurrence.file));
        let Some(bytes) = text.as_deref().map(str::as_bytes) else {
            continue;
        };
        let before = occurrence
            .occurrence
            .start
            .checked_sub(1)
            .and_then(|at| bytes.get(at))
            .copied();
        let after = bytes.get(occurrence.occurrence.end).copied();
        if matches!(before, Some(b'"' | b'\'' | b'`')) && before == after {
            found.uncertain.push(in_context(
                uncertain(
                    &occurrence.file,
                    occurrence.occurrence.line,
                    "NAME_IN_STRING",
                    "a string that holds exactly the name: a dynamic lookup (getattr, \
                     obj[\"name\"], a dispatch table) may call the declaration, and such a call \
                     is never rewritten",
                ),
                occurrence.occurrence.context.as_str(),
            ));
        }
    }
}

/// Every incoming use edge that carries a position.
fn raw_edges(state: &RepositoryState, decl: &Declaration) -> Vec<RawEdge> {
    state
        .graph()
        .incoming_at(decl.index)
        .filter(|edge| matches!(edge.kind, EdgeKind::Calls | EdgeKind::References))
        .filter_map(|edge| {
            let span = edge.provenance.span.as_ref()?;
            Some(RawEdge {
                file: span.file.replace('\\', "/"),
                start: (span.start.line, span.start.column),
                end: (span.end.line, span.end.column),
                detail: edge.provenance.detail.clone(),
            })
        })
        .collect()
}

/// Every import or re-export statement, by the file that holds it.
fn import_lines(state: &RepositoryState) -> BTreeMap<String, Vec<ImportLine>> {
    let graph = state.graph();
    let mut lines: BTreeMap<String, Vec<ImportLine>> = BTreeMap::new();
    for edge in graph.edges() {
        if !matches!(edge.kind, EdgeKind::Imports | EdgeKind::ReExports) {
            continue;
        }
        let Some(span) = edge.provenance.span.as_ref() else {
            continue;
        };
        let target = graph
            .node_index(edge.target.as_str())
            .and_then(|index| graph.node_at(index))
            .filter(|node| node.kind == NodeKind::File)
            .map(|node| node.label.replace('\\', "/"));
        lines
            .entry(span.file.replace('\\', "/"))
            .or_default()
            .push(ImportLine {
                first: span.start.line,
                last: span.end.line.max(span.start.line),
                target,
            });
    }
    lines
}

/// The byte offset of the identifier `label` the graph places at `line`:`column`.
fn declaring_offset(source: &Source, label: &str, line: u32, column: u32) -> Option<usize> {
    let from = source.offset(line, column)?;
    let next_line = source.offset(line + 1, 1).unwrap_or(source.text.len());
    let first = source.code.partition_point(|token| token.start < from);
    (first..source.code.len())
        .take_while(|index| source.code[*index].start < next_line)
        .find(|index| source.is_identifier(*index) && source.text_of(*index) == label)
        .map(|index| source.code[index].start)
}

impl<'a> Facts<'a> {
    fn gather(
        state: &'a RepositoryState,
        decl: &'a Declaration,
        edges: BTreeMap<String, Vec<EdgeAt>>,
        imports: BTreeMap<String, Vec<ImportLine>>,
        sources: &BTreeMap<String, Source>,
    ) -> Self {
        let graph = state.graph();
        let mut other_declarations = BTreeSet::new();
        for node in graph.nodes() {
            if node.kind == NodeKind::File
                || node.id.as_str() == decl.id
                || bare_name(&node.label) != decl.name
            {
                continue;
            }
            let Some(span) = node.span.as_ref() else {
                continue;
            };
            let file = span.file.replace('\\', "/");
            if let Some(source) = sources.get(&file)
                && let Some(at) =
                    declaring_offset(source, &decl.name, span.start.line, span.start.column)
            {
                other_declarations.insert((file, at));
            }
        }
        let mut owner_files = BTreeSet::new();
        let mut owner_methods = BTreeSet::new();
        let mut owner_unique = false;
        if let Some(owner) = decl.owner.as_ref() {
            for edge in graph.incoming_at(owner.index) {
                if matches!(edge.kind, EdgeKind::Calls | EdgeKind::References)
                    && let Some(span) = edge.provenance.span.as_ref()
                {
                    owner_files.insert(span.file.replace('\\', "/"));
                }
            }
            for edge in graph.outgoing_at(owner.index) {
                if edge.kind == EdgeKind::Method {
                    owner_methods.insert(edge.target.as_str().to_owned());
                }
            }
            owner_unique = graph
                .nodes()
                .iter()
                .filter(|node| node.kind != NodeKind::File && bare_name(&node.label) == owner.label)
                .take(2)
                .count()
                == 1;
        }
        Self {
            state,
            decl,
            edges,
            imports,
            other_declarations,
            owner_files,
            owner_unique,
            owner_methods,
            functions: RefCell::new(BTreeMap::new()),
            bindings: RefCell::new(BTreeMap::new()),
            exports_itself: OnceCell::new(),
            owner_default: OnceCell::new(),
        }
    }

    /// One unexplained occurrence: an import specifier (an alias is remembered), or a candidate
    /// call to prove or list.
    fn examine(
        &self,
        occurrence: &RepoOccurrence,
        sources: &BTreeMap<String, Source>,
        found: &mut Discovery,
        aliases: &mut Vec<Alias>,
    ) {
        let file = occurrence.file.as_str();
        let start = occurrence.occurrence.start;
        let line = occurrence.occurrence.line;
        let Some(source) = sources.get(file) else {
            found.uncertain.push(in_context(
                uncertain(
                    file,
                    line,
                    "UNSUPPORTED_FILE",
                    "the name occurs in code this engine does not rewrite (another language, or \
                     an unreadable file)",
                ),
                occurrence.occurrence.context.as_str(),
            ));
            return;
        };
        let in_code = occurrence.occurrence.context == crate::lexical::Context::Code;
        let context = occurrence.occurrence.context.as_str();
        if in_code
            && source.family == self.decl.family()
            && let Some(index) = source.at(start)
            && let Some(specifier) = imports::specifier(source, index)
        {
            if let Some(alias) = specifier.alias {
                let name = source.text_of(alias).to_owned();
                if specifier.exported {
                    found.uncertain.push(in_context(
                        uncertain(
                            file,
                            line,
                            "ALIASED_REFERENCE",
                            &format!(
                                "re-exported as `{name}`; a call through that name is listed \
                                 where it is found, never rewritten"
                            ),
                        ),
                        context,
                    ));
                }
                aliases.push(Alias {
                    file: file.to_owned(),
                    origin: format!("`{} as {name}`", self.decl.name),
                    name,
                    offset: source.code[alias].start,
                });
            }
            return;
        }
        match self.classify(source, start, in_code) {
            Ok(mut site) => {
                site.context = context;
                found.sites.push(site);
            }
            Err(Some(entry)) => found.uncertain.push(in_context(entry, context)),
            Err(None) => found.other += 1,
        }
    }

    /// Proves or lists one occurrence of the name: `Err(None)` when the language rules it out.
    fn classify(
        &self,
        source: &Source,
        start: usize,
        in_code: bool,
    ) -> Result<Site, Option<Value>> {
        let file = source.path.as_str();
        let line = source.line_of(start);
        if source.family != self.decl.family() {
            return Err(Some(uncertain(
                file,
                line,
                "UNSUPPORTED_FILE",
                "a call from another language is not rewritten",
            )));
        }
        if self.other_declarations.contains(&(file.to_owned(), start)) {
            return Err(Some(uncertain(
                file,
                line,
                "SAME_NAME_DECLARATION",
                "another declaration has this name; if it overrides or implements this one, its \
                 signature has to change too, and it was not changed",
            )));
        }
        let (shape, receiver) = if let Some(index) = source.at(start).filter(|_| in_code) {
            (shape_at(source, index, 0), receiver_at(source, index))
        } else {
            // Inside a template literal or an f-string: read the call from a fragment.
            let end = source
                .containing(start)
                .map_or(source.text.len(), |index| source.code[index].end)
                .min(start + 65_536);
            let shape = source
                .fragment(start, end)
                .filter(|fragment| fragment.text_of(0) == self.decl.name)
                .map_or(Shape::Unparsed, |fragment| shape_at(&fragment, 0, start));
            (shape, receiver_in_text(source, start))
        };
        let list = match shape {
            Shape::Call(list) => list,
            other => return Err(Some(not_a_call(file, line, other))),
        };
        let proven = if self.decl.is_method {
            self.prove_method(source, start, &receiver)
        } else {
            self.prove_free(source, start, &receiver)
        };
        match proven {
            Ok((implicit_receiver, evidence)) => Ok(Site {
                file: file.to_owned(),
                line,
                list,
                implicit_receiver,
                evidence,
                context: "CODE",
            }),
            Err(Refusal::Unproven(kind, reason)) => Err(Some(uncertain(file, line, kind, &reason))),
            Err(Refusal::Other) => Err(None),
        }
    }

    /// Every binding of `name` in the file, cached.
    fn bindings_of(&self, source: &Source, name: &str) -> Rc<Bindings> {
        let key = (source.path.clone(), name.to_owned());
        if let Some(found) = self.bindings.borrow().get(&key) {
            return Rc::clone(found);
        }
        let functions = self.functions_of(source);
        let mut own = Vec::new();
        if source.path == self.decl.path {
            own.push(self.decl.ident.0);
        }
        if let Some(owner) = self
            .decl
            .owner
            .as_ref()
            .filter(|owner| owner.file == source.path)
            && let Some(at) = declaring_offset(source, &owner.label, owner.line, owner.column)
        {
            own.push(at);
        }
        let lines = self
            .imports
            .get(&source.path)
            .map_or(&[][..], Vec::as_slice);
        let context = Context {
            source,
            functions: &functions,
            imports: lines,
            own: &own,
        };
        let found = Rc::new(scope::bindings(&context, name));
        self.bindings.borrow_mut().insert(key, Rc::clone(&found));
        found
    }

    /// A free function call: graph edge or namespace import.
    fn prove_free(
        &self,
        source: &Source,
        start: usize,
        receiver: &Receiver,
    ) -> Result<(bool, Evidence), Refusal> {
        // `x.name(...)` in Rust is method-call syntax, which never reaches a free function.
        if source.family == Family::Rust && source.text[..start].trim_end().ends_with('.') {
            return Err(Refusal::Other);
        }
        match receiver {
            Receiver::Bare => self
                .prove_bare(source, start, &self.decl.name)
                .map(|evidence| (false, evidence)),
            Receiver::Name {
                token,
                text,
                chained,
                colons,
            } => {
                if self.namespace_of_declaring_module(source, *token, text, *chained, *colons) {
                    Ok((false, Evidence::NamespaceImport))
                } else {
                    Err(unproven(
                        "UNPROVEN_CALL",
                        format!(
                            "a call on `{text}`, which is not proven to be the declaring module; \
                             the name matches only"
                        ),
                    ))
                }
            }
            _ => Err(unproven(
                "UNPROVEN_CALL",
                "a member call whose receiver is not the declaring module; the name matches only",
            )),
        }
    }

    /// The graph edge on the callee at `start`.
    fn edge_at(&self, source: &Source, start: usize) -> Option<&EdgeAt> {
        self.edges.get(source.path.as_str())?.iter().find(|edge| {
            edge.start <= start
                && start < edge.end
                && source.text[edge.start..start].chars().all(|character| {
                    character.is_alphanumeric()
                        || matches!(character, '_' | ':' | '.' | '$')
                        || character.is_whitespace()
                })
        })
    }

    /// A bare call spelled `spelled` (the declaration's name, or an import alias of it).
    fn prove_bare(
        &self,
        source: &Source,
        start: usize,
        spelled: &str,
    ) -> Result<Evidence, Refusal> {
        let Some(edge) = self.edge_at(source, start) else {
            return Err(unproven(
                "GRAPH_MISSED",
                "the graph records no call here (a macro argument, a conditional import, or a \
                 dynamic scope), so it is not proven to reach this declaration",
            ));
        };
        if let Some(refusal) = self.shadowed(source, start, spelled) {
            return Err(refusal);
        }
        if edge.strong {
            return Ok(Evidence::GraphEdge);
        }
        if self.imports_exactly(source, start, spelled) {
            return Ok(Evidence::NameEdgeAndExactImport);
        }
        Err(unproven(
            "NAME_ONLY_EDGE",
            "the graph matched this call by name through an import of the declaring module, not \
             through a binding of the name; it may be a built-in or another module's function",
        ))
    }

    /// A binding other than the declaration or an import that may be what `spelled` names here:
    /// a parameter, a variable, a closure or a pattern of the same name.
    fn shadowed(&self, source: &Source, start: usize, spelled: &str) -> Option<Refusal> {
        let bindings = self.bindings_of(source, spelled);
        let local = bindings
            .candidates(start)
            .any(|binding| !matches!(binding.kind, Kind::Declared | Kind::Import(_)));
        local.then(|| {
            unproven(
                "SHADOWED_NAME",
                format!(
                    "a local binding of `{spelled}` (a parameter, a variable, a closure or a \
                     pattern) may be what this calls; it is not proven to be the declaration"
                ),
            )
        })
    }

    /// Whether the binding of `spelled` at `start` imports exactly the declaration from its
    /// module, or (with no binding in the file) a glob imports the declaring module.
    fn imports_exactly(&self, source: &Source, start: usize, spelled: &str) -> bool {
        let bindings = self.bindings_of(source, spelled);
        match bindings.resolve(start) {
            Resolution::To(binding) => match &binding.kind {
                Kind::Import(imported) => {
                    imported.target.as_deref() == Some(self.decl.path.as_str())
                        && imported.name.as_deref() == Some(self.decl.name.as_str())
                        && (!imported.required || self.exports_itself())
                }
                _ => false,
            },
            Resolution::Free => self.glob_import(source),
            Resolution::Unknown => false,
        }
    }

    /// `use declaring::*;` or `from declaring import *` in the file. A Python glob skips names
    /// with a leading underscore and, when the module declares `__all__`, every name it does not
    /// list.
    fn glob_import(&self, source: &Source) -> bool {
        let name = self.decl.name.as_str();
        let exported = match source.family {
            Family::Script => false,
            Family::Rust => true,
            Family::Python => {
                let text = &self.decl.source.text;
                !name.starts_with('_')
                    && (!text.contains("__all__")
                        || text.contains(&format!("\"{name}\""))
                        || text.contains(&format!("'{name}'")))
            }
        };
        exported
            && self.imports.get(&source.path).is_some_and(|lines| {
                lines
                    .iter()
                    .filter(|line| line.target.as_deref() == Some(self.decl.path.as_str()))
                    .flat_map(|line| line.first..=line.last)
                    .filter_map(|number| line_text(source, number))
                    .any(|text| text.contains('*'))
            })
    }

    /// Whether the declaring `CommonJS` module exports the declaration under its own name.
    fn exports_itself(&self) -> bool {
        *self
            .exports_itself
            .get_or_init(|| exports_itself(&self.decl.source, &self.decl.name))
    }

    /// Whether `receiver.name(...)` calls through a namespace import of the declaring module.
    fn namespace_of_declaring_module(
        &self,
        source: &Source,
        token: usize,
        text: &str,
        chained: bool,
        colons: bool,
    ) -> bool {
        if source.family == Family::Rust {
            return colons && self.rust_namespace(source, token, text, chained);
        }
        if colons {
            return false;
        }
        if chained {
            return source.family == Family::Python && self.python_dotted_namespace(source, token);
        }
        let at = source.code[token].start;
        let bindings = self.bindings_of(source, text);
        let Resolution::To(binding) = bindings.resolve(at) else {
            return false;
        };
        let Kind::Import(imported) = &binding.kind else {
            return false;
        };
        let declaring = self.decl.path.as_str();
        match (imported.name.as_deref(), source.family) {
            (None, Family::Python) => {
                let renamed = source
                    .at(binding.at)
                    .is_some_and(|index| index > 0 && source.is(index - 1, "as"));
                let module = imported.module.as_deref().unwrap_or_default();
                (renamed || module == text)
                    && (imported.target.as_deref() == Some(declaring)
                        || python_module_is(&source.path, module, declaring))
            }
            (None, _) => {
                imported.target.as_deref() == Some(declaring)
                    && (!imported.required || self.exports_itself())
            }
            (Some(name), Family::Python) => imported.module.as_deref().is_some_and(|module| {
                imports::python_module_files(&source.path, module, name)
                    .iter()
                    .any(|file| file == declaring)
            }),
            (Some(_), _) => false,
        }
    }

    /// Python `import pkg.mod` and `pkg.mod.name(...)`: the dotted receiver is exactly the
    /// imported module, and that module is the declaring file.
    fn python_dotted_namespace(&self, source: &Source, token: usize) -> bool {
        let mut root = token;
        while root >= 2 && source.is(root - 1, ".") && source.is_identifier(root - 2) {
            root -= 2;
        }
        if root > 0 && matches!(source.text_of(root - 1), "." | "?.") {
            return false;
        }
        let dotted = (root..=token)
            .map(|at| source.text_of(at))
            .collect::<String>();
        let at = source.code[root].start;
        let bindings = self.bindings_of(source, source.text_of(root));
        let Resolution::To(binding) = bindings.resolve(at) else {
            return false;
        };
        let Kind::Import(imported) = &binding.kind else {
            return false;
        };
        imported.name.is_none()
            && imported.module.as_deref() == Some(dotted.as_str())
            && (imported.target.as_deref() == Some(self.decl.path.as_str())
                || python_module_is(&source.path, &dotted, &self.decl.path))
    }

    /// `self::name` / `super::name` from the declaring file, `crate::a::b::name`, or `b::name`
    /// with `use crate::a::b`.
    fn rust_namespace(&self, source: &Source, token: usize, text: &str, chained: bool) -> bool {
        let file = source.path.as_str();
        let declaring = self.decl.path.as_str();
        // `self::name` / `super::name` from the declaring file (a `mod tests` inside it),
        // unless an inline module of that file declares the name again and may be meant.
        if !chained && matches!(text, "self" | "super") {
            return file == declaring
                && !self
                    .other_declarations
                    .iter()
                    .any(|(other, _)| other == file);
        }
        if chained && rust_path(source, token).as_deref() == Some(module_path(declaring).as_str()) {
            return true;
        }
        !chained
            && self.imports.get(file).is_some_and(|lines| {
                lines
                    .iter()
                    .filter(|line| line.target.as_deref() == Some(declaring))
                    .flat_map(|line| line.first..=line.last)
                    .filter_map(|number| line_text(source, number))
                    .any(|line| contains_word(line, text))
            })
    }

    /// A method call: the receiver must be proven to be an instance (or the type) of the owner.
    fn prove_method(
        &self,
        source: &Source,
        start: usize,
        receiver: &Receiver,
    ) -> Result<(bool, Evidence), Refusal> {
        let Some(owner) = self.decl.owner.as_ref() else {
            return Err(unproven(
                "RECEIVER_UNPROVEN",
                "the method's owning type is not in the graph, so no receiver can be proven",
            ));
        };
        let visible = self.owner_visible(source);
        let instance = |evidence| Ok((true, evidence));
        let static_form = |evidence| Ok((self.decl.receiver == ReceiverParam::Class, evidence));
        let unproven_receiver = |text: &str| {
            Err(unproven(
                "RECEIVER_UNPROVEN",
                format!("`{text}` here is not proven to be the owning type"),
            ))
        };
        match receiver {
            // A Rust path call `name(...)` never reaches a method.
            Receiver::Bare if source.family == Family::Rust => Err(Refusal::Other),
            Receiver::Bare => Err(unproven(
                "UNPROVEN_CALL",
                "a method is never called without a receiver; this bare call matches the name only",
            )),
            Receiver::This if self.inside_owner_method(source, start, true) => {
                instance(Evidence::ReceiverThis)
            }
            Receiver::SelfType if self.inside_owner_method(source, start, false) => {
                static_form(Evidence::ReceiverSelfType)
            }
            Receiver::This | Receiver::SelfType => unproven_receiver("this/self/Self"),
            Receiver::Name {
                token,
                text,
                chained,
                colons,
            } if *text == owner.label => {
                let named = if source.family == Family::Rust {
                    // `a::b::Owner::m` names the owner only through the owner's own module.
                    !chained
                        || rust_path(source, *token).is_some_and(|path| {
                            path == format!("{}::{}", module_path(&owner.file), owner.label)
                        })
                } else {
                    !chained && !colons && self.names_owner(source, *token)
                };
                if visible && named {
                    static_form(Evidence::ReceiverOwner)
                } else {
                    unproven_receiver(text)
                }
            }
            Receiver::Name {
                token,
                text,
                chained: false,
                colons: false,
            } => self.prove_variable(source, *token, text, visible),
            Receiver::Constructed { name, token } | Receiver::CallOf { name, token }
                if *name == owner.label =>
            {
                if visible && self.names_owner(source, *token) {
                    instance(Evidence::ReceiverNewInstance)
                } else {
                    unproven_receiver(name)
                }
            }
            Receiver::Constructed { name, .. } => Err(unproven(
                "OTHER_RECEIVER",
                format!("the receiver is a `{name}`, not a `{}`", owner.label),
            )),
            _ => Err(unproven(
                "RECEIVER_UNPROVEN",
                "the receiver's type is not proven; the name matches only",
            )),
        }
    }

    /// Whether this file can see the owning type at all: it declares it, the graph links it, or
    /// it imports the owner's file and no other type has the owner's name.
    fn owner_visible(&self, source: &Source) -> bool {
        let Some(owner) = self.decl.owner.as_ref() else {
            return false;
        };
        let file = source.path.as_str();
        file == owner.file
            || self.owner_files.contains(file)
            || (self.owner_unique && self.imports_file(file, &owner.file))
    }

    /// `variable.method(...)`: the binding of the variable in effect here must be typed as the
    /// owner.
    fn prove_variable(
        &self,
        source: &Source,
        token: usize,
        text: &str,
        visible: bool,
    ) -> Result<(bool, Evidence), Refusal> {
        let owner_label = self
            .decl
            .owner
            .as_ref()
            .map_or("", |owner| owner.label.as_str());
        let bindings = self.bindings_of(source, text);
        if let Resolution::To(binding) = bindings.resolve(source.code[token].start)
            && let Kind::Typed { ty, token: named } = &binding.kind
        {
            if ty != owner_label {
                return Err(unproven(
                    "OTHER_RECEIVER",
                    format!("`{text}` is bound to `{ty}`, not to `{owner_label}`"),
                ));
            }
            if visible && self.names_owner(source, *named) {
                return Ok((true, Evidence::ReceiverTypedVariable));
            }
        }
        Err(unproven(
            "RECEIVER_UNPROVEN",
            format!(
                "the type of `{text}` here is not proven: no single binding of it in effect is \
                 typed as `{owner_label}`"
            ),
        ))
    }

    /// Whether the type name at code token `token` resolves to the owner: its declaration in
    /// the owner's file, or an import of it from there. In Rust a type path is not shadowed by a
    /// local, and [`Self::owner_visible`] decides.
    fn names_owner(&self, source: &Source, token: usize) -> bool {
        let Some(owner) = self.decl.owner.as_ref() else {
            return false;
        };
        if source.family == Family::Rust {
            return true;
        }
        let bindings = self.bindings_of(source, source.text_of(token));
        let Resolution::To(binding) = bindings.resolve(source.code[token].start) else {
            return false;
        };
        match &binding.kind {
            Kind::Declared => source.path == owner.file,
            Kind::Import(imported) => {
                imported.target.as_deref() == Some(owner.file.as_str())
                    && (imported.name.as_deref() == Some(owner.label.as_str())
                        || (imported.name.as_deref() == Some("default")
                            && source.text_of(token) == owner.label
                            && self.owner_is_default_export()))
            }
            _ => false,
        }
    }

    /// Whether the owner's file default-exports the owner (`export default class Owner`,
    /// `export default Owner`).
    fn owner_is_default_export(&self) -> bool {
        *self.owner_default.get_or_init(|| {
            let Some(owner) = self.decl.owner.as_ref() else {
                return false;
            };
            let Some(source) = Source::open(self.state.root(), &owner.file) else {
                return false;
            };
            (0..source.code.len()).any(|at| {
                source.is(at, "export")
                    && source.is(at + 1, "default")
                    && ((source.is(at + 2, "class") && source.is(at + 3, &owner.label))
                        || (source.is(at + 2, &owner.label) && source.ends_statement(at + 3)))
            })
        })
    }

    /// Every function in the file by its proven range, cached.
    fn functions_of(&self, source: &Source) -> Rc<Vec<Function>> {
        Rc::clone(
            self.functions
                .borrow_mut()
                .entry(source.path.clone())
                .or_insert_with(|| Rc::new(functions_in(self.state, source))),
        )
    }

    fn imports_file(&self, file: &str, target: &str) -> bool {
        self.imports.get(file).is_some_and(|lines| {
            lines
                .iter()
                .any(|line| line.target.as_deref() == Some(target))
        })
    }

    /// Whether `start` lies in a method of the owner (the innermost function around it). For
    /// JavaScript, a `function` keyword in between rebinds `this`, so that is not proven.
    fn inside_owner_method(&self, source: &Source, start: usize, this_binding: bool) -> bool {
        let functions = self.functions_of(source);
        let Some(function) = innermost(&functions, start) else {
            return false;
        };
        if !self.owner_methods.contains(&function.id) {
            return false;
        }
        if this_binding && source.family == Family::Script {
            let first = source
                .code
                .partition_point(|token| token.start <= function.start);
            let last = source.code.partition_point(|token| token.start < start);
            if (first..last).any(|index| source.is(index, "function")) {
                return false;
            }
        }
        true
    }

    /// A default export's importers: each binds it under a name of its own choosing
    /// (`import calc from './core.js'`, `const calc = require('./core')`), which a scan for the
    /// declaration's own name never sees. The declaration is listed as `DEFAULT_EXPORT`, since
    /// an import the graph did not link (`import()`, a re-export of `default`) may call it too,
    /// and every local name a linked import gives it is followed like an alias.
    fn default_imports(&self, found: &mut Discovery, aliases: &mut Vec<Alias>) {
        let decl = self.decl;
        if decl.family() != Family::Script
            || !default_exported(&decl.source, &decl.path, &decl.name)
        {
            return;
        }
        found.uncertain.push(json!({
            "file": decl.path,
            "line": decl.line,
            "context": "CODE",
            "kind": "DEFAULT_EXPORT",
            "reason": format!(
                "`{}` is its module's default export: an importer calls it under a name of its \
                 own choosing, which a search for `{}` does not find; calls through those names \
                 are listed where an import is linked, and none is rewritten",
                decl.name, decl.name
            ),
        }));
        for (file, lines) in &self.imports {
            let Some(source) = Source::open(self.state.root(), file) else {
                continue;
            };
            for line in lines
                .iter()
                .filter(|line| line.target.as_deref() == Some(decl.path.as_str()))
            {
                // An import under the declaration's own name is examined with every other
                // occurrence of that name.
                for (name, offset) in default_bindings(&source, line.first, line.last)
                    .into_iter()
                    .filter(|(name, _)| *name != decl.name)
                {
                    aliases.push(Alias {
                        file: file.clone(),
                        origin: format!("the default export `{}` imported as `{name}`", decl.name),
                        name,
                        offset,
                    });
                }
            }
        }
    }

    /// Calls through the graph's edges that do not spell the name: `import { f as g }`. Returns
    /// the positions it handled.
    fn aliases(
        &self,
        sources: &BTreeMap<String, Source>,
        found: &mut Discovery,
    ) -> BTreeSet<(String, usize)> {
        let mut handled = BTreeSet::new();
        for (file, edges) in &self.edges {
            let Some(source) = sources.get(file) else {
                continue;
            };
            for edge in edges {
                let Some(index) = source.at(edge.start) else {
                    continue;
                };
                // An edge whose span starts at the receiver (`self.name(...)`) names the
                // declaration's own spelling further on: the net examines it, it is no alias.
                if !source.is_identifier(index) || reaches_name(source, index, &self.decl.name) {
                    continue;
                }
                handled.insert((file.clone(), edge.start));
                let line = source.line_of(edge.start);
                if self.decl.is_method || !edge.alias || source.family != self.decl.family() {
                    found.uncertain.push(in_context(
                        uncertain(
                            file,
                            line,
                            "ALIASED_REFERENCE",
                            "the graph links this differently named reference to the \
                             declaration, but not through an exact import binding",
                        ),
                        "CODE",
                    ));
                    continue;
                }
                self.alias_call(source, index, edge, found);
            }
        }
        handled
    }

    /// One call through an exact import alias.
    fn alias_call(&self, source: &Source, index: usize, edge: &EdgeAt, found: &mut Discovery) {
        let file = source.path.as_str();
        let line = source.line_of(edge.start);
        let entry = match shape_at(source, index, 0) {
            Shape::Call(list) if matches!(receiver_at(source, index), Receiver::Bare) => {
                if let Some(Refusal::Unproven(kind, reason)) =
                    self.shadowed(source, edge.start, source.text_of(index))
                {
                    uncertain(file, line, kind, &reason)
                } else {
                    found.sites.push(Site {
                        file: file.to_owned(),
                        line,
                        list,
                        implicit_receiver: false,
                        evidence: Evidence::AliasEdge,
                        context: "CODE",
                    });
                    return;
                }
            }
            Shape::Call(_) | Shape::Unparsed => uncertain(
                file,
                line,
                "ALIASED_CALL",
                "an aliased call whose arguments could not be read",
            ),
            _ => uncertain(
                file,
                line,
                "VALUE_USE",
                "an import alias used as a value; calls made through it are not rewritten",
            ),
        };
        found.uncertain.push(in_context(entry, "CODE"));
    }

    /// Every occurrence of an alias the graph did not link, in its file and the files that
    /// import that file: listed, never rewritten.
    fn follow(
        &self,
        aliases: &[Alias],
        handled: &BTreeSet<(String, usize)>,
        sources: &BTreeMap<String, Source>,
        found: &mut Discovery,
    ) {
        for alias in aliases {
            let mut files = BTreeSet::from([alias.file.clone()]);
            files.extend(
                self.imports
                    .iter()
                    .filter(|(_, lines)| {
                        lines
                            .iter()
                            .any(|line| line.target.as_deref() == Some(alias.file.as_str()))
                    })
                    .map(|(file, _)| file.clone()),
            );
            for file in files {
                let opened;
                let source = if let Some(source) = sources.get(&file) {
                    source
                } else if let Some(source) = Source::open(self.state.root(), &file) {
                    opened = source;
                    &opened
                } else {
                    continue;
                };
                if source.family != self.decl.family() {
                    continue;
                }
                Self::follow_in(alias, source, handled, found);
            }
        }
    }

    fn follow_in(
        alias: &Alias,
        source: &Source,
        handled: &BTreeSet<(String, usize)>,
        found: &mut Discovery,
    ) {
        let file = source.path.as_str();
        for occurrence in crate::lexical::occurrences(file, &source.text, &alias.name) {
            let start = occurrence.start;
            if !occurrence.context.is_code()
                || (file == alias.file && start == alias.offset)
                || handled.contains(&(file.to_owned(), start))
            {
                continue;
            }
            // The alias imported again under the same name is not a call.
            if let Some(index) = source.at(start)
                && imports::specifier(source, index).is_some_and(|found| found.alias.is_none())
            {
                continue;
            }
            found.uncertain.push(in_context(
                uncertain(
                    file,
                    occurrence.line,
                    "ALIAS_REFERENCE",
                    &format!(
                        "`{}` is another name for the declaration ({}); a call through it is \
                         listed, never rewritten",
                        alias.name, alias.origin
                    ),
                ),
                occurrence.context.as_str(),
            ));
        }
    }
}

/// Whether a `CommonJS` module exports `name` as itself (`module.exports = { name }`,
/// `exports.name = name`, `module.exports.name = name`) and binds that export to nothing else.
fn exports_itself(source: &Source, name: &str) -> bool {
    let mut exported = false;
    for at in 0..source.code.len() {
        let member = at > 0 && source.is(at - 1, ".");
        if !source.is(at, "exports") || (member && !source.is(at.wrapping_sub(2), "module")) {
            continue;
        }
        if source.is(at + 1, "=") && source.is(at + 2, "{") {
            let Some(close) = source.closing(at + 2) else {
                return false;
            };
            for item in at + 3..close {
                if source.enclosing(item) != Some(at + 2) || !source.is(item, name) {
                    continue;
                }
                if !matches!(source.text_of(item - 1), "{" | ",") {
                    continue;
                }
                if !matches!(source.text_of(item + 1), "," | "}") {
                    return false;
                }
                exported = true;
            }
        } else if source.is(at + 1, ".") && source.is(at + 2, name) && source.is(at + 3, "=") {
            if !(source.is(at + 4, name) && source.ends_statement(at + 5)) {
                return false;
            }
            exported = true;
        }
    }
    exported
}

/// Whether a JavaScript or TypeScript module exports `name` as its default: `export default
/// function name`, `export default name`, `export { name as default }`, or `CommonJS`
/// `module.exports = name`.
fn default_exported(source: &Source, path: &str, name: &str) -> bool {
    if crate::operations::rename_scripts::default_export(path, &source.text, name) {
        return true;
    }
    (0..source.code.len()).any(|at| {
        source.is(at, "module")
            && source.is(at + 1, ".")
            && source.is(at + 2, "exports")
            && source.is(at + 3, "=")
            && source.is(at + 4, name)
            && source.ends_statement(at + 5)
    })
}

/// The local names import statements on lines `first..=last` give a module's default export,
/// with their offsets: `import calc from`, `import calc, { other } from`, `import type calc
/// from`, and `const calc = require(...)`.
fn default_bindings(source: &Source, first: u32, last: u32) -> Vec<(String, usize)> {
    let Some(from) = source.offset(first, 1) else {
        return Vec::new();
    };
    let to = source.offset(last + 1, 1).unwrap_or(source.text.len());
    let begin = source.code.partition_point(|token| token.start < from);
    let mut found = Vec::new();
    for at in (begin..source.code.len()).take_while(|at| source.code[*at].start < to) {
        let local = if source.is(at, "import") {
            let name = if source.is(at + 1, "type") && source.is_identifier(at + 2) {
                at + 2
            } else {
                at + 1
            };
            (source.is_identifier(name)
                && (source.is(name + 1, "from") || source.is(name + 1, ",")))
            .then_some(name)
        } else if source.is(at, "require")
            && source.is(at + 1, "(")
            && at >= 3
            && source.is(at - 1, "=")
            && source.is_identifier(at - 2)
            && matches!(source.text_of(at - 3), "const" | "let" | "var")
        {
            Some(at - 2)
        } else {
            None
        };
        if let Some(local) = local {
            found.push((source.text_of(local).to_owned(), source.code[local].start));
        }
    }
    found
}

/// Whether the member chain starting at code token `index` (`self.a.name`, `x::name`) reaches
/// an identifier spelled `name`, the token itself included.
fn reaches_name(source: &Source, index: usize, name: &str) -> bool {
    let mut at = index;
    loop {
        if source.text_of(at) == name {
            return true;
        }
        if matches!(source.text_of(at + 1), "." | "?." | "::") && source.is_identifier(at + 2) {
            at += 2;
        } else {
            return false;
        }
    }
}

/// Whether the Python module `module` (dotted, maybe relative) imported from `importing` is the
/// file `declaring`.
fn python_module_is(importing: &str, module: &str, declaring: &str) -> bool {
    let (parent, last) = module.rsplit_once('.').unwrap_or(("", module));
    let parent = if parent.is_empty() && module.starts_with('.') {
        "."
    } else {
        parent
    };
    imports::python_module_files(importing, parent, last)
        .iter()
        .any(|file| file == declaring)
}

/// The uncertain entry for an occurrence that is not a call.
fn not_a_call(file: &str, line: u32, shape: Shape) -> Value {
    match shape {
        Shape::Declaration => uncertain(
            file,
            line,
            "SAME_NAME_DECLARATION",
            "another declaration has this name; it was not changed",
        ),
        Shape::Indirect(how) => uncertain(
            file,
            line,
            "INDIRECT_CALL",
            &format!(
                "called through .{how}(...), whose arguments are shifted by the receiver and \
                 cannot be rewritten by position"
            ),
        ),
        Shape::Value => uncertain(
            file,
            line,
            "VALUE_USE",
            "used as a value (a callback, an assignment, an export or a property read); calls \
             made through that value are not rewritten",
        ),
        Shape::Call(_) | Shape::Unparsed => uncertain(
            file,
            line,
            "CALL_UNPARSED",
            "the argument list could not be read",
        ),
    }
}

/// Every function and method declared in the file, by its proven byte range.
fn functions_in(state: &RepositoryState, source: &Source) -> Vec<Function> {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
        .filter_map(|node| {
            let span = node.span.as_ref()?;
            if span.file.replace('\\', "/") != source.path {
                return None;
            }
            let range = crate::declaration::locate(
                &source.text,
                &source.path,
                bare_name(&node.label),
                span.start.line,
            )
            .filter(|range| range.end_proven)?;
            Some(Function {
                start: range.start,
                end: range.end,
                id: node.id.as_str().to_owned(),
            })
        })
        .collect()
}

/// The text of a 1-based line.
fn line_text(source: &Source, line: u32) -> Option<&str> {
    let start = source.offset(line, 1)?;
    let end = source.offset(line + 1, 1).unwrap_or(source.text.len());
    source.text.get(start..end)
}

fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(|character| {
            character.is_alphanumeric() || character == '_' || character == '$'
        }) && !after.is_some_and(|character| {
            character.is_alphanumeric() || character == '_' || character == '$'
        })
    })
}

/// The Rust module path a file declares: `src/a/b.rs` is `crate::a::b`.
fn module_path(path: &str) -> String {
    let trimmed = path
        .strip_prefix("src/")
        .unwrap_or(path)
        .trim_end_matches(".rs");
    let mut segments = vec!["crate".to_owned()];
    for segment in trimmed.split('/') {
        if !matches!(segment, "lib" | "main" | "mod") {
            segments.push(segment.to_owned());
        }
    }
    segments.join("::")
}

/// The full `a::b::c` path ending at token `last`.
fn rust_path(source: &Source, last: usize) -> Option<String> {
    let mut segments = vec![source.text_of(last).to_owned()];
    let mut at = last;
    while at >= 2 && source.is(at - 1, "::") && source.is_identifier(at - 2) {
        segments.push(source.text_of(at - 2).to_owned());
        at -= 2;
    }
    segments.reverse();
    (segments.len() > 1).then(|| segments.join("::"))
}

/// The shape of the occurrence at code token `index` of `source`, with offsets moved by `base`.
fn shape_at(source: &Source, index: usize, base: usize) -> Shape {
    let previous = index.checked_sub(1).map_or("", |at| source.text_of(at));
    if matches!(
        previous,
        "def" | "fn" | "function" | "class" | "struct" | "enum" | "trait"
    ) {
        return Shape::Declaration;
    }
    if source.opens_call(index) {
        let Some(list) = source.list_after(index) else {
            return Shape::Unparsed;
        };
        // `name(...) {` in a class body is a method declaration, not a call.
        let close = source
            .code
            .partition_point(|token| token.start < list.close);
        if source.family == Family::Script
            && source.is(close + 1, "{")
            && !matches!(previous, "." | "?." | "new" | "=" | "(" | "," | "return")
        {
            return Shape::Declaration;
        }
        return Shape::Call(Source::shifted(list, base));
    }
    if source.is(index + 1, ".")
        && let how @ ("call" | "apply" | "bind") = source.text_of(index + 2)
    {
        return Shape::Indirect(how.to_owned());
    }
    Shape::Value
}

/// What precedes the name at code token `index`.
fn receiver_at(source: &Source, index: usize) -> Receiver {
    let Some(previous) = index.checked_sub(1) else {
        return Receiver::Bare;
    };
    match source.text_of(previous) {
        "." | "?." => member(source, previous, false),
        "::" => {
            if previous == 0 || source.is(previous - 1, ">") {
                Receiver::Unknown
            } else {
                member(source, previous, true)
            }
        }
        "->" | "new" => Receiver::Unknown,
        _ => Receiver::Bare,
    }
}

/// The receiver before the separator at `separator`.
fn member(source: &Source, separator: usize, colons: bool) -> Receiver {
    let mut at = separator.checked_sub(1);
    // `a?.b` may be two tokens.
    if !colons && source.is(separator, ".") && at.is_some_and(|before| source.is(before, "?")) {
        at = at.and_then(|before| before.checked_sub(1));
    }
    let Some(at) = at else {
        return Receiver::Unknown;
    };
    let text = source.text_of(at);
    if source.is_identifier(at) {
        let chained = at
            .checked_sub(1)
            .is_some_and(|before| matches!(source.text_of(before), "." | "?." | "::"));
        let this = match source.family {
            Family::Script => text == "this",
            Family::Python => matches!(text, "self" | "cls"),
            Family::Rust => text == "self",
        };
        if !chained && !colons && this {
            return Receiver::This;
        }
        if !chained && colons && text == "Self" {
            return Receiver::SelfType;
        }
        return Receiver::Name {
            token: at,
            text: text.to_owned(),
            chained,
            colons,
        };
    }
    match text {
        ")" if !colons => constructed(source, at),
        "}" if !colons && source.family == Family::Rust => {
            let Some(open) = source.opening(at) else {
                return Receiver::Unknown;
            };
            match open.checked_sub(1) {
                Some(name) if source.is_identifier(name) => Receiver::Constructed {
                    name: source.text_of(name).to_owned(),
                    token: name,
                },
                _ => Receiver::Unknown,
            }
        }
        _ => Receiver::Unknown,
    }
}

/// The receiver `...(...)`: `new T(...)`, `T::new(...)`, or a call of `T`.
fn constructed(source: &Source, close: usize) -> Receiver {
    let Some(open) = source.opening(close) else {
        return Receiver::Unknown;
    };
    let Some(callee) = open.checked_sub(1).filter(|at| source.is_identifier(*at)) else {
        return Receiver::Unknown;
    };
    let name = source.text_of(callee).to_owned();
    let before = callee.checked_sub(1).map_or("", |at| source.text_of(at));
    match source.family {
        Family::Script if before == "new" => Receiver::Constructed {
            name,
            token: callee,
        },
        Family::Rust
            if before == "::"
                && matches!(name.as_str(), "new" | "default")
                && callee >= 2
                && source.is_identifier(callee - 2) =>
        {
            Receiver::CallOf {
                name: source.text_of(callee - 2).to_owned(),
                token: callee - 2,
            }
        }
        Family::Python | Family::Rust if !matches!(before, "." | "::" | "?.") => Receiver::CallOf {
            name,
            token: callee,
        },
        _ => Receiver::Unknown,
    }
}

/// The receiver of an occurrence inside a literal (a template or f-string), read off the text:
/// a bare call, or a member call whose receiver is not proven.
fn receiver_in_text(source: &Source, start: usize) -> Receiver {
    let before = source.text[..start].trim_end();
    if before.ends_with('.') || before.ends_with("::") {
        Receiver::Unknown
    } else {
        Receiver::Bare
    }
}
