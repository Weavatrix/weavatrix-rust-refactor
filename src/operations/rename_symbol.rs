//! Renaming a symbol from evidence.
//!
//! A site is renamed only when something proves it names this symbol: its declaration; a
//! reference the graph resolved to it (the edge carries the reference's exact position); an
//! `import` or re-export statement whose module is the declaring file or a module re-exporting
//! it (a package `__init__`, a `pub use`, an `export { name } from`); a Python `__all__` entry;
//! or a Rust path or bare name — `crate::a::name`, a leaf of `use super::{other, name}`, a call
//! through `use super::*` — that the scopes around it resolve to the item. The name is matched
//! as a whole word in code, never inside a string or a comment, so `resolveTarget` never matches
//! inside `resolveTargetPath` or `"call resolveTarget"`.
//!
//! A graph edge is not enough on its own: a Rust bare name the scopes send elsewhere (a `let`, a
//! block-level `use` of another module's item) is not renamed whatever edge lands on it, and a
//! script call — or a component's (`.vue`, `.svelte`, a module `<script>`) — is renamed only in
//! a file whose import or declaration of the name is renamed with it, so a file never ends up
//! calling a name nothing binds. Nor is an edge needed: in a JavaScript, TypeScript or Python file
//! whose binding of the name the rename renames — its declaring file, a file whose import of it
//! is renamed, a Python file whose one star import brings it in — every bare use of that binding
//! the file's scopes prove is renamed with it, a value use (`xs.map(name)`, `key=name`,
//! `{ run: name }`, `const g = name`, `export { name }`, a JSX component tag) as much as a call
//! (see [`super::rename_bound`]). A shorthand property in a module's public shape keeps its key
//! (`name: newName`). A use the scopes cannot prove to be that binding or another one refuses the
//! rename (`BLOCKED`): renaming the binding on one side only leaves a file that fails at load. A
//! module namespace (`import * as ns`, Python `from pkg import module`, `import a.b as ns`) read
//! only as `ns.x` proves its `ns.name` members.
//!
//! A member (`receiver.name`) binds by its receiver's type, which
//! no edge proves: the Rust resolver binds `self.name()` to the file's one method of that name
//! whatever `impl` the call is in, and the Python resolver looks a member up by name alone. So a
//! member of a type is renamed only on `self` / `this` / `cls` inside one of that type's
//! methods, or when the method's name alone proves the call (see below); every other member call
//! is listed, never edited.
//!
//! Completeness follows the evidence. Every indexed file is read for the old name; a code
//! occurrence no proof explains — a call inside a macro body nobody can parse, a method call
//! the graph has no edge for, a consumer in a project root the graph could not link, a
//! `require` destructuring, a Rust doc test, the declaring module's `.pyi` stub, a path written
//! in a Rust attribute's string (`#[serde(default = "crate::a::name")]`, code a derive expands)
//! — is an uncertain reference and keeps the plan `PARTIAL`. The plan is `COMPLETE` only when
//! that net is clear and every planned site is backed by a graph edge or a parser; a `COMPLETE`
//! plan lists no uncertain reference. Strings and comments that merely spell the old name are no
//! use of the symbol: they are reported in `textOccurrences`, never edited. So is code in a file
//! of another language than the symbol's when nothing exports the symbol across languages
//! (`OTHER_LANGUAGE_OCCURRENCE`); a C, Solidity or SQL symbol, or a Rust one in a file with an
//! FFI or binding marker (`#[no_mangle]`, `extern "C"`, `#[pyfunction]`, `#[wasm_bindgen]`,
//! ...), keeps such occurrences open, since a C caller, a contract client or a Python import
//! does call across.
//!
//! Each edit names what placed it. `RESOLVED`: a graph edge whose resolver bound that reference
//! (the referencing file's scope or an exact imported-name binding for a bare name, a self-method
//! edge inside the owning `impl`). `EXTRACTED`: the declaration, an import or re-export
//! statement, an `__all__` entry, a path or scope this crate reads from the syntax, or a member
//! whose receiver is the owning type. `LEXICAL_EXACT`: only the spelling places it — an edge
//! that matched the name "through an import of the defining module", a member reached through a
//! module alias nothing proves (one the file also uses as a value), an edge with no position of
//! its own, a route literal found on its endpoint's
//! line, a method call proven by the method's name alone. Such a site is renamed but keeps the
//! plan `PARTIAL`. No language server runs here, so no edit claims `EXACT_LSP`.
//!
//! A method is named through its type or called on a value. A Rust path through the owning type —
//! `Type::name`, `Self::name`, `<Type>::name`, an alias or re-export of the type — is resolved
//! like any other path (see `rename_paths::methods`) and is `EXTRACTED`; a `.name(..)` call is
//! renamed, with `LEXICAL_EXACT` provenance, only when nothing else the language could dispatch
//! it to carries the name (see [`super::rename_calls`]). When call sites stay unproven, renaming
//! the declaration alone would leave them calling a name that no longer exists, so the rename is
//! `BLOCKED` with the sites listed instead of planned. A Rust module is `NOT_SUPPORTED`: its
//! name is also its file's name and every path's first segment.
//!
//! A route or a label that is not an identifier is rewritten as text. Every other spelling of
//! that text — code, a string, a comment — is listed and keeps the plan `PARTIAL`, and a route
//! is never `COMPLETE`: its callers build URLs at run time and live outside the repository.
//!
//! The new name is checked before anything is planned (see [`super::rename_checks`]): a clash
//! in any scope the rename binds it in, a binding around a renamed reference, or an existing use
//! it would shadow is a `CONFLICT`.

use super::name_net::{Completeness, Provenance, SELF_METHOD_DETAIL};
use super::{rename_checks, rename_paths};
use crate::coordinates::utf16_offset;
use crate::evidence::{declaring_file, read_source};
use crate::lexical::{Occurrence, repository_occurrences};
use crate::plan::{PlanBuilder, sha256_of};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// Relations that mean "this site uses that symbol", as opposed to containing it.
fn is_use(kind: &EdgeKind) -> bool {
    matches!(kind, EdgeKind::Calls | EdgeKind::References)
}

/// A valid identifier in the languages this backend serves.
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

/// The proven body lines of the symbol `source`, for an edge that carries no span of its own.
fn widened(state: &RepositoryState, source: &str) -> Option<(String, u32, u32)> {
    let node = state
        .graph()
        .nodes()
        .iter()
        .find(|node| node.id.as_str() == source)?;
    let span = node.span.as_ref()?;
    let text = read_source(state.root(), &span.file)?;
    let (from, to) = crate::declaration::body_lines(
        &text,
        &span.file,
        node.label.trim_end_matches("()"),
        span.start.line,
    );
    Some((span.file.clone(), from, to))
}

