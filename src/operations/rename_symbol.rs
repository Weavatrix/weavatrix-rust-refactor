//! Renaming a symbol from evidence.
//!
//! A site is renamed only when something proves it names this symbol: its declaration; a
//! reference the graph resolved to it (the edge carries the reference's exact position); an
//! `import` or re-export statement whose module is the declaring file; or a Rust path —
//! `crate::a::name`, a leaf of `use super::{other, name}` — that resolves to the declaring module.
//! The name is matched as a whole word in code, never inside a string or a comment, so
//! `resolveTarget` never matches inside `resolveTargetPath` or `"call resolveTarget"`.
//!
//! Completeness follows the evidence. Every indexed file is read for the old name; a code
//! occurrence no proof explains — a call inside a macro, a function passed as a value, a method
//! call the graph has no edge for, a consumer in a project root the graph could not link — is
//! an uncertain reference and keeps the plan `PARTIAL`. The plan is `COMPLETE` only when that net
//! is clear. No language server runs here, so no edit claims `EXACT_LSP`.
//!
//! The new name is checked before anything is planned (see [`super::rename_checks`]): a clash
//! in the same scope, with an import, or with a local binding around a call is a `CONFLICT`.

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

/// Exact lines the graph proves reference this symbol, grouped by file.
///
/// Current edges carry the reference expression's own span, including module-level calls that
/// have no enclosing symbol. Older/fallback edges may carry only a source symbol; those are
/// widened to that declaration's proven body without turning an unbounded guess into evidence.
pub(super) fn referencing_lines(
    state: &RepositoryState,
    id: &str,
) -> BTreeMap<String, BTreeSet<u32>> {
    let mut by_file: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for edge in state.graph().edges() {
        if !is_use(&edge.kind) || edge.target.as_str() != id {
            continue;
        }
        if let Some(span) = edge.provenance.span.as_ref() {
            by_file
                .entry(span.file.clone())
                .or_default()
                .insert(span.start.line);
            continue;
        }
        if let Some((file, from, to)) = widened(state, edge.source.as_str()) {
            by_file.entry(file).or_default().extend(from..=to);
        }
    }
    by_file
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
    /// A Rust path that resolves to the declaring module: qualified, so nothing captures it.
    Path,
}

