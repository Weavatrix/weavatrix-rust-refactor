//! Plan extraction of a used exact duplicate function.
//!
//! `remove_duplicates` keeps a copy another symbol still calls. This planner keeps one copy and
//! turns every other used copy into an import of it: `fn halve(..) { .. }` in `beta` becomes
//! `use crate::fx::alpha::halve;`. Every way the old copy was reached — a call inside
//! `assert_eq!`, a function passed as a value, `use super::beta::halve` in a third module, a
//! path-qualified call — still resolves through the import, so no call site has to be found or
//! edited. The import keeps the removed copy's visibility, so a `pub(super)` copy becomes a
//! `pub(super)` re-export and its importers keep compiling.
//!
//! The swap preserves behaviour only when the kept body means the same thing at every site, so a
//! copy stays, with a `kept` row saying why, when:
//! * it compiles into another crate (`tests/a.rs` and `tests/b.rs` are two crates, and a `src/`
//!   file `src/main.rs` also declares with `mod` is in two) or under other `cfg` attributes;
//! * its module cannot name the kept copy (a private module on the way);
//! * a name in the body resolves to another item in its module (`LIMIT` declared in each, or
//!   possibly declared by an item-level `include!`);
//! * the body calls a method and the two modules bring different traits into scope;
//! * the body expands a macro that reads where it is compiled (`module_path!`, `file!`,
//!   `line!`, `include_str!`), or a macro whose expansion this plan cannot see;
//! * an attribute binds it (`#[test]`), its body can load code dynamically, or another crate may
//!   call it: it is `pub` in the library on a path of `pub` modules, or a `pub use` there may
//!   re-export it (a `pub fn` in a private module, or in a binary, is not exported);
//! * no graph edge reaches it — unused copies stay for `remove_duplicates`.
//!
//! The kept copy is the first by place that the others can reach. Methods stay for
//! `share_method_body`. A copy kept because the plan could not show its replacement keeps
//! behaviour is marked `unproven`, and a call scoped to a function whose copies all stay with one
//! of those answers `UNPROVEN`.
//!
//! The plan is `COMPLETE` when `syn` parses every edited file and every replaced body that calls
//! a method was compared through exactly the traits each module brings into scope. Whether an
//! import names a trait is read from its name (`UpperCamelCase` may, a well-known standard type
//! or a `lower_case` standard path does not): when one of the modules imports a `lower_case` or
//! `UPPER_CASE` name from outside the standard library, which is taken for no trait by its case
//! alone, the plan is `PARTIAL`, warns `TRAIT_IMPORTS_MATCHED_BY_NAME`, and lists each replaced
//! copy under `uncertainReferences` with what to check. Modules that import nothing that way are
//! compared exactly. The plan is not written here.

use super::edits::{self, ByteEdit};
use super::name_net::{OpenPoints, TRAIT_IMPORTS_MATCHED_BY_NAME, binding, trait_match_reference};
use super::rust_scope::{self, Place, Scope, Words};
use crate::declaration::locate;
use crate::evidence::{Risk, read_source};
use crate::plan::PlanBuilder;
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

const MAX_DELETIONS: usize = 200;
const NEXT: &str = "apply with apply_edit_plan (preview -> confirm).";
const UNUSED: &str = "no graph edge reaches this copy; remove_duplicates deletes unused copies";
const METHODS: &str = "identical methods stay on their types; use share_method_body";
const EXPORTED: &str = "exported symbol may have callers outside this repository";

/// One copy of a duplicated declaration.
#[derive(Clone)]
struct Twin {
    id: String,
    label: String,
    kind: String,
    file: String,
    line: u32,
    /// First byte of the attached attributes and docs.
    leading: usize,
    start: usize,
    end: usize,
    text: String,
    used: bool,
    /// The graph marks it exported: it is declared `pub`.
    public: bool,
    /// Its body can load code dynamically.
    blocked: Option<&'static str>,
}

/// What a copy's own visibility needs for the others to import it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reachable {
    /// Private: `pub(crate) ` goes in front.
    Private,
    /// `pub` or `pub(crate)`: nothing to change.
    Already,
    /// `pub(super)`, `pub(self)`, `pub(in path)` at this byte range: becomes `pub(crate)`.
    Restricted(usize, usize),
}

/// Where one copy sits and what its module makes of names.
struct Site {
    place: Place,
    scope: Scope,
    /// Every `cfg` and `cfg_attr` attribute, verbatim: copies must agree on it.
    cfg: String,
    /// The `#[cfg(...)]` attributes an import that replaces the copy has to carry.
    cfg_lines: Vec<String>,
    /// The copy's visibility followed by a space, or empty when private.
    visibility: String,
    reachable: Reachable,
    /// The whitespace in front of the declaration's first line.
    indent: String,
    /// The file's line ending, so an import over several lines keeps it.
    newline: &'static str,
    /// The entry point or framework binding that calls this copy without naming it.
    binding: Option<String>,
    /// Another crate may call it: `pub`, in the library, and reachable by a `pub` path or a
    /// re-export. A `pub fn` in a private module of the library, or in a binary, is not.
    exported: bool,
}