/// What a proof points at on one line: the first occurrence at or after a byte column, or —
/// for an edge with no span, widened to a body — every occurrence on the line.
#[derive(Clone, Copy)]
struct Claim {
    column: Option<u32>,
    declaration: bool,
    /// What the claim proves about a bare site: an edge the resolver bound is `Resolved`; an
    /// edge that matched the name, or one widened to every occurrence on a body line, only
    /// `LexicalExact`; the declaration's own span `Extracted`. A member site is judged again by
    /// its receiver (see [`member_provenance`]).
    provenance: Provenance,
    /// The edge is a Rust self-method edge, which binds only inside the owning type's `impl`.
    self_method: bool,
}

/// Claims by file and 1-based line.
type Claims = BTreeMap<String, BTreeMap<u32, Vec<Claim>>>;

fn claims(state: &RepositoryState, id: &str) -> Claims {
    let mut claims: Claims = BTreeMap::new();
    for edge in state.graph().edges() {
        if !is_use(&edge.kind) || edge.target.as_str() != id {
            continue;
        }
        let detail = edge.provenance.detail.as_deref();
        if let Some(span) = edge.provenance.span.as_ref() {
            claims
                .entry(span.file.replace('\\', "/"))
                .or_default()
                .entry(span.start.line)
                .or_default()
                .push(Claim {
                    column: Some(span.start.column.max(1)),
                    declaration: false,
                    provenance: Provenance::of_edge(detail),
                    self_method: detail == Some(SELF_METHOD_DETAIL),
                });
            continue;
        }
        if let Some((file, from, to)) = widened(state, edge.source.as_str()) {
            let lines = claims.entry(file.replace('\\', "/")).or_default();
            for line in from..=to {
                lines.entry(line).or_default().push(Claim {
                    column: None,
                    declaration: false,
                    provenance: Provenance::LexicalExact,
                    self_method: false,
                });
            }
        }
    }
    claims
}

/// What an edge's claim on a member site (`receiver.name`) proves, or `None` when the site is
/// not this symbol's and must be left to the net.
///
/// A symbol a type owns (a method, a class constant) is reached through a member only on a
/// receiver proven to be that type: `self` / `this` / `cls` inside one of its methods. Any other
/// receiver — `self.handle.close()`, `risk.blocking()`, `self.clone()` inside another type's
/// `impl` — is a name match whatever the edge says, and is listed, never edited. A module-level
/// symbol is never `self.name`; through a module alias (`core.compute`) the edge is a name match.
fn member_provenance(
    receiver: rename_checks::Receiver,
    owned: bool,
    self_method: bool,
) -> Option<Provenance> {
    use rename_checks::Receiver;
    match (receiver, owned) {
        (Receiver::Owner, true) => Some(Provenance::of_member_edge(
            self_method.then_some(SELF_METHOD_DETAIL),
            true,
        )),
        (Receiver::Unproven, false) => Some(Provenance::of_member_edge(None, false)),
        _ => None,
    }
}

/// One identifier to rewrite: a line and the UTF-16 range holding the name on it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Site {
    pub line: u32,
    pub start: u32,
    pub end: u32,
}

/// What proved a site, which decides what a clash with the new name means there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    /// The symbol's own declaration.
    Declaration,
    /// A reference the graph resolved to the symbol, written as the bare or qualified name.
    Reference,
    /// A name in an import or re-export from the declaring module; `binds` when it brings the
    /// name into the file's scope unaliased.
    Import { binds: bool },
    /// A Rust path that resolves to the declaring module, or to a method's own type: qualified,
    /// so nothing captures it.
    Path,
    /// A `.name(..)` call of a method no other symbol of its language could answer to (see
    /// [`super::rename_calls`]): proven by the name, not by a resolution.
    MethodCall,
}

