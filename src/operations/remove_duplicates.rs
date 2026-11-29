//! Plan removal of exact duplicate functions and methods.
//!
//! Two declarations are one family when their source, including the name, is the same bytes.
//! The same text under different attached attributes or decorators (`#[cfg(windows)]` against
//! `#[cfg(not(windows))]`, `#[inline]` against nothing) is two different items, never a family;
//! a comment or a doc comment above one copy does not make it a different item.
//!
//! A copy goes in one of two ways, and only when nothing can tell the difference:
//!
//! * **Same scope.** Two copies directly in one block are one name: every reference resolves to
//!   whichever stays. The first stays; later ones go, used or not — unless something calls each
//!   copy without naming it (several Go `init` functions in one file all run).
//! * **Unused elsewhere.** A copy in another block, file or module goes only when no graph edge
//!   targets it, nothing binds it (`main`, `#[test]`, `@app.route`, Go `init`, a pytest `test_*`),
//!   it is not exported, its body loads nothing dynamically, and the repository-wide name net
//!   finds no occurrence of its name — in a macro argument, a callback, an `export { name }`, an
//!   import inside a function or a test module, a string, a comment — that a copy which stays
//!   does not explain ([`usage`]). A method on another type is never such a copy: trait impls,
//!   overrides and framework protocols call it without naming it.
//!
//! The deletion removes whole lines: the attached attributes, decorators and docs with the
//! body, a trailing comment or member separator, and the gap it leaves. A copy that shares a
//! line with other code stays. Each file goes through the syntax gate after its deletions — a
//! `syn` parse for Rust, the lexical check (literals, delimiters, Python blocks) for the rest —
//! and a result the gate refuses is not planned. Every copy that stays says why; one that stays
//! only because its removal could not be proven safe is marked `unproven`, and a call scoped to
//! a declaration whose copies all stay with one of those answers `UNPROVEN`.
//!
//! The plan is `COMPLETE` only when `syn` parsed every edited file; a plan the lexical gate alone
//! checked is `PARTIAL` and warns `SYNTAX_CHECK_LEXICAL_ONLY`. The plan is not written here.

mod imports;
mod members;
mod scope;
mod usage;

use super::name_net::{Explained, NameNet, OpenPoints, bare_name};
use super::syntax_gate::{self, Syntax};
use crate::coordinates::utf16_offset;
use crate::declaration::locate;
use crate::evidence::read_source;
use crate::plan::{PlanBuilder, sha256_of};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use members::{Decl, declarations};
use scope::{Modules, Sources, same_block, tidy_span};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{NodeKind, RepositoryState};

const MAX_DELETIONS: usize = 200;

const METHOD_ELSEWHERE: &str = "a method on another type or in another block is not \
    interchangeable: a trait impl, an override or a framework protocol calls it without naming \
    it; share_method_body covers identical bodies on different types";

/// What happens to each family member, by index into the declarations.
#[derive(Default)]
struct Verdicts {
    deleted: BTreeMap<usize, String>,
    kept: BTreeMap<usize, String>,
    /// Kept copies that stay because their removal could not be proven safe — a name the net
    /// cannot explain, an extent or a file that could not be read — rather than because
    /// something is known to need them.
    unproven: BTreeSet<usize>,
}

impl Verdicts {
    fn delete(&mut self, index: usize, reason: String) {
        self.kept.remove(&index);
        self.unproven.remove(&index);
        self.deleted.insert(index, reason);
    }

    fn keep(&mut self, index: usize, reason: impl Into<String>) {
        self.deleted.remove(&index);
        self.unproven.remove(&index);
        self.kept.insert(index, reason.into());
    }

    /// Keeps a copy whose removal the evidence could not prove safe.
    fn keep_unproven(&mut self, index: usize, reason: impl Into<String>) {
        self.keep(index, reason);
        self.unproven.insert(index);
    }
}

pub(super) fn remove_duplicates(state: &RepositoryState, arguments: &Value) -> Value {
    let selected = match selected_text(state, arguments) {
        Ok(text) => text,
        Err(refusal) => return refusal,
    };
    let mut sources = Sources::new(state.root());
    let decls = declarations(state, &mut sources);
    let families = families(&decls, selected.as_deref());
    let mut verdicts = Verdicts::default();
    let mut nets = BTreeMap::<String, NameNet>::new();
    let modules = Modules::of(state);
    for family in &families {
        let mut planner = Planner {
            state,
            modules: &modules,
            sources: &mut sources,
            nets: &mut nets,
            decls: &decls,
            verdicts: &mut verdicts,
        };
        planner.family(family);
    }
    let spans = gate(&mut sources, &decls, &mut verdicts);
    respond(&mut sources, &decls, &verdicts, &spans, selected.is_some())
}

