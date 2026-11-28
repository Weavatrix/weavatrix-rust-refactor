//! Which occurrences are calls proven to reach the declaration, and why every other one is not.
//!
//! Every whole-word code occurrence of the name in every indexed file is examined (through
//! [`NameNet`]); the graph's own call edges add the aliased calls (`import { f as g }`) that do
//! not spell the name. An occurrence is rewritten only on evidence:
//!
//! * **a free function** — a bare call with a graph edge on the callee that the graph resolved
//!   through scope or an exact import binding. A weaker edge (matched through "an import of the
//!   defining module") counts only outside JavaScript and only when no import line binds the name
//!   to some other module, because that resolution is exactly how `join` from `node:path` was
//!   mistaken for a project method. `ns.f(...)` counts when `ns` is a namespace import of the
//!   declaring module.
//! * **a method** — the graph's method edges are name matches, so the receiver is what proves
//!   the call: `this.m` / `self.m` inside a method of the owner, `Owner.m` / `Owner::m`,
//!   `new Owner().m`, or a variable bound exactly once in the file to `new Owner(...)`,
//!   `Owner(...)`, `Owner { .. }` or annotated `: Owner`. A bare `m(...)` never reaches a method.
//!
//! Everything else — a call with no edge (macro arguments), a receiver of unknown or other
//! type, `f.call`, `f.apply`, a function passed as a value, a same-named declaration — is
//! listed, never edited.

use super::params::{Declaration, Receiver as ReceiverParam};
use super::source::{Family, Source};
use crate::operations::name_net::{Explained, NameNet, bare_name};
use crate::operations::signature::List;
use blazingly_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// A call proven to reach the declaration.
pub(super) struct Site {
    pub file: String,
    pub line: u32,
    pub list: List,
    /// The receiver rides in the call syntax (`x.m(a)`), not in the argument list.
    pub implicit_receiver: bool,
    pub evidence: &'static str,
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

/// One import statement, by its lines, and the file it imports when that is a repository file.
struct ImportLine {
    first: u32,
    last: u32,
    target: Option<String>,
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
    /// `new T(...)`, `T { .. }`, `T::new(...)`: an instance of T.
    Constructed(String),
    /// The result of calling `T(...)`: an instance of T only when T is the owner class.
    CallOf(String),
    Unknown,
}

/// The type a variable is bound to.
enum Bound {
    To(String),
    Unknown,
}

fn uncertain(file: &str, line: u32, kind: &str, reason: &str) -> Value {
    json!({"file": file, "line": line, "kind": kind, "reason": reason})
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
    functions: RefCell<BTreeMap<String, Vec<Function>>>,
}

/// A function or method declared in a file, by its proven byte range.
#[derive(Clone)]
struct Function {
    start: usize,
    end: usize,
    id: String,
}

/// An incoming use edge with its position, before it is mapped to byte offsets.
struct RawEdge {
    file: String,
    start: (u32, u32),
    end: (u32, u32),
    detail: Option<String>,
}

/// What a binding says about a variable's type.
enum Binds {
    Typed(String),
    Untyped,
}

/// Finds and proves call sites.
pub(super) fn discover(state: &RepositoryState, decl: &Declaration) -> Discovery {
    let imports = import_lines(state);
    let mut explained = Explained::new();
    explained.range(&decl.path, decl.ident.0, decl.list.close + 1);
    for (file, lines) in &imports {
        for line in lines {
            for number in line.first..=line.last {
                explained.line(file, number);
            }
        }
    }
    let net = NameNet::scan(state, &decl.name, &explained);
    let raw_edges = raw_edges(state, decl);

    let mut paths = BTreeSet::new();
    paths.extend(net.unexplained.iter().map(|found| found.file.clone()));
    paths.extend(raw_edges.iter().map(|edge| edge.file.clone()));
    paths.insert(decl.path.clone());
    let sources = paths
        .into_iter()
        .filter_map(|path| Source::open(state.root(), &path).map(|source| (path, source)))
        .collect::<BTreeMap<_, _>>();

    let mut edges: BTreeMap<String, Vec<EdgeAt>> = BTreeMap::new();
    for RawEdge {
        file,
        start: (line, column),
        end: (end_line, end_column),
        detail,
    } in raw_edges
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
        let strong = matches!(
            detail.as_deref(),
            Some(
                "resolved in the referencing file's own scope"
                    | "resolved through an exact imported-name binding"
                    | "resolved as a method on the implementing type"
            )
        );
        let alias = detail.as_deref() == Some("resolved through an exact imported-name binding");
        edges.entry(file).or_default().push(EdgeAt {
            start,
            end: end.unwrap_or(start).max(start + 1),
            strong,
            alias,
        });
    }