impl Role {
    /// The stronger of two proofs of the same site.
    fn strongest(self, other: Self) -> Self {
        let rank = |role: Self| match role {
            Self::Declaration => 4,
            Self::Import { binds: true } => 3,
            Self::Import { binds: false } | Self::Path => 2,
            Self::Reference => 1,
            Self::MethodCall => 0,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

/// Where the renamed symbol is declared, for the checks that need its scope.
pub(super) struct Scope {
    pub id: String,
    pub declaring: String,
    /// The declaration's 1-based line, as the graph reports it.
    pub line: u32,
    /// The enclosing declaration's name, as the parser reports it.
    pub owner: Option<String>,
    /// Declared directly in a module, so it is bound in its file's scope.
    pub module_level: bool,
    pub method: bool,
    /// A function or method, whose name is never a path segment.
    pub callable: bool,
    /// The namespaces the symbol's name lives in (Rust: a value, a type, or both).
    pub namespaces: rename_paths::Namespaces,
    /// Modules — a file and, in Rust, the inline `mod` path inside it — where the rename binds
    /// the new name by the declaration or an unaliased import.
    pub explicit: BTreeSet<rename_paths::ModuleKey>,
    /// Modules that reach the symbol through a glob (`use a::*`) or star (`from a import *`).
    pub globbed: BTreeSet<rename_paths::ModuleKey>,
}

/// Everything one rename resolved to, before any of it becomes an envelope.
///
/// The sites are kept apart from the plan so a coordinated rename can merge several of these and
/// find the places where two renames collide — which is impossible once each has been flattened
/// into its own envelope.
pub(super) struct Rename {
    pub old_name: String,
    pub new_name: String,
    /// Path to its content hash and the sites within it, in file order.
    pub files: BTreeMap<String, (String, Vec<Site>)>,
    /// The same sites as byte offsets, with what proved each.
    pub planned: BTreeMap<String, Vec<(usize, Role)>>,
    /// What placed each site, which its edit's `provenance` names.
    pub provenance: BTreeMap<String, BTreeMap<Site, Provenance>>,
    /// Planned sites only a text match places, as `uncertainReferences` entries. Each keeps the
    /// plan `PARTIAL`: it is renamed, but nothing beyond its spelling says it is this symbol.
    pub unbacked: Vec<Value>,
    /// Uses no repository text can show — a route's callers — as `uncertainReferences`
    /// entries. Each keeps the plan `PARTIAL`.
    pub beyond: Vec<Value>,
    /// Every site that keeps the plan `PARTIAL`, capped: an open occurrence, an unread file, a
    /// renamed site only a text match places, a use no repository text shows.
    pub uncertain: Vec<Value>,
    /// How many uncertain references exist; `uncertain` lists at most a capped number.
    pub uncertain_count: usize,
    /// String and comment text spelling the old name, capped. Reported for review; it is not
    /// edited and, being no use of the symbol, does not keep the plan `PARTIAL`.
    pub text: Vec<Value>,
    /// How many such text occurrences exist.
    pub text_count: usize,
    /// `COMPLETE` once [`rename_checks::settle`] finds every site backed and nothing open;
    /// `PARTIAL` until then.
    pub completeness: Completeness,
    /// Occurrences of the old name the scopes prove name something else — a local binding,
    /// another item, a field, a member — which the net does not hold against the plan.
    pub explained: BTreeSet<(String, usize)>,
    /// `None` for a route or literal rewrite, which has no scope to check.
    pub scope: Option<Scope>,
    /// Sites proven by the method's name alone (a call no other symbol could answer to): their
    /// edits are `LEXICAL_EXACT`, each is listed in `unbacked`, and the plan warns
    /// `METHOD_CALLS_MATCHED_BY_UNIQUE_NAME`.
    pub lexical: BTreeSet<(String, Site)>,
    /// For a method: why its `.name(..)` calls were not attributed to it by the name.
    pub call_proof: Option<&'static str>,
    /// For a method: how many unexplained occurrences are written as calls or paths, each a
    /// caller the plan would leave calling the old name. Set by the repository net.
    pub call_sites: usize,
    /// Shorthand properties (`{ name }`) in a module's public shape whose edit keeps the key:
    /// `name: newName` (see [`super::rename_bound`]).
    pub expanded: BTreeSet<(String, Site)>,
    /// Bare uses of a binding this rename renames — in its declaring file, or a file whose
    /// import of it is renamed — that the plan cannot rename with it. Any one of them refuses
    /// the rename: the file would read a name that no longer exists.
    pub stranded: Vec<Stranded>,
}

/// A bare use of a binding the rename renames that the plan cannot rename with it.
#[derive(Debug, Clone)]
pub(super) struct Stranded {
    pub file: String,
    pub offset: usize,
    pub line: u32,
    pub kind: super::rename_bound::Open,
    pub excerpt: String,
}

impl Rename {
    /// A rename from `old_name` to `new_name` that has proven nothing yet: no site, `PARTIAL`.
    fn new(old_name: String, new_name: String) -> Self {
        Self {
            old_name,
            new_name,
            files: BTreeMap::new(),
            planned: BTreeMap::new(),
            provenance: BTreeMap::new(),
            unbacked: Vec::new(),
            beyond: Vec::new(),
            uncertain: Vec::new(),
            uncertain_count: 0,
            text: Vec::new(),
            text_count: 0,
            completeness: Completeness::Partial,
            explained: BTreeSet::new(),
            scope: None,
            lexical: BTreeSet::new(),
            call_proof: None,
            call_sites: 0,
            expanded: BTreeSet::new(),
            stranded: Vec::new(),
        }
    }

    /// How many identifiers this rename rewrites.
    pub fn edits(&self) -> usize {
        self.files.values().map(|(_, sites)| sites.len()).sum()
    }
}

fn route_path(label: &str) -> Option<&str> {
    let path = label.split_once(' ').map_or(label, |(_, path)| path.trim());
    path.starts_with('/').then_some(path)
}

fn next_path(old: &str, new_name: &str) -> String {
    if let Some(path) = route_path(new_name) {
        return path.to_owned();
    }
    if let Some(path) = new_name.trim().strip_prefix('/') {
        return format!("/{path}");
    }
    match old.rsplit_once('/') {
        Some((prefix, _)) => format!("{prefix}/{new_name}"),
        None => format!("/{new_name}"),
    }
}

fn line_text(source: &str, line: u32) -> Option<&str> {
    source
        .split('\n')
        .nth(usize::try_from(line.saturating_sub(1)).ok()?)
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

/// The route literal, including the following lines while the call's `(` stays open.
fn find_literal(source: &str, line: u32, literal: &str) -> Option<(u32, u32, u32)> {
    let mut number = line;
    let mut depth = 0_i32;
    let mut started = false;
    for _ in 0..8 {
        let text = line_text(source, number)?;
        if let Some(index) = text.find(literal) {
            let start = u32::try_from(index.saturating_add(1)).ok()?;
            let end = u32::try_from(index.saturating_add(literal.len()).saturating_add(1)).ok()?;
            return Some((number, start, end));
        }
        for character in text.chars() {
            match character {
                '(' => {
                    depth += 1;
                    started = true;
                }
                ')' if depth > 0 => depth -= 1,
                _ => {}
            }
        }
        if !started || depth <= 0 {
            break;
        }
        number = number.saturating_add(1);
    }
    None
}

/// The byte offset where 1-based `line` starts.
fn line_start(source: &str, line: u32) -> Option<usize> {
    let skip = usize::try_from(line.checked_sub(1)?).ok()?;
    let mut offset = 0_usize;
    for (index, text) in source.split_inclusive('\n').enumerate() {
        if index == skip {
            return Some(offset);
        }
        offset += text.len();
    }
    (skip == 0).then_some(0)
}

/// Where a text rewrite's evidence ends: what the graph node says about the text.
struct Anchor<'a> {
    file: &'a str,
    line: u32,
    /// The node's own 1-based column: the text starting exactly there is placed by the
    /// extractor, anywhere else on the line only by its spelling.
    column: u32,
}

fn placed(
    state: &RepositoryState,
    anchor: &Anchor<'_>,
    before: &str,
    after: String,
) -> Result<Rename, Value> {
    let file = anchor.file;
    let Some(source) = read_source(state.root(), file) else {
        return Err(json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{file} could not be read, so nothing was planned"),
        }));
    };
    let Some((found_line, start_column, end_column)) = find_literal(&source, anchor.line, before)
    else {
        return Err(super::stale_graph(file));
    };
    let (Ok(start), Ok(end), Some(line_offset)) = (
        utf16_offset(&source, found_line, start_column),
        utf16_offset(&source, found_line, end_column),
        line_start(&source, found_line),
    ) else {
        return Err(super::stale_graph(file));
    };
    let site = Site {
        line: found_line,
        start,
        end,
    };
    let offset = line_offset + usize::try_from(start_column.saturating_sub(1)).unwrap_or(0);
    let provenance = if found_line == anchor.line && start_column == anchor.column {
        Provenance::Extracted
    } else {
        Provenance::LexicalExact
    };
    let mut unbacked = Vec::new();
    if !provenance.is_backed() {
        let context = crate::lexical::context_ranges(file, &source)
            .into_iter()
            .find(|(start, end, _)| (*start..*end).contains(&offset))
            .map_or("CODE", |(_, _, context)| context.as_str());
        unbacked.push(json!({
            "file": file,
            "line": found_line,
            "context": context,
            "kind": "TEXT_MATCHED_SITE",
            "reason": format!(
                "renamed where `{before}` is spelled on the line the graph places this symbol \
                 at; no parser places the text itself"
            ),
        }));
    }
    let path = file.to_owned();
    Ok(Rename {
        files: BTreeMap::from([(path.clone(), (sha256_of(&source), vec![site]))]),
        planned: BTreeMap::from([(path.clone(), vec![(offset, Role::Declaration)])]),
        provenance: BTreeMap::from([(path, BTreeMap::from([(site, provenance)]))]),
        unbacked,
        ..Rename::new(before.to_owned(), after)
    })
}

fn route_rename(
    state: &RepositoryState,
    old_label: &str,
    new_name: &str,
    span: Option<&weavatrix_graph::SourceSpan>,
) -> Result<Rename, Value> {
    let Some(old_path) = route_path(old_label) else {
        return literal_rename(state, old_label, new_name, span);
    };
    let new_path = next_path(old_path, new_name);
    if old_path == new_path {
        return Err(json!({
            "status": "NO_CHANGE",
            "reason": "the route already has that path",
        }));
    }
    let Some(span) = span else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the endpoint has no source range, so its route literal was not rewritten",
        }));
    };
    let anchor = Anchor {
        file: &span.file,
        line: span.start.line,
        column: span.start.column,
    };
    let mut found = placed(state, &anchor, old_path, new_path)?;
    // An HTTP route is called by URL: by clients outside the repository, and by code that builds
    // the path at run time. No repository text can show those calls, so a route rename is never
    // complete, however clean the net.
    found.beyond.push(json!({
        "file": span.file.replace('\\', "/"),
        "line": span.start.line,
        "context": "STRING",
        "kind": "ROUTE_CALLERS",
        "reason": format!(
            "`{old_path}` is a route: clients outside the repository and URLs built at run time \
             call it by path, and no repository text shows them"
        ),
    }));
    Ok(found)
}