fn selected_text(state: &RepositoryState, arguments: &Value) -> Result<Option<String>, Value> {
    let Some(value) = arguments.get("symbol") else {
        return Ok(None);
    };
    let Some(symbol) = value.as_str() else {
        return Err(super::invalid_args("remove_duplicates", &["symbol"]));
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    let Some(node) = state.graph().node_at(index) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    if !matches!(node.kind, NodeKind::Function | NodeKind::Method) {
        return Err(not_symbol(
            symbol,
            "remove_duplicates removes a function or method",
        ));
    }
    let Some(span) = node.span.as_ref() else {
        return Err(not_symbol(symbol, "the symbol has no source range"));
    };
    let Some(source) = read_source(state.root(), &span.file) else {
        return Err(json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{}: the file is missing, too large, or not valid UTF-8", span.file),
        }));
    };
    let Some(range) = locate(&source, &span.file, bare_name(&node.label), span.start.line) else {
        return Err(not_symbol(
            symbol,
            "the parser does not report this declaration",
        ));
    };
    if !range.end_proven {
        return Err(not_symbol(
            symbol,
            "the declaration end is not proven, so the duplicate span cannot be removed",
        ));
    }
    source.get(range.start..range.end).map_or_else(
        || Err(super::stale_graph(&span.file)),
        |text| Ok(Some(text.to_owned())),
    )
}

fn not_symbol(symbol: &str, reason: &str) -> Value {
    json!({
        "status": "NOT_A_SYMBOL",
        "reason": reason,
        "symbol": symbol,
    })
}

/// Declarations with the same text, two or more, each sorted by place; only the selected
/// declaration's family when a symbol was passed.
fn families(decls: &[Decl], only: Option<&str>) -> Vec<Vec<usize>> {
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (index, decl) in decls.iter().enumerate() {
        if only.is_some_and(|text| text != decl.text) {
            continue;
        }
        groups.entry(decl.text.as_str()).or_default().push(index);
    }
    groups
        .into_values()
        .filter(|members| members.len() >= 2)
        .map(|mut members| {
            sort_by_place(decls, &mut members);
            members
        })
        .collect()
}

fn sort_by_place(decls: &[Decl], indexes: &mut [usize]) {
    indexes.sort_by(|&left, &right| {
        (&decls[left].file, decls[left].start, &decls[left].id).cmp(&(
            &decls[right].file,
            decls[right].start,
            &decls[right].id,
        ))
    });
}

struct Planner<'p, 's> {
    state: &'p RepositoryState,
    modules: &'p Modules,
    sources: &'p mut Sources<'s>,
    nets: &'p mut BTreeMap<String, NameNet>,
    decls: &'p [Decl],
    verdicts: &'p mut Verdicts,
}

impl Planner<'_, '_> {
    /// Splits one text family by attached trivia: only copies under the same attributes are
    /// duplicates of each other.
    fn family(&mut self, family: &[usize]) {
        let decls = self.decls;
        let mut groups = BTreeMap::<&str, Vec<usize>>::new();
        for index in family {
            groups
                .entry(decls[*index].attached.as_str())
                .or_default()
                .push(*index);
        }
        let split = groups.len() > 1;
        for members in groups.values() {
            if members.len() >= 2 {
                self.group(family, members);
            } else if split {
                let shown = decls[members[0]]
                    .attached
                    .lines()
                    .next()
                    .map_or_else(|| "none".to_owned(), |line| format!("`{line}`"));
                self.verdicts.keep(
                    members[0],
                    format!(
                        "not a removable duplicate: the same text under different attached \
                         attributes or decorators (here: {shown}) is a different item"
                    ),
                );
            }
        }
    }

    /// One group of copies under the same attributes.
    fn group(&mut self, family: &[usize], members: &[usize]) {
        let clusters = self.clusters(members);
        for cluster in &clusters {
            self.same_scope(cluster);
        }
        if clusters.len() == 1 {
            self.keep_alone(clusters[0][0], "kept as the remaining copy");
            return;
        }
        if members.iter().any(|index| self.decls[*index].method) {
            for cluster in &clusters {
                self.keep_alone(cluster[0], METHOD_ELSEWHERE);
            }
            return;
        }
        self.unused_elsewhere(family, &clusters);
    }