#[derive(Clone)]
struct Family {
    keeper: usize,
    /// Each replaced copy and the path its import names.
    removed: Vec<(usize, String)>,
    edits: BTreeMap<String, Vec<ByteEdit>>,
    /// The body calls a method, which the traits in scope resolve, and one of the modules has an
    /// import that was taken for no trait by its name alone.
    methods: bool,
}

/// Why a copy cannot be replaced; `unproven` when the plan could not show the replacement keeps
/// behaviour, rather than the copy being out of this tool's scope.
struct Refusal {
    reason: String,
    unproven: bool,
}

pub(super) fn extract_duplicate(state: &RepositoryState, arguments: &Value) -> Value {
    let selected = match selected(state, arguments) {
        Ok(text) => text,
        Err(refusal) => return refusal,
    };
    let twins = declarations(state);
    let layout = rust_scope::Layout::new(state);
    let mut kept = Vec::new();
    let mut families = Vec::new();
    for members in groups(&twins, selected.as_deref()) {
        consider(&layout, state, &twins, &members, (&mut families, &mut kept));
    }
    if selected.is_none() {
        method_hints(&twins, &mut kept);
    }
    let families = accepting(state, &twins, families, &mut kept);
    let removed = families
        .iter()
        .map(|family| family.removed.len())
        .sum::<usize>();
    if removed > MAX_DELETIONS {
        return json!({
            "status": "BLOCKED",
            "reason": format!(
                "{MAX_DELETIONS} is the deletion cap; narrow the call with symbol. Nothing was planned."
            ),
        });
    }
    if families.is_empty() {
        return nothing_planned(selected.is_some(), kept);
    }
    let plan = match plan_for(state, &families) {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    let deleted = families
        .iter()
        .flat_map(|family| {
            family.removed.iter().map(|(index, path)| {
                row(
                    &twins[*index],
                    &format!("exact duplicate, replaced by `use {path};`"),
                )
            })
        })
        .collect::<Vec<_>>();
    let completeness = completeness(state, &families);
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": completeness.label(),
        "deleted": deleted,
        "kept": kept,
        "plan": plan,
        "warnings": completeness.warnings(),
        "next": NEXT,
    });
    let matched = trait_matches(&twins, &families);
    if !matched.is_empty()
        && let Some(object) = answer.as_object_mut()
    {
        object.insert("uncertainReferences".to_owned(), Value::Array(matched));
    }
    answer
}

/// The replaced copies whose body calls a method: its callers now run the kept copy, in whose
/// module the call resolves through traits matched with the copy's by name
/// ([`TRAIT_IMPORTS_MATCHED_BY_NAME`]).
fn trait_matches(twins: &[Twin], families: &[Family]) -> Vec<Value> {
    families
        .iter()
        .filter(|family| family.methods)
        .flat_map(|family| {
            let keeper = &twins[family.keeper];
            family.removed.iter().map(|(index, _)| {
                let copy = &twins[*index];
                trait_match_reference(&copy.file, Some(copy.line), &keeper.label, &keeper.file)
            })
        })
        .collect()
}

/// The plan's completeness. Every replacement already stands on its evidence: the same crate and
/// `cfg`, the kept copy reachable, every free name meaning the same item in both modules, and
/// every way the old copy was reached still resolving through the import. Open points: an edited
/// file `syn` does not parse, and a body that calls a method where one of the modules has an
/// import taken for no trait by its name alone.
fn completeness(state: &RepositoryState, families: &[Family]) -> OpenPoints {
    let mut completeness = OpenPoints::new();
    for (file, file_edits) in by_file(families) {
        match read_source(state.root(), &file)
            .and_then(|source| edits::rewrite(&source, &file_edits))
        {
            Some(rewritten) => completeness.syntax(&file, &rewritten),
            None => completeness.open(super::name_net::SYNTAX_CHECK_FAILED),
        };
    }
    completeness.open_if(
        families.iter().any(|family| family.methods),
        TRAIT_IMPORTS_MATCHED_BY_NAME,
    );
    completeness
}

/// `NO_EDITS`, or `UNPROVEN` when the selected function's copies stayed because the plan
/// could not show that replacing them keeps behaviour.
fn nothing_planned(focused: bool, kept: Vec<Value>) -> Value {
    let unproven = kept
        .iter()
        .find(|row| row.get("unproven").and_then(Value::as_bool) == Some(true))
        .and_then(|row| row.get("reason").and_then(Value::as_str))
        .map(str::to_owned);
    let methods = kept
        .iter()
        .any(|row| row.get("reason").and_then(Value::as_str) == Some(METHODS));
    let (status, reason) = match unproven {
        Some(reason) if focused => ("UNPROVEN", reason),
        _ if methods => (
            "NO_EDITS",
            "no used exact duplicate function; identical methods use share_method_body".to_owned(),
        ),
        _ => ("NO_EDITS", "no used exact duplicate function".to_owned()),
    };
    json!({
        "status": status,
        "reason": reason,
        "kept": Value::Array(kept),
    })
}