fn literal_rename(
    state: &RepositoryState,
    old_label: &str,
    new_name: &str,
    span: Option<&weavatrix_graph::SourceSpan>,
) -> Result<Rename, Value> {
    if new_name.is_empty() || old_label == new_name {
        return Err(json!({
            "status": "NO_CHANGE",
            "reason": "the symbol already has that text",
        }));
    }
    let Some(span) = span else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the symbol has no source range, so its text was not rewritten",
        }));
    };
    let anchor = Anchor {
        file: &span.file,
        line: span.start.line,
        column: span.start.column,
    };
    placed(state, &anchor, old_label, new_name.to_owned())
}

/// Finds every site one rename touches, or the refusal that stops it.
///
/// Both entry points come through here, so a symbol that `rename_symbol` refuses is refused
/// identically inside a batch — the alternative is a batch that quietly renames what the single
/// operation would not.
pub(super) fn sites(
    state: &RepositoryState,
    symbol: &str,
    new_name: &str,
) -> Result<Rename, Value> {
    sites_in(state, symbol, new_name, None)
}

/// [`sites`] for a rename in a batch that renames its Rust trait method whole (`group`): the
/// method's `.name(..)` calls are then attributed as an inherent method's are.
pub(super) fn sites_in(
    state: &RepositoryState,
    symbol: &str,
    new_name: &str,
    group: Option<&super::rename_calls::TraitGroup>,
) -> Result<Rename, Value> {
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return Err(rename_checks::unresolved(state.graph(), symbol));
    };
    let Some(node) = state.graph().node_at(index) else {
        return Err(rename_checks::unresolved(state.graph(), symbol));
    };
    if let Some(refusal) = rename_checks::ambiguous(state.graph(), symbol, node) {
        return Err(refusal);
    }
    let old_name = node.label.trim_end_matches("()").to_owned();
    if node.kind == NodeKind::Endpoint || route_path(&old_name).is_some() {
        return route_rename(state, &old_name, new_name, node.span.as_ref());
    }
    if !is_identifier(new_name) {
        return Err(json!({
            "status": "INVALID_NEW_NAME",
            "reason": format!("{new_name:?} is not a valid identifier"),
        }));
    }
    if !is_identifier(&old_name) {
        return literal_rename(state, &old_name, new_name, node.span.as_ref());
    }
    if old_name == new_name {
        return Err(json!({"status": "NO_CHANGE", "reason": "the symbol already has that name"}));
    }
    let (Some(file), Some(span)) = (declaring_file(node), node.span.as_ref()) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    let file = file.replace('\\', "/");
    if node.kind == NodeKind::Module && super::rename_calls::family(&file) == Some("rust") {
        return Err(module_refusal(node.id.as_str(), &old_name));
    }
    if rename_checks::reserved(&file, new_name) {
        return Err(json!({
            "status": "INVALID_NEW_NAME",
            "reason": format!("{new_name:?} is a keyword in {file}'s language"),
        }));
    }
    let target = Target {
        id: node.id.as_str().to_owned(),
        method: node.kind == NodeKind::Method,
        callable: matches!(node.kind, NodeKind::Function | NodeKind::Method),
        namespaces: rename_paths::Namespaces::of(&node.kind),
        file,
        line: span.start.line,
        column: span.start.column,
    };
    symbol_sites(state, target, old_name, new_name, group)
}

/// The refusal for a Rust module: its name is its file's name (`x.rs`, `x/mod.rs`) and the first
/// segment of every `x::item` path, and this backend moves no file and resolves no path through
/// a module it renames. Renaming the `mod x;` line and its `use` leaves alone leaves a crate that
/// cannot find the module.
fn module_refusal(id: &str, name: &str) -> Value {
    json!({
        "status": "NOT_SUPPORTED",
        "symbol": id,
        "reason": format!(
            "`{name}` is a Rust module: renaming it means moving its file ({name}.rs or \
             {name}/mod.rs) and rewriting every `{name}::` path, which rename_symbol does not do; \
             nothing was planned"
        ),
        "next": "move the module's file with git and rewrite its `mod` line and paths by hand, \
                 then rebuild the graph. A module declared inline (`mod x { .. }`) is refused \
                 the same way, because its paths are not resolved either.",
    })
}

/// The declaration a rename starts from.
struct Target {
    id: String,
    method: bool,
    /// A function or method: its name is never a path segment (`name::x`).
    callable: bool,
    namespaces: rename_paths::Namespaces,
    file: String,
    line: u32,
    column: u32,
}