    /// Consecutive copies directly in one block, grouped; each cluster's first copy is first.
    fn clusters(&mut self, members: &[usize]) -> Vec<Vec<usize>> {
        let mut clusters: Vec<Vec<usize>> = Vec::new();
        for &index in members {
            let decl = &self.decls[index];
            let joined = clusters.iter_mut().find(|cluster| {
                cluster.last().is_some_and(|last| {
                    let previous = &self.decls[*last];
                    previous.file == decl.file
                        && self.sources.code(&decl.file).is_some_and(|code| {
                            same_block(
                                &decl.file,
                                &code,
                                (previous.start, previous.end, previous.leading),
                                (decl.start, decl.end, decl.leading),
                            )
                        })
                })
            });
            match joined {
                Some(cluster) => cluster.push(index),
                None => clusters.push(vec![index]),
            }
        }
        clusters
    }

    /// Later copies in the scope of the first: only the last definition is live, and the copies
    /// are equal, so one goes unless something runs each copy where it is written.
    fn same_scope(&mut self, cluster: &[usize]) {
        let first = &self.decls[cluster[0]];
        for &mate in &cluster[1..] {
            let decl = &self.decls[mate];
            if let Some(bound) = &decl.each_copy_bound {
                self.verdicts.keep(mate, format!("never removed: {bound}"));
            } else {
                self.verdicts.delete(
                    mate,
                    format!(
                        "same-scope duplicate of {}:{}: every reference to `{}` resolves to the \
                         copy that stays",
                        first.file, first.line, decl.name
                    ),
                );
            }
        }
    }

    /// A copy no other block competes with: kept, with its strongest reason.
    fn keep_alone(&mut self, index: usize, otherwise: &str) {
        let decl = &self.decls[index];
        let reason = decl.bound.as_ref().map_or_else(
            || otherwise.to_owned(),
            |bound| format!("never removed: {bound}"),
        );
        self.verdicts.keep(index, reason);
    }

    /// Free-function copies in different blocks: unused ones go, if nothing names them.
    fn unused_elsewhere(&mut self, family: &[usize], clusters: &[Vec<usize>]) {
        let decls = self.decls;
        let name = decls[clusters[0][0]].name.clone();
        let state = self.state;
        let net = self
            .nets
            .entry(name.clone())
            .or_insert_with(|| NameNet::scan(state, &name, &Explained::new()))
            .clone();
        let family_decls = family
            .iter()
            .map(|index| &decls[*index])
            .collect::<Vec<_>>();
        let mut anchored = Vec::new();
        let mut candidates = Vec::new();
        for cluster in clusters {
            match self.anchor(&net, &family_decls, cluster) {
                Some(Anchor::Known(reason)) => {
                    self.verdicts.keep(cluster[0], reason);
                    anchored.push(cluster.clone());
                }
                Some(Anchor::Unproven(reason)) => {
                    self.verdicts.keep_unproven(cluster[0], reason);
                    anchored.push(cluster.clone());
                }
                None => candidates.push(cluster.clone()),
            }
        }
        if anchored.is_empty() {
            let survivor = candidates.remove(0);
            self.verdicts
                .keep(survivor[0], "kept as the remaining copy");
            anchored.push(survivor);
        }
        let keeper = &decls[anchored[0][0]];
        let kept = anchored
            .iter()
            .flatten()
            .map(|index| &decls[*index])
            .collect::<Vec<_>>();
        for cluster in &candidates {
            let candidate = &decls[cluster[0]];
            let scope = usage::Scope {
                candidate,
                family: &family_decls,
                kept: &kept,
                modules: self.modules,
                state,
            };
            let rest = usage::unexplained(&net, &scope, self.sources);
            if rest.is_clear() {
                self.verdicts.delete(
                    cluster[0],
                    format!(
                        "exact duplicate of {}:{}; no use edge, binding or export, and every \
                         occurrence of `{name}` is explained by a copy that stays",
                        keeper.file, keeper.line
                    ),
                );
            } else {
                self.verdicts.keep_unproven(
                    cluster[0],
                    format!(
                        "the name occurs where no copy that stays explains it: {}",
                        rest.summary(&name)
                    ),
                );
            }
        }
    }