fn selected(state: &RepositoryState, arguments: &Value) -> Result<Option<String>, Value> {
    let Some(value) = arguments.get("symbol") else {
        return Ok(None);
    };
    let Some(symbol) = value.as_str() else {
        return Err(super::invalid_args("extract_duplicate", &["symbol"]));
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    let Some(node) = state.graph().node_at(index) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    if node.kind == NodeKind::Method {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "extract_duplicate moves a function; identical methods of different types use share_method_body",
            "symbol": symbol,
        }));
    }
    if node.kind != NodeKind::Function {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "extract_duplicate moves a function",
            "symbol": symbol,
        }));
    }
    let Some(span) = node.span.as_ref() else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the symbol has no source range",
            "symbol": symbol,
        }));
    };
    let Some(source) = read_source(state.root(), &span.file) else {
        return Err(json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{}: the file is missing, too large, or not valid UTF-8", span.file),
        }));
    };
    let name = node.label.trim_end_matches("()");
    let Some(range) = locate(&source, &span.file, name, span.start.line) else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the parser does not report this declaration",
            "symbol": symbol,
        }));
    };
    if !range.end_proven {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the declaration end is not proven, so the duplicate span cannot be moved",
            "symbol": symbol,
        }));
    }
    source.get(range.start..range.end).map_or_else(
        || Err(super::stale_graph(&span.file)),
        |text| Ok(Some(text.to_owned())),
    )
}

fn declarations(state: &RepositoryState) -> Vec<Twin> {
    let graph = state.graph();
    let mut sources = BTreeMap::<String, String>::new();
    let mut seen = BTreeSet::<(String, usize, usize)>::new();
    let mut found = Vec::new();
    for node in graph.nodes() {
        if !matches!(node.kind, NodeKind::Function | NodeKind::Method) {
            continue;
        }
        let Some(span) = node.span.as_ref() else {
            continue;
        };
        let file = span.file.clone();
        if !sources.contains_key(&file) {
            let Some(text) = read_source(state.root(), &file) else {
                continue;
            };
            sources.insert(file.clone(), text);
        }
        let Some(source) = sources.get(&file) else {
            continue;
        };
        let name = node.label.trim_end_matches("()");
        let Some(range) = locate(source, &file, name, span.start.line) else {
            continue;
        };
        if !range.end_proven || !seen.insert((file.clone(), range.start, range.end)) {
            continue;
        }
        let Some(text) = source.get(range.start..range.end) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let Some(index) = graph.node_index(node.id.as_str()) else {
            continue;
        };
        let blocking = Risk::assess(node, Some(text)).blocking();
        let dynamic = blocking.contains(&"DYNAMIC_LOADING") || blocking.contains(&"REFLECTION");
        let used = graph
            .incoming_at(index)
            .any(|edge| edge.kind != EdgeKind::Contains);
        found.push(Twin {
            id: node.id.as_str().to_owned(),
            label: name.to_owned(),
            kind: node.kind.as_str().to_owned(),
            file,
            line: span.start.line,
            leading: range.leading,
            start: range.start,
            end: range.end,
            text: text.to_owned(),
            used,
            public: blocking.contains(&"EXTERNAL_CONSUMERS"),
            blocked: dynamic.then_some("the body can load code dynamically"),
        });
    }
    drop_nested(&found)
}

fn drop_nested(twins: &[Twin]) -> Vec<Twin> {
    twins
        .iter()
        .filter(|twin| {
            !twins.iter().any(|other| {
                other.file == twin.file
                    && other.start <= twin.start
                    && other.end >= twin.end
                    && (other.start != twin.start || other.end != twin.end)
            })
        })
        .cloned()
        .collect()
}

fn groups(twins: &[Twin], only: Option<&str>) -> Vec<Vec<usize>> {
    let mut grouped = BTreeMap::<&str, Vec<usize>>::new();
    for (index, twin) in twins.iter().enumerate() {
        if only.is_some_and(|text| text != twin.text) {
            continue;
        }
        grouped.entry(twin.text.as_str()).or_default().push(index);
    }
    grouped
        .into_values()
        .filter(|members| members.len() >= 2)
        .collect()
}