/// The proven sites of one identifier-named symbol, from every kind of evidence.
fn symbol_sites(
    state: &RepositoryState,
    target: Target,
    old_name: String,
    new_name: &str,
    group: Option<&super::rename_calls::TraitGroup>,
) -> Result<Rename, Value> {
    let Target {
        id,
        method,
        callable,
        namespaces,
        file,
        line,
        column,
    } = target;
    let mut claims = claims(state, &id);
    claims
        .entry(file.clone())
        .or_default()
        .entry(line)
        .or_default()
        .push(Claim {
            column: Some(column.max(1)),
            declaration: true,
            provenance: Provenance::Extracted,
            self_method: false,
        });
    let occurrences = code_occurrences(state, &old_name);
    let sources = &occurrences.1;
    let (owner, module_level) = sources.get(&file).map_or((None, true), |source| {
        rename_checks::owner_of(&file, source, &old_name, line)
    });
    let claiming = Claiming {
        id: &id,
        name: &old_name,
        method,
        callable,
        owned: method || !module_level,
    };
    let mut proven = prove_by_edges(state, &claiming, &occurrences, &claims);
    let mut call_proof = None;
    let binds = if method {
        let target = super::rename_calls::Method {
            id: &id,
            file: &file,
            name: &old_name,
            group,
        };
        let calls = super::rename_calls::prove(state, &target, &occurrences, &mut proven);
        call_proof = calls.unproven;
        Binds {
            other: calls.other,
            ..Binds::default()
        }
    } else {
        let proving = Proving {
            file: &file,
            name: &old_name,
            module_level,
            namespaces,
            callable,
        };
        prove_by_scope(state, &proving, sources, &mut proven)
    };
    let mut found = Rename {
        stranded: binds.stranded,
        explained: binds.other,
        scope: Some(Scope {
            id,
            declaring: file,
            line,
            owner,
            module_level,
            method,
            callable,
            namespaces,
            explicit: binds.explicit,
            globbed: binds.globbed,
        }),
        call_proof,
        ..Rename::new(old_name, new_name.to_owned())
    };
    proven.settle_into(&occurrences, &mut found);
    if found.edits() == 0 {
        return Err(json!({
            "status": "NO_EDITS",
            "reason": format!(
                "{} was not found on any line the graph attributes to this symbol; rebuild the \
                 graph if the file changed",
                found.old_name
            ),
        }));
    }
    Ok(found)
}

/// The symbol the graph's edges are claimed for.
struct Claiming<'a> {
    id: &'a str,
    name: &'a str,
    method: bool,
    /// A function or method, whose name is never a path segment.
    callable: bool,
    /// Owned by a type or a function rather than a module, so a member (`x.name`) names it
    /// only on a receiver proven to be the owner.
    owned: bool,
}

/// The sites the declaration and the graph's edges claim, each judged by how it is written.
///
/// An edge can land on `name::x` (a module of the same name) or, for a method, on a bare word
/// no method call is written as; neither is this symbol, whatever the edge. A member site is
/// kept only as [`member_provenance`] allows.
fn prove_by_edges(
    state: &RepositoryState,
    claiming: &Claiming<'_>,
    occurrences: &Occurrences,
    claims: &Claims,
) -> Proven {
    let (code, sources) = occurrences;
    let mut members = rename_checks::Members::of(state, claiming.id);
    let mut proven = Proven::default();
    for (path, found) in code {
        let (Some(lines), Some(source)) = (claims.get(path), sources.get(path)) else {
            continue;
        };
        for (offset, role, provenance, self_method) in claimed(source, found, lines) {
            if role != Role::Declaration
                && ((claiming.callable
                    && rename_checks::path_segment(source, offset, claiming.name.len()))
                    || (claiming.method && !rename_checks::qualified(source, offset)))
            {
                continue;
            }
            let provenance = match members.receiver(path, source, offset) {
                Some(receiver) if role == Role::Reference => {
                    match member_provenance(receiver, claiming.owned, self_method) {
                        Some(provenance) => provenance,
                        None => continue,
                    }
                }
                _ => provenance,
            };
            proven.add(path.clone(), offset, role, provenance);
        }
    }
    proven
}

/// The symbol a scope proof is for.
struct Proving<'a> {
    file: &'a str,
    name: &'a str,
    module_level: bool,
    namespaces: rename_paths::Namespaces,
    /// A function or method.
    callable: bool,
}

/// Where a rename binds the new name, and which occurrences of the old one name something else.
#[derive(Default)]
struct Binds {
    explicit: BTreeSet<rename_paths::ModuleKey>,
    globbed: BTreeSet<rename_paths::ModuleKey>,
    other: BTreeSet<(String, usize)>,
    /// Uses of a binding the rename renames that it cannot rename with it.
    stranded: Vec<Stranded>,
}

/// The sites one rename proved, by file and byte offset: the strongest role and the strongest
/// provenance any proof gave each.
#[derive(Default)]
pub(super) struct Proven {
    roles: BTreeMap<String, BTreeMap<usize, Role>>,
    proofs: BTreeMap<String, BTreeMap<usize, Provenance>>,
    /// Shorthand properties whose edit keeps the key: `name: newName`.
    expand: BTreeSet<(String, usize)>,
}

impl Proven {
    /// Records one proven site, keeping the stronger proof when two prove the same offset.
    pub(super) fn add(&mut self, path: String, offset: usize, role: Role, provenance: Provenance) {
        let entry = self
            .roles
            .entry(path.clone())
            .or_default()
            .entry(offset)
            .or_insert(role);
        *entry = entry.strongest(role);
        let proof = self
            .proofs
            .entry(path)
            .or_default()
            .entry(offset)
            .or_insert(provenance);
        *proof = (*proof).max(provenance);
    }

    /// Drops a reference proof (never a declaration or an import) from the plan.
    pub(super) fn drop_reference(&mut self, path: &str, offset: usize) {
        if let Some(sites) = self.roles.get_mut(path)
            && sites.get(&offset) == Some(&Role::Reference)
        {
            sites.remove(&offset);
        }
    }

    /// The offset of the symbol's own declaration in `path`, once it is recorded.
    pub(super) fn declaration(&self, path: &str) -> Option<usize> {
        self.roles.get(path).and_then(|sites| {
            sites
                .iter()
                .find(|(_, role)| **role == Role::Declaration)
                .map(|(offset, _)| *offset)
        })
    }

    /// What placed the site; a site no proof recorded is a text match, never more.
    fn provenance(&self, path: &str, offset: usize) -> Provenance {
        self.proofs
            .get(path)
            .and_then(|sites| sites.get(&offset))
            .copied()
            .unwrap_or(Provenance::LexicalExact)
    }