    /// Why a cluster's first copy must stay whatever the others do, if it must.
    fn anchor(&self, net: &NameNet, family: &[&Decl], cluster: &[usize]) -> Option<Anchor> {
        let decl = &self.decls[cluster[0]];
        if let Some(bound) = &decl.bound {
            return Some(Anchor::Known(format!("never removed: {bound}")));
        }
        if let Some(pinned) = decl.pinned {
            return Some(Anchor::Known(pinned.to_owned()));
        }
        if cluster.iter().any(|index| self.decls[*index].used) {
            return Some(Anchor::Known(
                "another symbol still uses this copy".to_owned(),
            ));
        }
        let own = usage::own_file(net, decl, family);
        (!own.unexplained.is_empty()).then(|| {
            Anchor::Unproven(format!(
                "used in its own file where no graph edge reaches: {}",
                own.summary(&decl.name)
            ))
        })
    }
}

/// Why a copy stays whatever the others do.
enum Anchor {
    /// Something is known to need it: a binding, an export, a use edge.
    Known(String),
    /// Its name occurs where no edge explains it: it may be used, and nothing proves it is not.
    Unproven(String),
}

/// The bytes each deletion removes, merged per file, after every deletion that cannot be
/// proven whole or would leave a file that does not parse is turned back into a kept copy.
fn gate(
    sources: &mut Sources<'_>,
    decls: &[Decl],
    verdicts: &mut Verdicts,
) -> BTreeMap<String, Vec<(usize, usize)>> {
    let mut by_file = BTreeMap::<String, Vec<usize>>::new();
    for index in verdicts.deleted.keys() {
        by_file
            .entry(decls[*index].file.clone())
            .or_default()
            .push(*index);
    }
    let mut spans = BTreeMap::new();
    for (file, indexes) in by_file {
        match file_spans(sources, decls, &file, &indexes) {
            Ok(merged) => {
                spans.insert(file, merged);
            }
            Err(reason) if [UNREAD, EXTENT_UNPROVEN].contains(&reason) => {
                for index in indexes {
                    verdicts.keep_unproven(index, reason);
                }
            }
            Err(reason) => {
                for index in indexes {
                    verdicts.keep(index, reason);
                }
            }
        }
    }
    spans
}

const UNREAD: &str = "the file can no longer be read, so the deletion cannot be checked";
const EXTENT_UNPROVEN: &str =
    "the declaration's full extent is not proven, so it cannot be removed whole";

fn file_spans(
    sources: &mut Sources<'_>,
    decls: &[Decl],
    file: &str,
    indexes: &[usize],
) -> Result<Vec<(usize, usize)>, &'static str> {
    let (Some(source), Some(code)) = (sources.text(file), sources.code(file)) else {
        return Err(UNREAD);
    };
    let mut spans = Vec::new();
    for index in indexes {
        let decl = &decls[*index];
        let span = decl.removal.ok_or(EXTENT_UNPROVEN)?;
        if indexes.iter().any(|other| {
            let other = &decls[*other];
            other.id != decl.id && decl.leading < other.end && other.leading < decl.end
        }) {
            return Err("the span overlaps another copy");
        }
        let span = whole_lines(&source, &code, span)?;
        spans.push(tidy_span(file, &source, span));
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut rewritten = (*source).to_owned();
    for (start, end) in merged.iter().rev() {
        if *end > rewritten.len()
            || !rewritten.is_char_boundary(*start)
            || !rewritten.is_char_boundary(*end)
        {
            return Err("the declaration no longer matches the file");
        }
        rewritten.replace_range(*start..*end, "");
    }
    if matches!(syntax_gate::check(file, &rewritten), Syntax::Proven) {
        Ok(merged)
    } else {
        Err("removing it would leave a file that does not parse")
    }
}