/// Plans one family of identical functions: one plan per crate and `cfg` that holds several.
fn consider(
    layout: &rust_scope::Layout<'_>,
    state: &RepositoryState,
    twins: &[Twin],
    members: &[usize],
    (families, kept): (&mut Vec<Family>, &mut Vec<Value>),
) {
    let functions = members
        .iter()
        .copied()
        .filter(|index| twins[*index].kind == "function")
        .collect::<Vec<_>>();
    if functions.len() < 2 || functions.iter().all(|index| !twins[*index].used) {
        return;
    }
    if functions
        .iter()
        .any(|index| !edits::is_rust(&twins[*index].file))
    {
        for index in functions {
            kept.push(row(&twins[index], "extraction is implemented for Rust"));
        }
        return;
    }
    let mut partitions = BTreeMap::<(String, String), Vec<(usize, Site)>>::new();
    for index in functions {
        match site_of(layout, state, &twins[index]) {
            Ok(site) => partitions
                .entry((site.place.krate.clone(), site.cfg.clone()))
                .or_default()
                .push((index, site)),
            Err(reason) => kept.push(refusal_row(&twins[index], &reason)),
        }
    }
    let split = partitions.len() > 1;
    for partition in partitions.into_values() {
        if partition.len() >= 2 {
            if let Some(family) = plan_partition(state, twins, partition, kept) {
                families.push(family);
            }
        } else if split {
            for (index, _) in &partition {
                kept.push(refusal_row(
                    &twins[*index],
                    "the other copies compile into another crate or under another cfg",
                ));
            }
        }
    }
}

fn site_of(
    layout: &rust_scope::Layout<'_>,
    state: &RepositoryState,
    twin: &Twin,
) -> Result<Site, String> {
    let source = read_source(state.root(), &twin.file)
        .ok_or("the file is missing, too large, or not valid UTF-8")?;
    let parsed = syn::parse_file(&source).map_err(|_| "the file does not parse".to_owned())?;
    let (place, items) = rust_scope::place_at(layout, &twin.file, &parsed, twin.start).ok_or(
        "the file's crate or module path is not known: a #[path] or pub(in ..) module, a missing \
         module declaration, or a file several crates may include",
    )?;
    let function = items
        .iter()
        .find_map(|item| match item {
            syn::Item::Fn(function)
                if function.sig.ident == twin.label
                    && (twin.start..twin.end)
                        .contains(&function.sig.ident.span().byte_range().start) =>
            {
                Some(function)
            }
            _ => None,
        })
        .ok_or("the copy is not a module-level function")?;
    let mut cfg = Vec::new();
    let mut cfg_lines = Vec::new();
    for attribute in &function.attrs {
        let gate = attribute.path().is_ident("cfg");
        if !gate && !attribute.path().is_ident("cfg_attr") {
            continue;
        }
        let text = source
            .get(attribute.span().byte_range())
            .ok_or("an attribute is not where the parser put it")?
            .to_owned();
        if gate {
            cfg_lines.push(text.clone());
        }
        cfg.push(text);
    }
    let (visibility, reachable) = visibility_of(&source, &function.vis)?;
    let line_start = source
        .get(..twin.leading)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |index| index + 1);
    let indent = source
        .get(line_start..twin.leading)
        .filter(|before| before.trim().is_empty())
        .unwrap_or_default()
        .to_owned();
    let leading = source.get(twin.leading..twin.start).unwrap_or_default();
    let exported = twin.public
        && matches!(function.vis, syn::Visibility::Public(_))
        && place.exported(layout, &twin.label);
    Ok(Site {
        scope: Scope::of(place.path(), items).in_edition(layout.modern(&place)),
        exported,
        place,
        cfg: cfg.join("\n"),
        cfg_lines,
        visibility,
        reachable,
        indent,
        newline: if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        },
        binding: binding(&twin.label, leading),
    })
}

fn visibility_of(
    source: &str,
    visibility: &syn::Visibility,
) -> Result<(String, Reachable), String> {
    if matches!(visibility, syn::Visibility::Inherited) {
        return Ok((String::new(), Reachable::Private));
    }
    let range = visibility.span().byte_range();
    let text = source
        .get(range.clone())
        .ok_or("the visibility is not where the parser put it")?;
    let reachable = match visibility {
        syn::Visibility::Restricted(restricted)
            if restricted.in_token.is_some() || !restricted.path.is_ident("crate") =>
        {
            Reachable::Restricted(range.start, range.end)
        }
        _ => Reachable::Already,
    };
    Ok((format!("{text} "), reachable))
}

