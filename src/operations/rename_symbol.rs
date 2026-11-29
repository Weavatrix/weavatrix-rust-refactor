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
//! script call is renamed only in a file whose import or declaration of the name is renamed with
//! it, so a file never ends up calling a name nothing binds.
//!
//! Completeness follows the evidence. Every indexed file is read for the old name; a code
//! occurrence no proof explains — a call inside a macro body nobody can parse, a method call
//! the graph has no edge for, a consumer in a project root the graph could not link, a
//! `require` destructuring — is an uncertain reference and keeps the plan `PARTIAL`. The plan is
//! `COMPLETE` only when that net is clear. Occurrences in a file of another language than the
//! symbol's are not held against it when nothing exports the symbol across languages; a C,
//! Solidity or SQL symbol, or a Rust one in a file with an FFI or binding marker (`#[no_mangle]`,
//! `extern "C"`, `#[pyfunction]`, `#[wasm_bindgen]`, ...), keeps them, since a C caller, a
//! contract client or a Python import does call across. A path written in a Rust attribute's
//! string (`#[serde(default = "crate::a::name")]`) is code a derive expands, not text. No
//! language server runs here, so no edit claims `EXACT_LSP`.
//!
//! A method is named through its type or called on a value. A Rust path through the owning type —
//! `Type::name`, `Self::name`, `<Type>::name`, an alias or re-export of the type — is resolved
//! like any other path (see `rename_paths::methods`); a `.name(..)` call is renamed, with
//! `LEXICAL_EXACT` provenance, only when nothing else the language could dispatch it to carries
//! the name (see [`super::rename_calls`]). When call sites stay unproven, renaming the
//! declaration alone would leave them calling a name that no longer exists, so the rename is
//! `BLOCKED` with the sites listed instead of planned. A Rust module is `NOT_SUPPORTED`: its
//! name is also its file's name and every path's first segment.
//!
//! The new name is checked before anything is planned (see [`super::rename_checks`]): a clash
//! in any scope the rename binds it in, a binding around a renamed reference, or an existing use
//! it would shadow is a `CONFLICT`.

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
}

/// Claims by file and 1-based line.
type Claims = BTreeMap<String, BTreeMap<u32, Vec<Claim>>>;

fn claims(state: &RepositoryState, id: &str) -> Claims {
    let mut claims: Claims = BTreeMap::new();
    for edge in state.graph().edges() {
        if !is_use(&edge.kind) || edge.target.as_str() != id {
            continue;
        }
        if let Some(span) = edge.provenance.span.as_ref() {
            claims
                .entry(span.file.replace('\\', "/"))
                .or_default()
                .entry(span.start.line)
                .or_default()
                .push(Claim {
                    column: Some(span.start.column.max(1)),
                    declaration: false,
                });
            continue;
        }
        if let Some((file, from, to)) = widened(state, edge.source.as_str()) {
            let lines = claims.entry(file.replace('\\', "/")).or_default();
            for line in from..=to {
                lines.entry(line).or_default().push(Claim {
                    column: None,
                    declaration: false,
                });
            }
        }
    }
    claims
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
    pub uncertain: Vec<Value>,
    /// How many uncertain references exist; `uncertain` lists at most a capped number.
    pub uncertain_count: usize,
    /// Whether the repository-wide net found nothing the plan leaves unexplained.
    pub complete: bool,
    /// Occurrences of the old name the scopes prove name something else — a local binding,
    /// another item, a field, a member — which the net does not hold against the plan.
    pub explained: BTreeSet<(String, usize)>,
    /// `None` for a route or literal rewrite, which has no scope to check.
    pub scope: Option<Scope>,
    /// Sites proven by the name alone (a method call no other symbol could answer to), whose
    /// edits carry `LEXICAL_EXACT` rather than `RESOLVED`.
    pub lexical: BTreeSet<(String, Site)>,
    /// For a method: why its `.name(..)` calls were not attributed to it by the name.
    pub call_proof: Option<&'static str>,
    /// For a method: how many unexplained occurrences are written as calls or paths, each a
    /// caller the plan would leave calling the old name. Set by the repository net.
    pub call_sites: usize,
    /// Shorthand properties (`{ name }`) of a script symbol the plan would leave reading a name
    /// that no longer exists, by file and line. Set by the repository net.
    pub dangling: Vec<(String, u32)>,
}