    let facts = Facts::gather(state, decl, edges, imports, &sources);
    let mut found = Discovery {
        sites: Vec::new(),
        uncertain: Vec::new(),
        other: 0,
        sources: BTreeMap::new(),
    };
    for occurrence in &net.unexplained {
        let file = occurrence.file.as_str();
        let start = occurrence.occurrence.start;
        let line = occurrence.occurrence.line;
        let Some(source) = sources.get(file) else {
            found.uncertain.push(uncertain(
                file,
                line,
                "UNSUPPORTED_FILE",
                "the name occurs in code this engine does not rewrite (another language, or an \
                 unreadable file)",
            ));
            continue;
        };
        let in_code = occurrence.occurrence.context == crate::lexical::Context::Code;
        match facts.classify(source, start, in_code) {
            Ok(site) => found.sites.push(site),
            Err(Some(entry)) => found.uncertain.push(entry),
            Err(None) => found.other += 1,
        }
    }
    facts.aliases(&sources, &mut found);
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
            found.uncertain.push(uncertain(
                &occurrence.file,
                occurrence.occurrence.line,
                "NAME_IN_STRING",
                "a string that holds exactly the name: a dynamic lookup (getattr, obj[\"name\"], a \
                 dispatch table) may call the declaration, and such a call is never rewritten",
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
                && let Some(from) = source.offset(span.start.line, span.start.column)
                && let Some(index) = (source.code.partition_point(|token| token.start < from)
                    ..source.code.len())
                    .take_while(|index| {
                        source.line_of(source.code[*index].start) == span.start.line
                    })
                    .find(|index| source.text_of(*index) == decl.name)
            {
                other_declarations.insert((file, source.code[index].start));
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
            }),
            Err(Refusal::Unproven(kind, reason)) => Err(Some(uncertain(file, line, kind, &reason))),
            Err(Refusal::Other) => Err(None),
        }
    }

    /// A free function call: graph edge or namespace import.
    fn prove_free(
        &self,
        source: &Source,
        start: usize,
        receiver: &Receiver,
    ) -> Result<(bool, &'static str), Refusal> {
        let file = source.path.as_str();
        // `x.name(...)` in Rust is method-call syntax, which never reaches a free function.
        if source.family == Family::Rust && source.text[..start].trim_end().ends_with('.') {
            return Err(Refusal::Other);
        }
        match receiver {
            Receiver::Bare => {
                let edge = self.edges.get(file).and_then(|edges| {
                    edges.iter().find(|edge| {
                        edge.start <= start
                            && start < edge.end
                            && source.text[edge.start..start].chars().all(|character| {
                                character.is_alphanumeric()
                                    || matches!(character, '_' | ':' | '.' | '$')
                                    || character.is_whitespace()
                            })
                    })
                });
                let Some(edge) = edge else {
                    return Err(unproven(
                        "GRAPH_MISSED",
                        "the graph records no call here (a macro argument, a conditional import, \
                         or a dynamic scope), so it is not proven to reach this declaration",
                    ));
                };
                if edge.strong {
                    return Ok((false, "graph edge"));
                }
                if source.family == Family::Script {
                    return Err(unproven(
                        "NAME_ONLY_EDGE",
                        "the graph matched this call by name through an import of the declaring \
                         module, not through a binding of the name; it may be another module's \
                         function",
                    ));
                }
                if self.imported_elsewhere(source, file) {
                    return Err(unproven(
                        "IMPORTED_ELSEWHERE",
                        "an import statement in this file binds the name to another module",
                    ));
                }
                Ok((false, "graph edge"))
            }
            Receiver::Name {
                token,
                text,
                chained,
                colons,
            } => {
                if self.namespace_of_declaring_module(source, *token, text, *chained, *colons) {
                    Ok((false, "namespace import"))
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

    /// Whether an import line of `file` names the declaration's identifier and imports some
    /// other module.
    fn imported_elsewhere(&self, source: &Source, file: &str) -> bool {
        let Some(lines) = self.imports.get(file) else {
            return false;
        };
        lines.iter().any(|line| {
            line.target.as_deref() != Some(self.decl.path.as_str())
                && (line.first..=line.last).any(|number| {
                    line_text(source, number)
                        .is_some_and(|text| contains_word(text, &self.decl.name))
                })
        })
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
        let file = source.path.as_str();
        let declaring = self.decl.path.as_str();
        if source.family == Family::Rust && colons {
            // `self::name` / `super::name` from the declaring file (a `mod tests` inside it),
            // unless an inline module of that file declares the name again and may be meant.
            if !chained && matches!(text, "self" | "super") {
                return file == declaring
                    && !self
                        .other_declarations
                        .iter()
                        .any(|(other, _)| other == file);
            }
            if chained
                && rust_path(source, token).as_deref() == Some(module_path(declaring).as_str())
            {
                return true;
            }
        }
        if chained && source.family != Family::Python {
            return false;
        }
        let Some(lines) = self.imports.get(file) else {
            return false;
        };
        lines
            .iter()
            .filter(|line| line.target.as_deref() == Some(declaring))
            .flat_map(|line| line.first..=line.last)
            .filter_map(|number| line_text(source, number))
            .any(|line| match source.family {
                Family::Script => {
                    !colons && line.contains("* as") && contains_word(line, text) && !chained
                }
                Family::Python => {
                    !colons && line.trim_start().starts_with("import ") && contains_word(line, text)
                }
                Family::Rust => colons && contains_word(line, text),
            })
    }

    /// A method call: the receiver must be proven to be an instance (or the type) of the owner.
    fn prove_method(
        &self,
        source: &Source,
        start: usize,
        receiver: &Receiver,
    ) -> Result<(bool, &'static str), Refusal> {
        let Some(owner) = self.decl.owner.as_ref() else {
            return Err(unproven(
                "RECEIVER_UNPROVEN",
                "the method's owning type is not in the graph, so no receiver can be proven",
            ));
        };
        let file = source.path.as_str();
        let visible = file == owner.file
            || self.owner_files.contains(file)
            || (self.owner_unique && self.imports_file(file, &owner.file));
        let instance = |evidence| Ok((true, evidence));
        let static_form = |evidence| Ok((self.decl.receiver == ReceiverParam::Class, evidence));
        match receiver {
            // A Rust path call `name(...)` never reaches a method.
            Receiver::Bare if source.family == Family::Rust => Err(Refusal::Other),
            Receiver::Bare => Err(unproven(
                "UNPROVEN_CALL",
                "a method is never called without a receiver; this bare call matches the name only",
            )),
            Receiver::This if self.inside_owner_method(source, start, true) => {
                instance("receiver is this/self inside the owning type")
            }
            Receiver::SelfType if self.inside_owner_method(source, start, false) => {
                static_form("receiver is Self inside the owning type")
            }
            Receiver::This | Receiver::SelfType => Err(unproven(
                "RECEIVER_UNPROVEN",
                "this/self/Self here is not proven to be the owning type",
            )),
            Receiver::Name { text, .. } if *text == owner.label => {
                if visible {
                    static_form("receiver names the owning type")
                } else {
                    Err(unproven(
                        "RECEIVER_UNPROVEN",
                        format!("`{text}` here is not proven to be the owning type"),
                    ))
                }
            }
            Receiver::Name {
                token,
                text,
                chained: false,
                colons: false,
            } => {
                let functions = self.functions_of(source);
                match bound_type(source, *token, self.imports.get(file), &functions) {
                    Bound::To(bound) if bound == owner.label && visible => {
                        instance("receiver variable is bound to the owning type")
                    }
                    Bound::To(bound) if bound != owner.label => Err(unproven(
                        "OTHER_RECEIVER",
                        format!("`{text}` is bound to `{bound}`, not to `{}`", owner.label),
                    )),
                    _ => Err(unproven(
                        "RECEIVER_UNPROVEN",
                        format!("the type of `{text}` is not proven"),
                    )),
                }
            }
            Receiver::Constructed(ty) | Receiver::CallOf(ty) if *ty == owner.label && visible => {
                instance("receiver is a new instance of the owning type")
            }
            Receiver::Constructed(ty) => Err(unproven(
                "OTHER_RECEIVER",
                format!("the receiver is a `{ty}`, not a `{}`", owner.label),
            )),
            _ => Err(unproven(
                "RECEIVER_UNPROVEN",
                "the receiver's type is not proven; the name matches only",
            )),
        }
    }

    /// Every function in the file by its proven range, cached.
    fn functions_of(&self, source: &Source) -> Vec<Function> {
        self.functions
            .borrow_mut()
            .entry(source.path.clone())
            .or_insert_with(|| functions_in(self.state, source))
            .clone()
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

    /// Calls through the graph's edges that do not spell the name: `import { f as g }`.
    fn aliases(&self, sources: &BTreeMap<String, Source>, found: &mut Discovery) {
        for (file, edges) in &self.edges {
            let Some(source) = sources.get(file) else {
                continue;
            };
            for edge in edges {
                let Some(index) = source.at(edge.start) else {
                    continue;
                };
                if !source.is_identifier(index) || source.text_of(index) == self.decl.name {
                    continue;
                }
                let line = source.line_of(edge.start);
                if self.decl.is_method || !edge.alias || source.family != self.decl.family() {
                    found.uncertain.push(uncertain(
                        file,
                        line,
                        "ALIASED_REFERENCE",
                        "the graph links this differently named reference to the declaration, \
                         but not through an exact import binding",
                    ));
                    continue;
                }
                match shape_at(source, index, 0) {
                    Shape::Call(list) if matches!(receiver_at(source, index), Receiver::Bare) => {
                        found.sites.push(Site {
                            file: file.clone(),
                            line,
                            list,
                            implicit_receiver: false,
                            evidence: "graph edge through an import alias",
                        });
                    }
                    Shape::Call(_) | Shape::Unparsed => found.uncertain.push(uncertain(
                        file,
                        line,
                        "ALIASED_CALL",
                        "an aliased call whose arguments could not be read",
                    )),
                    _ => found.uncertain.push(uncertain(
                        file,
                        line,
                        "VALUE_USE",
                        "an import alias used as a value; calls made through it are not rewritten",
                    )),
                }
            }
        }
    }
}

/// The innermost function whose range holds `offset`.
fn innermost(functions: &[Function], offset: usize) -> Option<&Function> {
    functions
        .iter()
        .filter(|function| function.start <= offset && offset < function.end)
        .min_by_key(|function| function.end - function.start)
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
        if !chained && !colons && matches!(text, "this" | "self" | "cls") {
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
                Some(name) if source.is_identifier(name) => {
                    Receiver::Constructed(source.text_of(name).to_owned())
                }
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
        Family::Script if before == "new" => Receiver::Constructed(name),
        Family::Rust
            if before == "::"
                && matches!(name.as_str(), "new" | "default")
                && callee >= 2
                && source.is_identifier(callee - 2) =>
        {
            Receiver::CallOf(source.text_of(callee - 2).to_owned())
        }
        Family::Python | Family::Rust if !matches!(before, "." | "::" | "?.") => {
            Receiver::CallOf(name)
        }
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

/// The type a variable is bound to: the one binding of it in the innermost function around
/// `use_at` (parameters included), or, when that function binds it nowhere, the one binding of
/// it at module level. Two bindings, a binding after the use, or a binding of no known type
/// prove nothing.
fn bound_type(
    source: &Source,
    use_at: usize,
    imports: Option<&Vec<ImportLine>>,
    functions: &[Function],
) -> Bound {
    let name = source.text_of(use_at);
    let use_offset = source.code.get(use_at).map_or(0, |token| token.start);
    let mut bindings: Vec<(usize, Binds)> = Vec::new();
    for index in 0..source.code.len() {
        if !source.is_identifier(index) || source.text_of(index) != name {
            continue;
        }
        if index > 0 && matches!(source.text_of(index - 1), "." | "?." | "::") {
            continue;
        }
        let line = source.line_of(source.code[index].start);
        if imports.is_some_and(|lines| {
            lines
                .iter()
                .any(|import| (import.first..=import.last).contains(&line))
        }) {
            bindings.push((index, Binds::Untyped));
            continue;
        }
        if let Some(binding) = binding_at(source, index) {
            bindings.push((index, binding));
        }
    }
    let offset_of = |index: usize| source.code[index].start;
    let scoped = innermost(functions, use_offset).map(|function| {
        bindings
            .iter()
            .filter(|(index, _)| (function.start..function.end).contains(&offset_of(*index)))
            .collect::<Vec<_>>()
    });
    let chosen = match scoped {
        Some(local) if !local.is_empty() => local,
        _ => bindings
            .iter()
            .filter(|(index, _)| innermost(functions, offset_of(*index)).is_none())
            .collect(),
    };
    match chosen.as_slice() {
        [(index, Binds::Typed(ty))] if *index < use_at => Bound::To(ty.clone()),
        _ => Bound::Unknown,
    }
}

fn typed(found: Option<String>) -> Binds {
    found.map_or(Binds::Untyped, Binds::Typed)
}

/// What the occurrence at code token `index` binds, or `None` when it binds nothing (a use).
fn binding_at(source: &Source, index: usize) -> Option<Binds> {
    let previous = index.checked_sub(1).map_or("", |at| source.text_of(at));
    let before = index.checked_sub(2).map_or("", |at| source.text_of(at));
    let next = source.text_of(index + 1);
    if matches!(next, "." | "?.") || (next == "?" && source.is(index + 2, ".")) {
        return None;
    }
    let declared =
        matches!(previous, "const" | "let" | "var") || (previous == "mut" && before == "let");
    if declared {
        return Some(match next {
            "=" => typed(typed_value(source, index + 2)),
            ":" => typed(typed_annotation(source, index + 2)),
            _ => Binds::Untyped,
        });
    }
    if matches!(
        previous,
        "for"
            | "as"
            | "lambda"
            | "def"
            | "class"
            | "function"
            | "fn"
            | "import"
            | "static"
            | "global"
            | "nonlocal"
            | "catch"
            | "except"
    ) || (previous == "mut" && before != "&")
        || (previous == "|" && matches!(next, "|" | "," | ":"))
    {
        return Some(Binds::Untyped);
    }
    let enclosing = source.enclosing(index);
    let opener = enclosing.map_or("", |at| source.text_of(at));
    if next == ":" && previous != "?" {
        if opener == "(" || (opener.is_empty() && source.family == Family::Python) {
            return Some(typed(typed_annotation(source, index + 2)));
        }
        return None;
    }
    if next == "=" || is_compound_assignment(next) {
        if opener == "(" && matches!(previous, "(" | ",") {
            return Some(Binds::Untyped);
        }
        return Some(if next == "=" {
            typed(typed_value(source, index + 2))
        } else {
            Binds::Untyped
        });
    }
    if opener == "(" && matches!(previous, "(" | ",") && matches!(next, "," | ")") {
        return enclosing
            .filter(|open| is_parameter_list(source, *open))
            .map(|_| Binds::Untyped);
    }
    None
}

fn is_compound_assignment(text: &str) -> bool {
    text.len() >= 2
        && text.ends_with('=')
        && !matches!(text, "==" | "!=" | "<=" | ">=" | "===" | "!==" | "=>")
}

/// Whether the `(` at `open` starts a parameter list rather than call arguments.
fn is_parameter_list(source: &Source, open: usize) -> bool {
    let before = open.checked_sub(1).map_or("", |at| source.text_of(at));
    let two_before = open.checked_sub(2).map_or("", |at| source.text_of(at));
    if matches!(before, "function" | "fn" | "def" | "lambda")
        || matches!(two_before, "function" | "fn" | "def")
    {
        return true;
    }
    source
        .closing(open)
        .is_some_and(|close| matches!(source.text_of(close + 1), "=>" | "{"))
}

/// `T` in `= new T(...)`, `= T(...)`, `= T { .. }`, `= T::new(...)`.
fn typed_value(source: &Source, at: usize) -> Option<String> {
    match source.family {
        Family::Script => (source.is(at, "new")
            && source.is_identifier(at + 1)
            && matches!(source.text_of(at + 2), "(" | "<"))
        .then(|| source.text_of(at + 1).to_owned()),
        Family::Python => (source.is_identifier(at) && source.is(at + 1, "("))
            .then(|| source.text_of(at).to_owned()),
        Family::Rust => {
            if !source.is_identifier(at) {
                return None;
            }
            let name = source.text_of(at).to_owned();
            if matches!(source.text_of(at + 1), "{" | "(") {
                return Some(name);
            }
            (source.is(at + 1, "::")
                && matches!(source.text_of(at + 2), "new" | "default")
                && source.is(at + 3, "("))
            .then_some(name)
        }
    }
}

/// `T` in `: T`, `: &T`, `: &mut T`, `: &'a T`.
fn typed_annotation(source: &Source, mut at: usize) -> Option<String> {
    while matches!(source.text_of(at), "&" | "&&" | "mut" | "dyn" | "impl")
        || source.text_of(at).starts_with('\'')
    {
        at += 1;
    }
    // A path names its last segment: `crate::token::TokenStore`, `models.Box`.
    while source.is_identifier(at)
        && matches!(source.text_of(at + 1), "::" | ".")
        && source.is_identifier(at + 2)
    {
        at += 2;
    }
    if !source.is_identifier(at) {
        return None;
    }
    let after = source.text_of(at + 1);
    let next_line = source
        .code
        .get(at + 1)
        .is_none_or(|token| source.line_of(token.start) != source.line_of(source.code[at].start));
    (next_line || matches!(after, "," | ")" | "=" | ";" | "<" | "{"))
        .then(|| source.text_of(at).to_owned())
}