/// Picks the kept copy of one crate-and-cfg partition and replaces every copy it can.
fn plan_partition(
    state: &RepositoryState,
    twins: &[Twin],
    mut partition: Vec<(usize, Site)>,
    kept: &mut Vec<Value>,
) -> Option<Family> {
    partition.sort_by(|left, right| place_order(twins, left.0, right.0));
    let words = match body_words(&twins[partition[0].0]) {
        Ok(words) => words,
        Err(reason) => {
            for (index, _) in &partition {
                kept.push(refusal_row(&twins[*index], &reason));
            }
            return None;
        }
    };
    let Some((keeper_at, verdicts)) = choose(twins, &partition, &words) else {
        for (index, site) in &partition {
            let twin = &twins[*index];
            let reason = match (stays(twin, site), &site.binding) {
                (Some(reason), _) => reason.to_owned(),
                (None, Some(bound)) => format!("stays: {bound}"),
                (None, None) if !twin.used => UNUSED.to_owned(),
                (None, None) => "no copy can stay for the others".to_owned(),
            };
            kept.push(row(twin, &reason));
        }
        return None;
    };
    let (keeper, keeper_site) = (partition[keeper_at].0, &partition[keeper_at].1);
    let path = format!("{}::{}", keeper_site.place.path_text(), twins[keeper].label);
    let mut edits = BTreeMap::<String, Vec<ByteEdit>>::new();
    let mut removed = Vec::new();
    let mut by_name = keeper_site.scope.reads_traits_by_name();
    for (position, verdict) in verdicts {
        let (index, site) = &partition[position];
        let twin = &twins[*index];
        match verdict {
            Ok(()) => {
                by_name |= site.scope.reads_traits_by_name();
                edits
                    .entry(twin.file.clone())
                    .or_default()
                    .push(ByteEdit::new(
                        twin.leading,
                        twin.end,
                        import_text(site, &path),
                    ));
                removed.push((*index, path.clone()));
            }
            Err(refusal) if refusal.unproven => kept.push(refusal_row(twin, &refusal.reason)),
            Err(refusal) => kept.push(row(twin, &refusal.reason)),
        }
    }
    if removed.is_empty() {
        return None;
    }
    if let Some(edit) = widen(&twins[keeper], keeper_site.reachable) {
        edits
            .entry(twins[keeper].file.clone())
            .or_default()
            .push(edit);
    }
    if !family_parses(state, &edits) {
        kept.push(row(&twins[keeper], "the edit does not parse"));
        return None;
    }
    kept.push(row(&twins[keeper], "kept as the remaining copy"));
    Some(Family {
        keeper,
        removed,
        edits,
        methods: words.methods && by_name,
    })
}

type Verdicts = Vec<(usize, Result<(), Refusal>)>;

/// The first used copy, by place, that at least one other copy can be replaced by; else the
/// first used copy that may stay at all, so its refusals explain why nothing was planned. Only
/// used copies are kept, so a family with a single used copy leaves the unused ones to
/// `remove_duplicates`.
///
/// An attribute that binds a copy (`#[test]`, an attribute macro) can make it exist only in
/// some builds or rewrite its body, so such a copy is never the one the others import.
fn choose(twins: &[Twin], partition: &[(usize, Site)], words: &Words) -> Option<(usize, Verdicts)> {
    let mut fallback = None;
    for (position, (index, site)) in partition.iter().enumerate() {
        let twin = &twins[*index];
        if !twin.used || stays(twin, site).is_some() || site.binding.is_some() {
            continue;
        }
        let verdicts = partition
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != position)
            .map(|(other, (other_index, other_site))| {
                (
                    other,
                    replaceable(
                        (&twins[*index], site),
                        (&twins[*other_index], other_site),
                        words,
                    ),
                )
            })
            .collect::<Vec<_>>();
        if verdicts.iter().any(|(_, verdict)| verdict.is_ok()) {
            return Some((position, verdicts));
        }
        if fallback.is_none() {
            fallback = Some((position, verdicts));
        }
    }
    fallback
}

/// Whether `other` may become an import of `keeper`.
fn replaceable(
    (keeper, keeper_site): (&Twin, &Site),
    (other, other_site): (&Twin, &Site),
    words: &Words,
) -> Result<(), Refusal> {
    let refuse = |reason: String, unproven: bool| Err(Refusal { reason, unproven });
    if let Some(reason) = stays(other, other_site) {
        return refuse(reason.to_owned(), false);
    }
    if let Some(reason) = &other_site.binding {
        return refuse(format!("stays: {reason}"), false);
    }
    if !other.used {
        return refuse(UNUSED.to_owned(), false);
    }
    if let Some(reason) = keeper_site.place.hidden_from(other_site.scope.path()) {
        return refuse(
            format!(
                "the kept copy in {} is out of reach here: {reason}",
                keeper.file
            ),
            true,
        );
    }
    if let Some(reason) =
        rust_scope::disagreement(&keeper_site.scope, &other_site.scope, words, &keeper.label)
    {
        return refuse(
            format!("the kept body would mean something else here: {reason}"),
            true,
        );
    }
    Ok(())
}

/// Why a copy may be neither kept for the others nor replaced: another crate may call it, or
/// its body can load code dynamically.
fn stays(twin: &Twin, site: &Site) -> Option<&'static str> {
    if site.exported {
        return Some(EXPORTED);
    }
    twin.blocked
}

/// The names a copy's text reads, with its parameters and generics bound.
fn body_words(twin: &Twin) -> Result<Words, String> {
    let function = syn::parse_str::<syn::ItemFn>(&twin.text)
        .map_err(|_| "the declaration does not parse on its own".to_owned())?;
    let mut words = rust_scope::words(&twin.file, &twin.text);
    words
        .bound
        .extend(rust_scope::signature_names(&function.sig));
    Ok(words)
}