    /// Turns the proven offsets into the rename's sites, each with its provenance, and lists
    /// the sites only a text match places.
    fn settle_into(self, occurrences: &Occurrences, found: &mut Rename) {
        let (code, sources) = occurrences;
        let length = found.old_name.len();
        for (path, roles) in &self.roles {
            let Some(source) = sources.get(path) else {
                continue;
            };
            let mut sites = Vec::new();
            let mut placed = BTreeMap::new();
            for offset in roles.keys() {
                let Some(site) = site_at(source, *offset, length) else {
                    continue;
                };
                let provenance = self.provenance(path, *offset);
                // A call only the method's name proves (see `rename_calls`).
                let by_name = roles.get(offset) == Some(&Role::MethodCall);
                if by_name {
                    found.lexical.insert((path.clone(), site));
                }
                if self.expand.contains(&(path.clone(), *offset)) {
                    found.expanded.insert((path.clone(), site));
                }
                if !provenance.is_backed() {
                    let context = code
                        .get(path)
                        .and_then(|found| found.iter().find(|at| at.start == *offset))
                        .map_or("CODE", |at| at.context.as_str());
                    let (kind, reason) = if by_name {
                        (
                            "METHOD_CALL_MATCHED_BY_NAME",
                            format!(
                                "a `.{}(..)` call renamed because no other method, standard name \
                                 or dependency carries that name; no resolver proves its \
                                 receiver's type",
                                found.old_name
                            ),
                        )
                    } else {
                        (
                            "NAME_MATCHED_SITE",
                            format!(
                                "renamed on a graph edge that only matched the name `{}` (no \
                                 binding resolved it, or the edge carries no position of its \
                                 own); no scope or import proves this site names the symbol",
                                found.old_name
                            ),
                        )
                    };
                    found.unbacked.push(json!({
                        "file": path,
                        "line": site.line,
                        "context": context,
                        "kind": kind,
                        "reason": reason,
                    }));
                }
                sites.push(site);
                placed.insert(site, provenance);
            }
            if sites.is_empty() {
                continue;
            }
            found.files.insert(path.clone(), (sha256_of(source), sites));
            found.provenance.insert(path.clone(), placed);
            found.planned.insert(
                path.clone(),
                roles.iter().map(|(at, role)| (*at, *role)).collect(),
            );
        }
    }
}

/// Adds the sites a symbol's name proves without a graph edge — imports and re-exports from
/// the declaring file or a module re-exporting it, `__all__` entries, Rust paths and bare names
/// that resolve to it, bare calls in a scope whose only binding of the name is the symbol — and
/// drops the graph's references that its scopes send elsewhere or that no renamed binding
/// carries. Returns where the rename binds the new name.
///
/// Every site proven here is read from the syntax — an import statement, `__all__`, a path, the
/// bindings of a scope — so it is `EXTRACTED`, whatever weaker claim landed on it first.
fn prove_by_scope(
    state: &RepositoryState,
    proving: &Proving<'_>,
    sources: &BTreeMap<String, String>,
    proven: &mut Proven,
) -> Binds {
    let parsed = Provenance::Extracted;
    let Proving {
        file,
        name,
        module_level,
        namespaces,
        ..
    } = *proving;
    let mut binds = Binds::default();
    let rust = std::path::Path::new(file)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"));
    if module_level && !rust {
        binds.explicit.insert((file.to_owned(), Vec::new()));
    }
    let imported = rename_checks::import_sites(state, file, name, sources);
    // `ns.name` of an `import * as ns` of the declaring module, the namespace never rebound in
    // its file: the import statement and the syntax prove it.
    for (path, namespace) in &imported.namespaces {
        let Some(source) = sources.get(path) else {
            continue;
        };
        for offset in rename_checks::namespace_members(path, source, namespace, name) {
            proven.add(path.clone(), offset, Role::Path, parsed);
        }
    }
    for (path, namespace) in &imported.shadowed {
        let Some(source) = sources.get(path) else {
            continue;
        };
        for offset in rename_checks::namespace_members(path, source, namespace, name) {
            proven.drop_reference(path, offset);
            binds.other.insert((path.clone(), offset));
        }
    }
    for (path, offset, bound) in imported.sites {
        if bound {
            binds.explicit.insert((path.clone(), Vec::new()));
        }
        proven.add(path, offset, Role::Import { binds: bound }, parsed);
    }
    let stars = imported.stars.clone();
    binds
        .globbed
        .extend(imported.stars.into_iter().map(|path| (path, Vec::new())));
    for target in &imported.targets {
        let Some(source) = sources.get(target) else {
            continue;
        };
        for offset in super::rename_scripts::dunder_all(target, source, name) {
            proven.add(target.clone(), offset, Role::Path, parsed);
        }
    }
    let declared = proven.roles.get(file).and_then(|sites| {
        sites
            .iter()
            .find(|(_, role)| **role == Role::Declaration)
            .map(|(offset, _)| *offset)
    });
    if let Some(declared) = declared.filter(|_| rust) {
        let wanted = rename_paths::Wanted {
            declaring: file,
            declared,
            name,
            namespaces,
            function: proving.callable,
        };
        let paths = rename_paths::path_sites(state, &wanted, sources);
        for (path, offset, proof) in paths.sites {
            let role = match proof {
                rename_paths::Proof::Use { binds } => Role::Import { binds },
                rename_paths::Proof::Path => Role::Path,
                rename_paths::Proof::Scope => Role::Reference,
            };
            proven.add(path, offset, role, parsed);
        }
        for (path, offset) in &paths.foreign {
            proven.drop_reference(path, *offset);
        }
        binds.explicit.extend(paths.explicit);
        binds.globbed.extend(paths.globbed);
        binds.other.extend(paths.other);
    }
    bound_uses(proving, &stars, sources, proven, &mut binds);
    let bound = binds
        .explicit
        .iter()
        .chain(&binds.globbed)
        .cloned()
        .collect();
    for (path, offset) in
        rename_checks::unbound_references(file, name, &bound, sources, &proven.roles)
    {
        proven.drop_reference(&path, offset);
    }
    binds
}

/// Proves the bare uses of the renamed binding in every JavaScript, TypeScript and Python file
/// that binds it (see [`super::rename_bound`]): each read is a site, each occurrence the scopes
/// show to be something else is explained, a bare reference an edge claimed that the scopes do
/// not prove is dropped, and each use the plan cannot rename is recorded for the refusal.
///
/// Every site proven here is read from the syntax, so it is `EXTRACTED`.
fn bound_uses(
    proving: &Proving<'_>,
    stars: &[String],
    sources: &BTreeMap<String, String>,
    proven: &mut Proven,
    binds: &mut Binds,
) {
    for (path, binder) in bound_files(proving, stars, sources, proven) {
        let Some(source) = sources.get(&path) else {
            continue;
        };
        let sites = proven.roles.get(&path);
        let placed = sites
            .into_iter()
            .flatten()
            .filter(|(_, role)| **role != Role::Reference)
            .map(|(offset, _)| *offset)
            .collect::<BTreeSet<_>>();
        let file = super::rename_bound::BoundFile {
            path: &path,
            source,
            name: proving.name,
            placed: &placed,
            binder,
        };
        let Some(found) = super::rename_bound::uses(&file) else {
            continue;
        };
        let renamed = found
            .reads
            .iter()
            .chain(&found.expanded)
            .copied()
            .collect::<BTreeSet<_>>();
        let unproven = sites
            .into_iter()
            .flatten()
            .filter(|(offset, role)| {
                **role == Role::Reference
                    && !rename_checks::qualified(source, **offset)
                    && !renamed.contains(offset)
            })
            .map(|(offset, _)| *offset)
            .collect::<Vec<_>>();
        for offset in unproven {
            proven.drop_reference(&path, offset);
        }
        for offset in renamed {
            proven.add(path.clone(), offset, Role::Reference, Provenance::Extracted);
        }
        proven
            .expand
            .extend(found.expanded.iter().map(|offset| (path.clone(), *offset)));
        binds
            .other
            .extend(found.other.iter().map(|offset| (path.clone(), *offset)));
        binds
            .stranded
            .extend(found.open.into_iter().map(|(offset, kind)| Stranded {
                file: path.clone(),
                offset,
                line: u32::try_from(source[..offset].matches('\n').count() + 1).unwrap_or(0),
                kind,
                excerpt: excerpt(source, offset),
            }));
    }
}