impl Role {
    /// The stronger of two proofs of the same site.
    fn strongest(self, other: Self) -> Self {
        let rank = |role: Self| match role {
            Self::Declaration => 3,
            Self::Import { binds: true } => 2,
            Self::Import { binds: false } | Self::Path => 1,
            Self::Reference => 0,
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
    /// The enclosing declaration's name, as the parser reports it.
    pub owner: Option<String>,
    /// Declared directly in a module, so it is bound in its file's scope.
    pub module_level: bool,
    pub method: bool,
    /// A function or method, whose name is never a path segment.
    pub callable: bool,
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
    /// `None` for a route or literal rewrite, which has no scope to check.
    pub scope: Option<Scope>,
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
        scope: None,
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
        file,
        line: span.start.line,
        column: span.start.column,
    };
    symbol_sites(state, target, old_name, new_name)
}

/// The declaration a rename starts from.
struct Target {
    id: String,
    method: bool,
    /// A function or method: its name is never a path segment (`name::x`).
    callable: bool,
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
) -> Result<Rename, Value> {
    let Target {
        id,
        method,
        callable,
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
        });
    let (code, sources) = code_occurrences(state, &old_name);
    let mut planned: BTreeMap<String, BTreeMap<usize, Role>> = BTreeMap::new();
    for (path, found) in &code {
        let (Some(lines), Some(source)) = (claims.get(path), sources.get(path)) else {
            continue;
        };
        for (offset, role) in claimed(source, found, lines) {
            // An edge can land on `name::x` (a module of the same name) or, for a method, on a
            // bare word no method call is written as. Neither is this symbol, whatever the edge.
            if role != Role::Declaration
                && ((callable && rename_checks::path_segment(source, offset, old_name.len()))
                    || (method && !rename_checks::qualified(source, offset)))
            {
                continue;
            }
            planned
                .entry(path.clone())
                .or_default()
                .insert(offset, role);
        }
    }
    let (owner, module_level) = sources.get(&file).map_or((None, true), |source| {
        rename_checks::owner_of(&file, source, &old_name, line)
    });
    if !method {
        prove_by_scope(
            state,
            &file,
            &old_name,
            module_level,
            &sources,
            &mut planned,
        );
    }
    let mut found = Rename {
        old_name,
        new_name: new_name.to_owned(),
        files: BTreeMap::new(),
        planned: BTreeMap::new(),
        uncertain: Vec::new(),
        uncertain_count: 0,
        complete: false,
        scope: Some(Scope {
            id,
            declaring: file,
            owner,
            module_level,
            method,
            callable,
        }),
    };
    for (path, roles) in planned {
        let Some(source) = sources.get(&path) else {
            continue;
        };
        let sites = roles
            .keys()
            .filter_map(|offset| site_at(source, *offset, found.old_name.len()))
            .collect::<Vec<_>>();
        if sites.is_empty() {
            continue;
        }
        found.files.insert(path.clone(), (sha256_of(source), sites));
        found.planned.insert(path, roles.into_iter().collect());
    }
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

/// Adds the sites a module-level item's name proves without a graph edge: imports and
/// re-exports from the declaring file, Rust paths that resolve to its module, and bare calls in
/// a scope whose only binding of the name is the item.
fn prove_by_scope(
    state: &RepositoryState,
    file: &str,
    name: &str,
    module_level: bool,
    sources: &BTreeMap<String, String>,
    planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
) {
    let add = |planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
               path: String,
               offset: usize,
               role: Role| {
        let entry = planned
            .entry(path)
            .or_default()
            .entry(offset)
            .or_insert(role);
        *entry = entry.strongest(role);
    };
    for (path, offset, binds) in rename_checks::import_sites(state, file, name, sources) {
        add(planned, path, offset, Role::Import { binds });
    }
    let declared = planned.get(file).and_then(|sites| {
        sites
            .iter()
            .find(|(_, role)| **role == Role::Declaration)
            .map(|(offset, _)| *offset)
    });
    if let Some(declared) = declared.filter(|_| module_level) {
        let offsets = planned
            .iter()
            .map(|(path, sites)| (path.clone(), sites.keys().copied().collect()))
            .collect();
        for (path, offset, proof) in
            rename_paths::path_sites(state, file, declared, name, sources, &offsets)
        {
            let role = match proof {
                rename_paths::Proof::Use { binds } => Role::Import { binds },
                rename_paths::Proof::Path => Role::Path,
                rename_paths::Proof::Scope => Role::Reference,
            };
            add(planned, path, offset, role);
        }
    }
    for (path, offset) in rename_checks::scope_sites(file, name, module_level, sources, planned) {
        add(planned, path, offset, Role::Reference);
    }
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

/// One site with the names it rewrites, kept together while several renames are merged.
type PlacedEdit<'a> = (Site, &'a str, &'a str);

/// A file's content hash and every edit landing in it, from however many renames.
type FileEdits<'a> = (&'a str, Vec<PlacedEdit<'a>>);

/// Folds one or more renames into a single envelope, ordered by file and then by position.
pub(super) fn build_plan(operation: &str, renames: &[Rename]) -> Value {
    let mut by_file: BTreeMap<&str, FileEdits<'_>> = BTreeMap::new();
    for rename in renames {
        for (path, (hash, sites)) in &rename.files {
            let entry = by_file.entry(path).or_insert((hash, Vec::new()));
            for site in sites {
                entry
                    .1
                    .push((*site, rename.old_name.as_str(), rename.new_name.as_str()));
            }
        }
    }
    let mut builder = PlanBuilder::new(operation);
    for (path, (hash, mut sites)) in by_file {
        sites.sort_by_key(|(site, _, _)| *site);
        builder = builder.file(path, hash);
        for (site, before, after) in sites {
            builder = builder.edit(
                site.line, site.start, site.line, site.end, before, after, "RESOLVED",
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
    let partial = !found.complete;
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
        "warnings": if partial { vec!["GRAPH_PROVEN_SITES_ONLY"] } else { Vec::new() },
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