/// `#[cfg(..)]` lines, then `use path;` with the replaced copy's visibility.
fn import_text(site: &Site, path: &str) -> String {
    let mut text = String::new();
    for line in &site.cfg_lines {
        text.push_str(line);
        text.push_str(site.newline);
        text.push_str(&site.indent);
    }
    text.push_str(&site.visibility);
    text.push_str("use ");
    text.push_str(path);
    text.push(';');
    text
}

/// Makes the kept copy `pub(crate)` unless it already is at least that.
fn widen(keeper: &Twin, reachable: Reachable) -> Option<ByteEdit> {
    match reachable {
        Reachable::Already => None,
        Reachable::Private => Some(ByteEdit::new(keeper.start, keeper.start, "pub(crate) ")),
        Reachable::Restricted(start, end) => Some(ByteEdit::new(start, end, "pub(crate)")),
    }
}

fn family_parses(state: &RepositoryState, edits: &BTreeMap<String, Vec<ByteEdit>>) -> bool {
    for (file, file_edits) in edits {
        let Some(source) = read_source(state.root(), file) else {
            return false;
        };
        let Some(rewritten) = edits::rewrite(&source, file_edits) else {
            return false;
        };
        if !edits::parses(file, &rewritten) {
            return false;
        }
    }
    true
}

fn accepting(
    state: &RepositoryState,
    twins: &[Twin],
    families: Vec<Family>,
    kept: &mut Vec<Value>,
) -> Vec<Family> {
    let mut accepted: Vec<Family> = Vec::new();
    for family in families {
        let mut trial = accepted.clone();
        trial.push(family);
        if family_parses(state, &by_file(&trial)) {
            accepted = trial;
        } else if let Some(last) = trial.last() {
            kept.push(row(&twins[last.keeper], "the edit does not parse"));
        }
    }
    accepted
}

fn by_file(families: &[Family]) -> BTreeMap<String, Vec<ByteEdit>> {
    let mut by_file = BTreeMap::<String, Vec<ByteEdit>>::new();
    for family in families {
        for (file, edits) in &family.edits {
            by_file
                .entry(file.clone())
                .or_default()
                .extend(edits.iter().cloned());
        }
    }
    by_file
}

fn plan_for(state: &RepositoryState, families: &[Family]) -> Result<Value, Value> {
    let mut builder = PlanBuilder::new("extract_duplicate");
    for (file, edits) in by_file(families) {
        let Some(source) = read_source(state.root(), &file) else {
            return Err(super::stale_graph(&file));
        };
        builder = edits::push_edits(builder, &file, &source, &edits)?;
    }
    Ok(builder.build())
}

fn method_hints(twins: &[Twin], kept: &mut Vec<Value>) {
    let mut grouped = BTreeMap::<&str, Vec<usize>>::new();
    for (index, twin) in twins.iter().enumerate() {
        if twin.kind == "method" {
            grouped.entry(twin.text.as_str()).or_default().push(index);
        }
    }
    for members in grouped.values() {
        if members.len() < 2 || kept.len() >= 40 {
            continue;
        }
        kept.push(row(&twins[members[0]], METHODS));
    }
}

fn place_order(twins: &[Twin], left: usize, right: usize) -> std::cmp::Ordering {
    (&twins[left].file, twins[left].line, &twins[left].id).cmp(&(
        &twins[right].file,
        twins[right].line,
        &twins[right].id,
    ))
}

fn row(twin: &Twin, reason: &str) -> Value {
    json!({
        "id": twin.id,
        "symbol": twin.label,
        "kind": twin.kind,
        "file": twin.file,
        "line": twin.line,
        "reason": reason,
    })
}

/// A row for a copy kept because the plan could not show replacing it keeps behaviour.
fn refusal_row(twin: &Twin, reason: &str) -> Value {
    json!({
        "id": twin.id,
        "symbol": twin.label,
        "kind": twin.kind,
        "file": twin.file,
        "line": twin.line,
        "reason": reason,
        "unproven": true,
    })
}

#[cfg(test)]
mod tests {
    use super::extract_duplicate;
    use crate::test_support::{fixture_repository, fixture_state, remove_fixture_path};
    use blazingly_json::{Value, json};