/// The line holding `offset`, trimmed and capped, for a listing.
fn excerpt(source: &str, offset: usize) -> String {
    let start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |index| offset + index);
    source[start..end].trim().chars().take(160).collect()
}

/// The script files in which the rename renames the binding of the name, each with where that
/// binding is written: the declaring file (its declaration), every file whose unaliased import
/// of the symbol is renamed (that import), and every Python file whose one star import brings
/// the symbol in (that statement; `None` when several star imports may).
fn bound_files(
    proving: &Proving<'_>,
    stars: &[String],
    sources: &BTreeMap<String, String>,
    proven: &Proven,
) -> Vec<(String, Option<usize>)> {
    let mut found = Vec::new();
    for (path, sites) in &proven.roles {
        if !super::rename_bound::readable(path) {
            continue;
        }
        let declared = sites
            .iter()
            .find(|(_, role)| **role == Role::Declaration)
            .filter(|_| path == proving.file);
        let imported = sites
            .iter()
            .find(|(_, role)| **role == Role::Import { binds: true });
        if let Some((offset, _)) = declared.or(imported) {
            found.push((path.clone(), Some(*offset)));
        }
    }
    let exported = sources.get(proving.file).is_none_or(|source| {
        !source.contains("__all__")
            || !super::rename_scripts::dunder_all(proving.file, source, proving.name).is_empty()
    });
    if !exported || proving.name.starts_with('_') {
        return found;
    }
    for path in stars {
        if found.iter().any(|(known, _)| known == path) {
            continue;
        }
        let Some(source) = sources.get(path) else {
            continue;
        };
        let facts = weavatrix_parse::extract_path(path, source).unwrap_or_default();
        let starred = super::rename_scripts::imports(path, source, &facts)
            .into_iter()
            .filter(|import| import.star)
            .map(|import| import.start)
            .collect::<Vec<_>>();
        let binder = match starred.as_slice() {
            [only] => Some(*only),
            _ => None,
        };
        found.push((path.clone(), binder));
    }
    found
}

/// Code occurrences of a name by file, and the text of each file that has one.
pub(super) type Occurrences = (BTreeMap<String, Vec<Occurrence>>, BTreeMap<String, String>);

/// Every code occurrence of `name` in every indexed file, and the text of each file that has one.
fn code_occurrences(state: &RepositoryState, name: &str) -> Occurrences {
    let (found, _) = repository_occurrences(state, name);
    let mut code: BTreeMap<String, Vec<Occurrence>> = BTreeMap::new();
    for occurrence in found {
        if occurrence.occurrence.context.is_code() {
            code.entry(occurrence.file)
                .or_default()
                .push(occurrence.occurrence);
        }
    }
    let mut sources = BTreeMap::new();
    code.retain(|path, _| {
        read_source(state.root(), path).is_some_and(|source| {
            sources.insert(path.clone(), source);
            true
        })
    });
    (code, sources)
}

/// The occurrences the claims on each line point at.
///
/// A claim with a column takes the first code occurrence at or after it — an edge's span starts
/// at the reference (or at the path or receiver before it), so `a::old(b::old())` gives the
/// outer edge `a::old`, not the inner one too. A claim without a column takes the whole line.
fn claimed(
    source: &str,
    found: &[Occurrence],
    lines: &BTreeMap<u32, Vec<Claim>>,
) -> Vec<(usize, Role, Provenance, bool)> {
    let mut picked: BTreeMap<usize, (Role, Provenance, bool)> = BTreeMap::new();
    for (line, line_claims) in lines {
        for claim in line_claims {
            let role = if claim.declaration {
                Role::Declaration
            } else {
                Role::Reference
            };
            let chosen = match claim.column {
                Some(column) => rename_checks::first_at_or_after(source, found, *line, column)
                    .into_iter()
                    .collect::<Vec<_>>(),
                None => found
                    .iter()
                    .filter(|occurrence| occurrence.line == *line)
                    .copied()
                    .collect(),
            };
            for occurrence in chosen {
                let entry = picked.entry(occurrence.start).or_insert((
                    role,
                    claim.provenance,
                    claim.self_method,
                ));
                *entry = (
                    entry.0.strongest(role),
                    entry.1.max(claim.provenance),
                    entry.2 || claim.self_method,
                );
            }
        }
    }
    picked
        .into_iter()
        .map(|(offset, (role, provenance, self_method))| (offset, role, provenance, self_method))
        .collect()
}

/// The site holding `length` bytes at `offset`, in the plan's line and UTF-16 coordinates.
fn site_at(source: &str, offset: usize, length: usize) -> Option<Site> {
    let line = u32::try_from(source[..offset.min(source.len())].matches('\n').count() + 1).ok()?;
    let column = rename_checks::byte_column(source, offset);
    let end_column = column.checked_add(u32::try_from(length).ok()?)?;
    Some(Site {
        line,
        start: utf16_offset(source, line, column).ok()?,
        end: utf16_offset(source, line, end_column).ok()?,
    })
}

/// One site with the names it rewrites and what placed it, kept together while several renames
/// are merged.
type PlacedEdit<'a> = (Site, &'a str, String, Provenance);

/// A file's content hash and every edit landing in it, from however many renames.
type FileEdits<'a> = (&'a str, Vec<PlacedEdit<'a>>);

/// Folds one or more renames into a single envelope, ordered by file and then by position.
///
/// Each edit carries the provenance of the proof that placed its site; a site with no recorded
/// proof is labelled a text match, never more. A shorthand property in a public shape keeps its
/// key: its edit writes `old: new`.
pub(super) fn build_plan(operation: &str, renames: &[Rename]) -> Value {
    let mut by_file: BTreeMap<&str, FileEdits<'_>> = BTreeMap::new();
    for rename in renames {
        for (path, (hash, sites)) in &rename.files {
            let entry = by_file.entry(path).or_insert((hash, Vec::new()));
            let proofs = rename.provenance.get(path);
            for site in sites {
                let provenance = proofs
                    .and_then(|proofs| proofs.get(site))
                    .copied()
                    .unwrap_or(Provenance::LexicalExact);
                let after = if rename.expanded.contains(&(path.clone(), *site)) {
                    format!("{}: {}", rename.old_name, rename.new_name)
                } else {
                    rename.new_name.clone()
                };
                entry
                    .1
                    .push((*site, rename.old_name.as_str(), after, provenance));
            }
        }
    }
    let mut builder = PlanBuilder::new(operation);
    for (path, (hash, mut sites)) in by_file {
        sites.sort_by_key(|(site, ..)| *site);
        builder = builder.file(path, hash);
        for (site, before, after, provenance) in sites {
            builder = builder.edit(
                site.line,
                site.start,
                site.line,
                site.end,
                before,
                after,
                provenance.as_str(),
            );
        }
    }
    builder.build()
}