/// The removal span widened to whole lines, or why it cannot be.
///
/// The parse gate only balances brackets outside Rust, so a deletion has to leave whole lines
/// by construction. A copy that shares its first line with other code cannot go without cutting
/// that line. After its last byte a trailing comment goes with it, and so does a single `,` or
/// `;` — the separator after a JavaScript object-literal member, which would otherwise stay
/// behind as a line of its own that no parser accepts. Any other code there keeps the copy.
fn whole_lines(
    source: &str,
    code: &str,
    (start, end): (usize, usize),
) -> Result<(usize, usize), &'static str> {
    let at_line_start = |offset: usize| {
        offset == 0
            || source
                .get(..offset)
                .is_some_and(|before| before.ends_with('\n'))
    };
    // `removal_span` keeps the indentation when code (a `,`) follows the copy on its last line;
    // only indentation before the copy still means the copy owns its first line.
    let line_start = source
        .get(..start)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |index| index + 1);
    let start = if source
        .get(line_start..start)
        .is_some_and(|indent| indent.trim().is_empty())
    {
        line_start
    } else {
        start
    };
    if !at_line_start(start) {
        return Err(
            "the copy shares its first line with other code, so it cannot be removed \
                    as whole lines",
        );
    }
    if end >= source.len() || at_line_start(end) {
        return Ok((start, end));
    }
    let line_end = source
        .get(end..)
        .and_then(|rest| rest.find('\n'))
        .map_or(source.len(), |index| end + index + 1);
    let Some(rest) = code.get(end..line_end).map(str::trim) else {
        return Err("the declaration no longer matches the file");
    };
    let rest = rest
        .strip_prefix(',')
        .or_else(|| rest.strip_prefix(';'))
        .unwrap_or(rest);
    if rest.trim().is_empty() {
        Ok((start, line_end))
    } else {
        Err(
            "other code follows the copy on its last line, so it cannot be removed as whole \
             lines",
        )
    }
}