    const MANIFEST: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );

    fn answer_for(name: &str, files: &[(&str, &str)], arguments: &Value) -> Value {
        let root = fixture_repository(name, files);
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let answer = extract_duplicate(engine.state(), arguments);
        remove_fixture_path(&root);
        answer
    }

    #[test]
    fn a_repository_without_used_copies_plans_nothing() {
        let state = fixture_state();
        let answer = extract_duplicate(&state, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
    }

    #[test]
    fn a_non_string_symbol_is_invalid_args() {
        let state = fixture_state();
        let answer = extract_duplicate(&state, &json!({"symbol": 1}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("INVALID_ARGS")
        );
    }

    #[test]
    fn copies_under_different_cfg_attributes_stay_apart() {
        let body = "fn pick() -> u32 {\n    1\n}\n";
        let answer = answer_for(
            "dup-cfg",
            &[
                MANIFEST,
                ("src/lib.rs", "pub mod a;\npub mod b;\n"),
                (
                    "src/a.rs",
                    &format!("#[cfg(unix)]\n{body}\npub fn run() -> u32 {{\n    pick()\n}}\n"),
                ),
                (
                    "src/b.rs",
                    &format!("#[cfg(windows)]\n{body}\npub fn run() -> u32 {{\n    pick()\n}}\n"),
                ),
            ],
            &json!({}),
        );
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
        assert!(format!("{answer:?}").contains("another cfg"), "{answer:?}");
    }

    #[test]
    fn a_copy_an_attribute_binds_is_neither_kept_nor_replaced() {
        let body = "fn probe() {\n    assert_eq!(1 + 1, 2);\n}\n";
        let caller = |name: &str| format!("\npub fn {name}() {{\n    probe();\n}}\n");
        for (name, bound, plain) in [("dup-bound-first", "a", "b"), ("dup-bound-last", "b", "a")] {
            let bound_file = format!("src/{bound}.rs");
            let plain_file = format!("src/{plain}.rs");
            let bound_text = format!("#[tracing::instrument]\n{body}{}", caller("run_bound"));
            let plain_text = format!("{body}{}", caller("run_plain"));
            let answer = answer_for(
                name,
                &[
                    MANIFEST,
                    ("src/lib.rs", "pub mod a;\npub mod b;\n"),
                    (&bound_file, &bound_text),
                    (&plain_file, &plain_text),
                ],
                &json!({}),
            );
            assert!(answer.get("plan").is_none(), "{answer:?}");
            assert!(
                format!("{answer:?}").contains("tracing::instrument"),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn a_family_with_one_used_copy_says_why_nothing_moves() {
        let body = "fn copy() -> u32 {\n    1 + 2\n}\n";
        let files = [
            MANIFEST,
            ("src/lib.rs", "pub mod extra;\npub mod kept;\n"),
            (
                "src/kept.rs",
                &format!("{body}\npub fn run() -> u32 {{\n    copy()\n}}\n"),
            ),
            ("src/extra.rs", body),
        ];
        let answer = answer_for("dup-lone", &files, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
        let kept = answer
            .get("kept")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            kept.iter().any(|row| {
                row.get("file").and_then(Value::as_str) == Some("src/extra.rs")
                    && row
                        .get("reason")
                        .and_then(Value::as_str)
                        .is_some_and(|reason| reason.contains("remove_duplicates"))
            }),
            "{answer:?}"
        );
    }

    const PUB_TWICE: &str =
        "pub fn twice(x: u32) -> u32 {\n    x * 2\n}\n\npub fn run() -> u32 {\n    twice(3)\n}\n";

    /// `alpha` and `beta` each with a used `pub fn twice`, declared by `root` (`src/lib.rs` or
    /// `src/main.rs`) as `declarations`.
    fn pub_twins(name: &str, root: &str, declarations: &str) -> Value {
        answer_for(
            name,
            &[
                MANIFEST,
                (root, declarations),
                ("src/alpha.rs", PUB_TWICE),
                ("src/beta.rs", PUB_TWICE),
            ],
            &json!({}),
        )
    }

    fn says_exported(answer: &Value) -> bool {
        answer.get("plan").is_none() && format!("{answer:?}").contains(super::EXPORTED)
    }

    #[test]
    fn pub_copies_no_other_crate_can_reach_are_shared() {
        for (name, root, declarations) in [
            ("dup-pub-private", "src/lib.rs", "mod alpha;\nmod beta;\n"),
            (
                "dup-pub-crate",
                "src/lib.rs",
                "pub(crate) mod alpha;\npub(crate) mod beta;\n",
            ),
            (
                "dup-pub-binary",
                "src/main.rs",
                "pub mod alpha;\npub mod beta;\n\nfn main() {}\n",
            ),
            (
                "dup-pub-private-crlf",
                "src/lib.rs",
                "mod alpha;\r\nmod beta;\r\n\r\npub use alpha::run;\r\n",
            ),
        ] {
            let answer = pub_twins(name, root, declarations);
            assert_eq!(
                answer.get("status").and_then(Value::as_str),
                Some("PLANNED"),
                "{name}: {answer:?}"
            );
            assert!(
                format!("{:?}", answer.get("plan")).contains("pub use crate::alpha::twice;"),
                "{name}: {answer:?}"
            );
        }
    }

    #[test]
    fn pub_copies_another_crate_may_reach_stay() {
        for (name, declarations) in [
            ("dup-pub-path", "pub mod alpha;\npub mod beta;\n"),
            (
                "dup-pub-reexported",
                "mod alpha;\nmod beta;\n\npub use beta::twice;\n",
            ),
            (
                "dup-pub-renamed",
                "mod alpha;\nmod beta;\n\npub use self::beta::{twice as double, run};\n",
            ),
            (
                "dup-pub-glob",
                "mod alpha;\nmod beta;\n\npub use beta::*;\n",
            ),
            (
                "dup-pub-macro",
                "macro_rules! expose {\n    () => {\n        pub use beta::twice;\n    };\n}\n\nmod alpha;\nmod beta;\n\nexpose!();\n",
            ),
        ] {
            let answer = pub_twins(name, "src/lib.rs", declarations);
            assert!(says_exported(&answer), "{name}: {answer:?}");
        }
        // `beta` is a `pub` module inside the private `outer`, and the library re-exports it.
        for (name, root) in [
            ("dup-pub-module", "mod outer;\n\npub use outer::beta;\n"),
            (
                "dup-pub-module-self",
                "mod outer;\n\npub use outer::{beta::{self}};\n",
            ),
        ] {
            let answer = answer_for(
                name,
                &[
                    MANIFEST,
                    ("src/lib.rs", root),
                    ("src/outer.rs", "pub mod alpha;\npub mod beta;\n"),
                    ("src/outer/alpha.rs", PUB_TWICE),
                    ("src/outer/beta.rs", PUB_TWICE),
                ],
                &json!({}),
            );
            assert!(says_exported(&answer), "{name}: {answer:?}");
        }
        // Re-exporting the private `outer`'s `alpha` leaves `beta`'s copy out of reach: only
        // `alpha`'s is exported, and an exported copy is neither kept nor replaced.
        let answer = answer_for(
            "dup-pub-module-other",
            &[
                MANIFEST,
                ("src/lib.rs", "mod outer;\n\npub use outer::alpha;\n"),
                ("src/outer.rs", "pub mod alpha;\npub mod beta;\n"),
                ("src/outer/alpha.rs", PUB_TWICE),
                ("src/outer/beta.rs", PUB_TWICE),
            ],
            &json!({}),
        );
        let exported = answer
            .get("kept")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|row| row.get("reason").and_then(Value::as_str) == Some(super::EXPORTED))
            .filter_map(|row| row.get("file").and_then(Value::as_str))
            .collect::<Vec<_>>();
        assert_eq!(exported, ["src/outer/alpha.rs"], "{answer:?}");
    }

    #[test]
    fn copies_whose_qualifiers_differ_are_not_one_family() {
        let body = "twice(x: u32) -> u32 {\n    x * 2\n}\n";
        for (name, alpha, beta) in [
            ("dup-const-plain", "const fn", "fn"),
            ("dup-plain-const", "fn", "const fn"),
            ("dup-unsafe-plain", "unsafe fn", "fn"),
            ("dup-async-plain", "async fn", "fn"),
            ("dup-extern-plain", "extern \"C\" fn", "fn"),
        ] {
            let user = |qualifiers: &str| {
                if qualifiers.starts_with("async") {
                    "pub async fn run() -> u32 {\n    twice(2).await\n}\n"
                } else if qualifiers.starts_with("unsafe") {
                    "pub fn run() -> u32 {\n    unsafe { twice(2) }\n}\n"
                } else if qualifiers.starts_with("const") {
                    "pub const RUN: u32 = twice(2);\n"
                } else {
                    "pub fn run() -> u32 {\n    twice(2)\n}\n"
                }
            };
            let files = [
                MANIFEST,
                ("src/lib.rs", "pub mod alpha;\npub mod beta;\n"),
                ("src/alpha.rs", &format!("{alpha} {body}\n{}", user(alpha))),
                ("src/beta.rs", &format!("{beta} {body}\n{}", user(beta))),
            ];
            let answer = answer_for(name, &files, &json!({}));
            assert_eq!(
                answer.get("status").and_then(Value::as_str),
                Some("NO_EDITS"),
                "{name}: {answer:?}"
            );
        }
    }

    #[test]
    fn a_family_whose_copies_are_all_used_is_planned_as_imports_of_the_first() {
        let body = "pub(super) fn shout(s: &str) -> String {\n    s.to_uppercase()\n}\n";
        let caller =
            |name: &str| format!("\npub fn {name}(s: &str) -> String {{\n    shout(s)\n}}\n");
        let files = [
            MANIFEST,
            ("src/lib.rs", "mod fx;\n"),
            ("src/fx/mod.rs", "pub mod alpha;\npub mod beta;\n"),
            (
                "src/fx/alpha.rs",
                &format!("{body}{}", caller("alpha_shout")),
            ),
            ("src/fx/beta.rs", &format!("{body}{}", caller("beta_shout"))),
        ];
        let answer = answer_for("dup-pair", &files, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("PLANNED"),
            "{answer:?}"
        );
        let plan = format!("{:?}", answer.get("plan"));
        assert!(
            plan.contains("pub(super) use crate::fx::alpha::shout;"),
            "{plan}"
        );
    }
}