/// The refusal for new names that collide with the tree or with each other.
pub(super) fn conflict_answer(conflicts: &[Value]) -> Value {
    let first = conflicts
        .first()
        .and_then(|conflict| conflict.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("the new name is already taken")
        .to_owned();
    json!({
        "status": "CONFLICT",
        "reason": format!("nothing was planned: {first}"),
        "conflicts": conflicts,
    })
}

/// A rename's `warnings`: `GRAPH_PROVEN_SITES_ONLY` unless it is `COMPLETE`, and
/// `METHOD_CALLS_MATCHED_BY_UNIQUE_NAME` when some call is renamed by the method's name alone
/// (such a site is `LEXICAL_EXACT`, so that plan is `PARTIAL` too).
pub(super) fn warnings(completeness: Completeness, by_name: bool) -> Vec<&'static str> {
    let mut warnings = Vec::new();
    if !completeness.is_complete() {
        warnings.push("GRAPH_PROVEN_SITES_ONLY");
    }
    if by_name {
        warnings.push("METHOD_CALLS_MATCHED_BY_UNIQUE_NAME");
    }
    warnings
}

pub(super) fn rename_symbol(
    state: &RepositoryState,
    tokens: &crate::token::TokenStore,
    arguments: &Value,
    write_allowed: bool,
) -> Value {
    let symbol = arguments.get("symbol").and_then(Value::as_str);
    let new_name = arguments.get("new_name").and_then(Value::as_str);
    let (Some(symbol), Some(new_name)) = (symbol, new_name) else {
        return super::invalid_args("rename_symbol", &["symbol", "new_name"]);
    };
    let mut renames = match sites(state, symbol, new_name) {
        Ok(found) => vec![found],
        Err(refusal) => return refusal,
    };
    let conflicts = rename_checks::conflicts(state, &renames);
    if !conflicts.is_empty() {
        return conflict_answer(&conflicts);
    }
    let plan = build_plan("rename_symbol", &renames);
    if arguments.get("mode").and_then(Value::as_str) == Some("apply") {
        return super::apply::apply_generated_plan(
            state.root(),
            tokens,
            &plan,
            arguments.get("confirm_token").and_then(Value::as_str),
            write_allowed,
        );
    }
    rename_checks::settle(state, &mut renames);
    let Some(found) = renames.first() else {
        return json!({"status": "NO_EDITS", "reason": "nothing was resolved to rename"});
    };
    if let Some(refusal) = super::rename_calls::left_calls(state, found, &renames)
        .or_else(|| rename_checks::left_unrenamed(found, &renames))
    {
        return refusal;
    }
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": found.completeness.as_str(),
        "backend": "graph+lexical",
        "oldName": found.old_name,
        "newName": found.new_name,
        "renamedEdits": found.edits(),
        "plan": plan,
        "uncertainReferences": found.uncertain,
        "uncertainCount": found.uncertain_count,
        "textOccurrences": found.text,
        "textOccurrenceCount": found.text_count,
        "warnings": warnings(found.completeness, !found.lexical.is_empty()),
        "next": "call rename_symbol again with the identical symbol and new_name, \
                 mode=\"apply\", and this confirm_token. Every uncertainReference is a site this \
                 plan does not prove: an occurrence of the old name it does not edit, or a \
                 renamed site only the spelling places; review them yourself before relying on \
                 a PARTIAL rename. textOccurrences are strings and comments that spell the old \
                 name, and code in another language that cannot call the symbol; they are not \
                 edited and do not make the plan PARTIAL.",
    });
    // The plan is previewed here rather than by a second call, and the confirmation rides in
    // this answer. The agent then applies with the token alone — it never has to echo back the
    // plan bytes it just received, which the benchmark measured as the largest single cost of
    // the whole flow.
    let preview = preview_plan(state, tokens, answer.get("plan"));
    if let (Some(object), Some(extra)) = (
        answer.as_object_mut(),
        preview.as_ref().and_then(Value::as_object),
    ) {
        // The preview's own warnings (an undo eviction) join the planner's below.
        for (key, value) in extra.iter().filter(|(key, _)| key.as_str() != "warnings") {
            object.insert(key.clone(), value.clone());
        }
    }
    for warning in preview
        .as_ref()
        .and_then(|preview| preview.get("warnings"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        super::apply::push_warning(&mut answer, warning);
    }
    answer
}

/// Dry-runs a freshly built plan and issues its confirmation, or reports why it could not.
///
/// A failure here is not a failure of the rename: the plan is still returned and can be
/// previewed explicitly. What must never happen is a token for a plan the working tree would
/// reject — so the token only exists when the dry run passed.
fn preview_plan(
    state: &RepositoryState,
    tokens: &crate::token::TokenStore,
    plan: Option<&Value>,
) -> Option<Value> {
    let envelope = crate::envelope::read_envelope(plan?).ok()?;
    let tree = weavatrix_worktree::Worktree::open(state.root()).ok()?;
    match tree.dry_run(&envelope) {
        Ok(_) => {
            if let Some(refusal) = super::apply::syntax_preview_refusal(state.root(), &envelope) {
                return Some(json!({
                    "previewed": false,
                    "previewBlocked": refusal.get("reason").cloned().unwrap_or_default(),
                    "syntaxRegressions": refusal
                        .get("syntaxRegressions")
                        .cloned()
                        .unwrap_or_default(),
                }));
            }
            let (capacity, pending) = super::apply::store_outlook(state.root(), &tree, &envelope);
            if let Some(refusal) = capacity
                .as_ref()
                .and_then(|outlook| outlook.refusal("PREVIEW_BLOCKED"))
            {
                return Some(super::apply::planner_store_refusal(&refusal));
            }
            let token = tokens.issue(&envelope, state.root());
            let mut previewed = json!({
                "previewed": true,
                "confirmToken": token.value,
                "expiresAt": token.expires_at,
            });
            super::apply::record_eviction(&mut previewed, capacity.as_ref());
            if pending {
                super::apply::record_pending(state.root(), &mut previewed);
            }
            Some(previewed)
        }
        Err(error) => Some(json!({
            "previewed": false,
            "previewBlocked": format!("{error}"),
        })),
    }
}