fn respond(
    sources: &mut Sources<'_>,
    decls: &[Decl],
    verdicts: &Verdicts,
    spans: &BTreeMap<String, Vec<(usize, usize)>>,
    scoped: bool,
) -> Value {
    let kept = rows(decls, &verdicts.kept, &verdicts.unproven);
    if verdicts.deleted.len() > MAX_DELETIONS {
        return json!({
            "status": "BLOCKED",
            "reason": format!(
                "{MAX_DELETIONS} is the deletion cap; narrow the call with symbol. Nothing was planned."
            ),
        });
    }
    if verdicts.deleted.is_empty() {
        if scoped && !verdicts.unproven.is_empty() {
            return json!({
                "status": "UNPROVEN",
                "reason": "no copy of this declaration can be shown safe to remove: the kept \
                           copies marked unproven may still be used, and nothing proves they \
                           are not; each says why",
                "kept": kept,
            });
        }
        let reason = if verdicts.kept.is_empty() && scoped {
            "the declaration has no exact duplicate"
        } else if verdicts.kept.is_empty() {
            "no exact duplicate function or method"
        } else {
            "no copy can go without leaving something that still names it; each kept copy says why"
        };
        return json!({
            "status": "NO_EDITS",
            "reason": reason,
            "kept": kept,
        });
    }
    let plan = match plan_for(sources, spans) {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    let completeness = completeness(sources, spans);
    json!({
        "status": "PLANNED",
        "completeness": completeness.label(),
        "deleted": rows(decls, &verdicts.deleted, &BTreeSet::new()),
        "kept": kept,
        "plan": plan,
        "warnings": completeness.warnings(),
        "next": "apply with apply_edit_plan (preview -> confirm).",
    })
}

/// The plan's completeness. Every deletion already stands on its evidence — a same-scope twin
/// every reference resolves past, or a copy no edge, binding or export needs whose name the
/// repository-wide net fully explains — so what is left to prove is that each edited file still
/// parses: `syn` proves a Rust file, and the lexical gate of every other language leaves the
/// plan `PARTIAL`. A kept copy is not an open point.
fn completeness(
    sources: &mut Sources<'_>,
    spans: &BTreeMap<String, Vec<(usize, usize)>>,
) -> OpenPoints {
    let mut completeness = OpenPoints::new();
    for (file, ranges) in spans {
        let edited = sources.text(file).and_then(|source| {
            let mut rewritten = (*source).to_owned();
            for (start, end) in ranges.iter().rev() {
                rewritten.get(*start..*end)?;
                rewritten.replace_range(*start..*end, "");
            }
            Some(rewritten)
        });
        match edited {
            Some(edited) => completeness.syntax(file, &edited),
            None => completeness.open(super::name_net::SYNTAX_CHECK_FAILED),
        };
    }
    completeness
}

fn plan_for(
    sources: &mut Sources<'_>,
    spans: &BTreeMap<String, Vec<(usize, usize)>>,
) -> Result<Value, Value> {
    let mut builder = PlanBuilder::new("remove_duplicates");
    for (file, ranges) in spans {
        let Some(source) = sources.text(file) else {
            return Err(super::stale_graph(file));
        };
        builder = builder.file(file, &sha256_of(&source));
        for (start, end) in ranges {
            let (Some((start_line, start_column)), Some((end_line, end_column)), Some(before)) = (
                position(&source, *start),
                position(&source, *end),
                source.get(*start..*end),
            ) else {
                return Err(super::stale_graph(file));
            };
            let (Ok(start_char), Ok(end_char)) = (
                utf16_offset(&source, start_line, start_column),
                utf16_offset(&source, end_line, end_column),
            ) else {
                return Err(super::stale_graph(file));
            };
            builder = builder.edit(
                start_line,
                start_char,
                end_line,
                end_char,
                before,
                "",
                "EXTRACTED",
            );
        }
    }
    Ok(builder.build())
}

fn position(source: &str, offset: usize) -> Option<(u32, u32)> {
    if offset > source.len() || !source.is_char_boundary(offset) {
        return None;
    }
    let before = source.get(..offset)?;
    let line = u32::try_from(before.matches('\n').count() + 1).ok()?;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = u32::try_from(offset - line_start + 1).ok()?;
    Some((line, column))
}

fn rows(
    decls: &[Decl],
    verdicts: &BTreeMap<usize, String>,
    unproven: &BTreeSet<usize>,
) -> Vec<Value> {
    let mut indexes = verdicts.keys().copied().collect::<Vec<_>>();
    sort_by_place(decls, &mut indexes);
    indexes
        .into_iter()
        .map(|index| {
            let decl = &decls[index];
            let mut row = json!({
                "id": decl.id,
                "symbol": decl.name,
                "kind": decl.kind,
                "file": decl.file,
                "line": decl.line,
                "reason": verdicts.get(&index).map_or("", String::as_str),
            });
            if unproven.contains(&index)
                && let Some(object) = row.as_object_mut()
            {
                object.insert("unproven".to_owned(), Value::from(true));
            }
            row
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::remove_duplicates;
    use crate::test_support::{fixture_repository, fixture_state, remove_fixture_path};
    use blazingly_json::{Value, json};

    fn answer_for(name: &str, files: &[(&str, &str)]) -> Value {
        let root = fixture_repository(&format!("dupes-{name}"), files);
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let answer = remove_duplicates(engine.state(), &json!({}));
        remove_fixture_path(&root);
        answer
    }

    const MANIFEST: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );

    #[test]
    fn a_repository_without_exact_copies_plans_nothing() {
        let state = fixture_state();
        let answer = remove_duplicates(&state, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
    }

    #[test]
    fn a_deletion_takes_whole_lines_or_nothing() {
        let span = |source: &str, needle: &str| {
            let start = source.find(needle).expect("needle");
            let code = crate::lexical::code_only("a.mjs", source);
            super::whole_lines(source, &code, (start, start + needle.len()))
        };
        let member = "    size() {\n        return 4\n    }";
        let object = format!("const box = {{\n    a: 1,\n{member},\n    b: 2,\n}}\n");
        let (from, to) = span(&object, member).expect("whole lines");
        assert_eq!(&object[from..to], format!("{member},\n"));
        let commented = format!("{member} // why\n");
        assert_eq!(span(&commented, member), Ok((0, commented.len())));
        assert!(span(&format!("{member}, other: 1\n"), member).is_err());
        let shared = format!("x, {}\n", member.trim_start());
        assert!(span(&shared, member.trim_start()).is_err());
    }

    #[test]
    fn a_non_string_symbol_is_invalid_args() {
        let state = fixture_state();
        let answer = remove_duplicates(&state, &json!({"symbol": 1}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("INVALID_ARGS")
        );
    }

    #[test]
    fn a_copy_used_only_inside_its_own_macro_keeps_itself_and_lets_the_unused_one_go() {
        let answer = answer_for(
            "own-macro",
            &[
                MANIFEST,
                ("src/lib.rs", "mod one;\nmod two;\n"),
                (
                    "src/one.rs",
                    "fn label(n: u32) -> String {\n    format!(\"n={n}\")\n}\n\npub(crate) fn run() -> bool {\n    assert!(label(1).len() > 1);\n    true\n}\n",
                ),
                (
                    "src/two.rs",
                    "fn label(n: u32) -> String {\n    format!(\"n={n}\")\n}\n",
                ),
            ],
        );
        let text = format!("{answer:?}");
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("PLANNED"),
            "{text}"
        );
        let deleted = answer
            .get("deleted")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(deleted.len(), 1, "{text}");
        assert_eq!(
            deleted[0].get("file").and_then(Value::as_str),
            Some("src/two.rs"),
            "{text}"
        );
    }
}