impl Rename {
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

fn placed(
    state: &RepositoryState,
    file: &str,
    line: u32,
    before: &str,
    after: String,
) -> Result<Rename, Value> {
    let Some(source) = read_source(state.root(), file) else {
        return Err(json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{file} could not be read, so nothing was planned"),
        }));
    };
    let Some((found_line, start_column, end_column)) = find_literal(&source, line, before) else {
        return Err(super::stale_graph(file));
    };
    let (Ok(start), Ok(end)) = (
        utf16_offset(&source, found_line, start_column),
        utf16_offset(&source, found_line, end_column),
    ) else {
        return Err(super::stale_graph(file));
    };
    let mut files = BTreeMap::new();
    files.insert(
        file.to_owned(),
        (
            sha256_of(&source),
            vec![Site {
                line: found_line,
                start,
                end,
            }],
        ),
    );
    Ok(Rename {
        old_name: before.to_owned(),
        new_name: after,
        files,
        planned: BTreeMap::new(),
        uncertain: Vec::new(),
        uncertain_count: 0,
        complete: false,
        explained: BTreeSet::new(),
        scope: None,
        lexical: BTreeSet::new(),
        call_proof: None,
        call_sites: 0,
        dangling: Vec::new(),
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
    placed(state, &span.file, span.start.line, old_path, new_path)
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
    placed(
        state,
        &span.file,
        span.start.line,
        old_label,
        new_name.to_owned(),
    )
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
    symbol_sites(state, target, old_name, new_name)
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

/// The declaration and the references the graph's edges claim, by file and byte offset.
fn graph_sites(
    state: &RepositoryState,
    target: &Target,
    old_name: &str,
    code: &BTreeMap<String, Vec<Occurrence>>,
    sources: &BTreeMap<String, String>,
) -> BTreeMap<String, BTreeMap<usize, Role>> {
    let mut claims = claims(state, &target.id);
    claims
        .entry(target.file.clone())
        .or_default()
        .entry(target.line)
        .or_default()
        .push(Claim {
            column: Some(target.column.max(1)),
            declaration: true,
        });
    let mut planned: BTreeMap<String, BTreeMap<usize, Role>> = BTreeMap::new();
    for (path, found) in code {
        let (Some(lines), Some(source)) = (claims.get(path), sources.get(path)) else {
            continue;
        };
        for (offset, role) in claimed(source, found, lines) {
            // An edge can land on `name::x` (a module of the same name) or, for a method, on a
            // bare word no method call is written as. Neither is this symbol, whatever the edge.
            if role != Role::Declaration
                && ((target.callable
                    && rename_checks::path_segment(source, offset, old_name.len()))
                    || (target.method && !rename_checks::qualified(source, offset)))
            {
                continue;
            }
            planned
                .entry(path.clone())
                .or_default()
                .insert(offset, role);
        }
    }
    planned
}

/// The proven sites of one identifier-named symbol, from every kind of evidence.
fn symbol_sites(
    state: &RepositoryState,
    target: Target,
    old_name: String,
    new_name: &str,
) -> Result<Rename, Value> {
    let (code, sources) = code_occurrences(state, &old_name);
    let mut planned = graph_sites(state, &target, &old_name, &code, &sources);
    let Target {
        id,
        method,
        callable,
        namespaces,
        file,
        line,
        ..
    } = target;
    let (owner, module_level) = sources.get(&file).map_or((None, true), |source| {
        rename_checks::owner_of(&file, source, &old_name, line)
    });
    let mut call_proof = None;
    let binds = if method {
        let target = super::rename_calls::Method {
            id: &id,
            file: &file,
            name: &old_name,
        };
        let proved = super::rename_calls::prove(state, &target, &code, &sources, &mut planned);
        call_proof = proved.unproven;
        Binds {
            other: proved.other,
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
        prove_by_scope(state, &proving, &sources, &mut planned)
    };
    let mut found = Rename {
        old_name,
        new_name: new_name.to_owned(),
        files: BTreeMap::new(),
        planned: BTreeMap::new(),
        uncertain: Vec::new(),
        uncertain_count: 0,
        complete: false,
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
        lexical: BTreeSet::new(),
        call_proof,
        call_sites: 0,
        dangling: Vec::new(),
    };
    place(&mut found, planned, &sources);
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

/// Turns the proven offsets into the plan's sites, remembering which ones the name alone proved.
fn place(
    found: &mut Rename,
    planned: BTreeMap<String, BTreeMap<usize, Role>>,
    sources: &BTreeMap<String, String>,
) {
    for (path, roles) in planned {
        let Some(source) = sources.get(&path) else {
            continue;
        };
        let mut sites = Vec::new();
        for (offset, role) in &roles {
            let Some(site) = site_at(source, *offset, found.old_name.len()) else {
                continue;
            };
            if *role == Role::MethodCall {
                found.lexical.insert((path.clone(), site));
            }
            sites.push(site);
        }
        if sites.is_empty() {
            continue;
        }
        found.files.insert(path.clone(), (sha256_of(source), sites));
        found.planned.insert(path, roles.into_iter().collect());
    }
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
}

/// Records one proven site, keeping the stronger proof when two prove the same offset.
pub(super) fn add_site(
    planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
    path: String,
    offset: usize,
    role: Role,
) {
    let entry = planned
        .entry(path)
        .or_default()
        .entry(offset)
        .or_insert(role);
    *entry = entry.strongest(role);
}

/// Drops a reference proof (never a declaration or an import) from the plan.
pub(super) fn drop_reference(
    planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
    path: &str,
    offset: usize,
) {
    if let Some(sites) = planned.get_mut(path)
        && sites.get(&offset) == Some(&Role::Reference)
    {
        sites.remove(&offset);
    }
}

/// Adds the sites a symbol's name proves without a graph edge — imports and re-exports from
/// the declaring file or a module re-exporting it, `__all__` entries, Rust paths and bare names
/// that resolve to it, bare calls in a scope whose only binding of the name is the symbol — and
/// drops the graph's references that its scopes send elsewhere or that no renamed binding
/// carries. Returns where the rename binds the new name.
fn prove_by_scope(
    state: &RepositoryState,
    proving: &Proving<'_>,
    sources: &BTreeMap<String, String>,
    planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
) -> Binds {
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
    for (path, namespace) in &imported.namespaces {
        let Some(source) = sources.get(path) else {
            continue;
        };
        for offset in rename_checks::namespace_members(path, source, namespace, name) {
            add_site(planned, path.clone(), offset, Role::Path);
        }
    }
    for (path, namespace) in &imported.shadowed {
        let Some(source) = sources.get(path) else {
            continue;
        };
        for offset in rename_checks::namespace_members(path, source, namespace, name) {
            drop_reference(planned, path, offset);
            binds.other.insert((path.clone(), offset));
        }
    }
    for (path, offset, bound) in imported.sites {
        if bound {
            binds.explicit.insert((path.clone(), Vec::new()));
        }
        add_site(planned, path, offset, Role::Import { binds: bound });
    }
    binds
        .globbed
        .extend(imported.stars.into_iter().map(|path| (path, Vec::new())));
    for target in &imported.targets {
        let Some(source) = sources.get(target) else {
            continue;
        };
        for offset in super::rename_scripts::dunder_all(target, source, name) {
            add_site(planned, target.clone(), offset, Role::Path);
        }
    }
    let declared = planned.get(file).and_then(|sites| {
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
        let proven = rename_paths::path_sites(state, &wanted, sources);
        for (path, offset, proof) in proven.sites {
            let role = match proof {
                rename_paths::Proof::Use { binds } => Role::Import { binds },
                rename_paths::Proof::Path => Role::Path,
                rename_paths::Proof::Scope => Role::Reference,
            };
            add_site(planned, path, offset, role);
        }
        for (path, offset) in &proven.foreign {
            drop_reference(planned, path, *offset);
        }
        binds.explicit.extend(proven.explicit);
        binds.globbed.extend(proven.globbed);
        binds.other.extend(proven.other);
    }
    for (path, offset) in rename_checks::scope_sites(file, name, module_level, sources, planned) {
        add_site(planned, path, offset, Role::Reference);
    }
    let bound = binds
        .explicit
        .iter()
        .chain(&binds.globbed)
        .cloned()
        .collect();
    for (path, offset) in rename_checks::unbound_references(file, &bound, sources, planned) {
        drop_reference(planned, &path, offset);
    }
    binds
}

/// Every code occurrence of `name` in every indexed file, and the text of each file that has one.
fn code_occurrences(
    state: &RepositoryState,
    name: &str,
) -> (BTreeMap<String, Vec<Occurrence>>, BTreeMap<String, String>) {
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
) -> Vec<(usize, Role)> {
    let mut picked: BTreeMap<usize, Role> = BTreeMap::new();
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
                let entry = picked.entry(occurrence.start).or_insert(role);
                *entry = entry.strongest(role);
            }
        }
    }
    picked.into_iter().collect()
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

/// One site with the names it rewrites and its provenance, kept together while several renames
/// are merged.
type PlacedEdit<'a> = (Site, &'a str, &'a str, &'static str);

/// A file's content hash and every edit landing in it, from however many renames.
type FileEdits<'a> = (&'a str, Vec<PlacedEdit<'a>>);

/// Folds one or more renames into a single envelope, ordered by file and then by position.
pub(super) fn build_plan(operation: &str, renames: &[Rename]) -> Value {
    let mut by_file: BTreeMap<&str, FileEdits<'_>> = BTreeMap::new();
    for rename in renames {
        for (path, (hash, sites)) in &rename.files {
            let entry = by_file.entry(path).or_insert((hash, Vec::new()));
            for site in sites {
                let provenance = if rename.lexical.contains(&(path.clone(), *site)) {
                    "LEXICAL_EXACT"
                } else {
                    "RESOLVED"
                };
                entry.1.push((
                    *site,
                    rename.old_name.as_str(),
                    rename.new_name.as_str(),
                    provenance,
                ));
            }
        }
    }
    let mut builder = PlanBuilder::new(operation);
    for (path, (hash, mut sites)) in by_file {
        sites.sort_by_key(|(site, ..)| *site);
        builder = builder.file(path, hash);
        for (site, before, after, provenance) in sites {
            builder = builder.edit(
                site.line, site.start, site.line, site.end, before, after, provenance,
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
        .or_else(|| rename_checks::left_dangling(found))
    {
        return refusal;
    }
    let partial = !found.complete;
    let mut warnings = if partial {
        vec!["GRAPH_PROVEN_SITES_ONLY"]
    } else {
        Vec::new()
    };
    if !found.lexical.is_empty() {
        warnings.push("METHOD_CALLS_MATCHED_BY_UNIQUE_NAME");
    }
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": if partial { "PARTIAL" } else { "COMPLETE" },
        "backend": "graph+lexical",
        "oldName": found.old_name,
        "newName": found.new_name,
        "renamedEdits": found.edits(),
        "plan": plan,
        "uncertainReferences": found.uncertain,
        "uncertainCount": found.uncertain_count,
        "warnings": warnings,
        "next": "call rename_symbol again with the identical symbol and new_name, \
                 mode=\"apply\", and this confirm_token. Every uncertainReference is an \
                 occurrence of the old name this plan does not prove and does not edit; review \
                 them yourself before relying on a PARTIAL rename.",
    });
    // The plan is previewed here rather than by a second call, and the confirmation rides in
    // this answer. The agent then applies with the token alone — it never has to echo back the
    // plan bytes it just received, which the benchmark measured as the largest single cost of
    // the whole flow.
    if let Some(preview) = preview_plan(state, tokens, answer.get("plan"))
        && let (Some(object), Some(extra)) = (answer.as_object_mut(), preview.as_object())
    {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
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
            let token = tokens.issue(&envelope, state.root());
            Some(json!({
                "previewed": true,
                "confirmToken": token.value,
                "expiresAt": token.expires_at,
            }))
        }
        Err(error) => Some(json!({
            "previewed": false,
            "previewBlocked": format!("{error}"),
        })),
    }
}
