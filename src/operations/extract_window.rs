//! Plan extraction of a repeated straight-line window.
//!
//! The window is a run of statements inside a Rust function, at least four lines, and not the
//! whole function. Two copies must match byte for byte, compile into the same crate, and sit
//! under the same `cfg`: copies under different `cfg` attributes are planned per `cfg`. The plan
//! is not written here, and it refuses rather than guesses:
//!
//! * a value the window defines is returned whenever later code in the function may read it —
//!   a macro argument (`vec![total]`, `assert_eq!(total, ..)`) or a format capture (`"{total}"`)
//!   counts — so a shadowing binding is never silently dropped;
//! * a binding from outside the window is passed by value when it is `Copy` or dead after the
//!   window, by `&` or `&mut` when the function reads it afterwards (`&mut` when it is declared
//!   `mut` and the window calls methods on it), and the window stays when that is not enough;
//! * a free name with no written type, a type that names the function's generics, lifetimes or
//!   `Self`, an item declared inside the function, a `self` read, and a borrowed output keep the
//!   window;
//! * the helper goes at the end of the first copy's file. Every other copy's module must reach
//!   it, and every name in the window must mean the same item there as in the helper's module.

use super::edits::{self, ByteEdit};
use super::rust_scope::{self, Place, Scope};
use super::rust_type::render_type;
use crate::evidence::read_source;
use crate::plan::PlanBuilder;
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use weavatrix_rust::{NodeKind, RepositoryState};

const MAX_WINDOWS: usize = 200;
const NEXT: &str = "apply with apply_edit_plan (preview -> confirm).";
/// How many kept rows an unscoped answer lists before it only counts them.
const KEPT_LISTED: usize = 20;
/// Reasons that put a window outside this tool's shape; every other reason is a proof gap.
const OUT_OF_SHAPE: [&str; 7] = [
    "the window is not straight-line",
    "the window leaves the function",
    "the window reads self",
    "the window is not repeated",
    "cfg-split copies stay separate",
    "the span overlaps another copy",
    "the edit does not parse",
];
const UNTYPED: &str = "a binding has no written type";
/// Types whose values are copied, never moved or mutated through a call.
const COPY_TYPES: [&str; 18] = [
    "bool", "char", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128",
    "isize", "f32", "f64", "()", "&str",
];

struct Piece {
    start: usize,
    end: usize,
    text: String,
    stmt: syn::Stmt,
}

struct Fun {
    file: String,
    name: String,
    cfg: String,
    source: String,
    signature: syn::Signature,
    /// Type and const parameters of the function and its `impl`, and lifetimes as `'a`.
    generics: BTreeSet<String>,
    /// Names of the items the body declares; a helper outside the function cannot see them.
    body_items: BTreeSet<String>,
    /// Whether the body has a `use`, `extern crate` or macro item, which may bring names —
    /// trait methods included — into scope.
    body_uses: bool,
    stmts: Vec<Piece>,
}

/// A file's module, for a helper placed in it or a call made from it.
struct Module {
    place: Place,
    scope: Scope,
}

#[derive(Clone)]
struct Site {
    fun: usize,
    from: usize,
    to: usize,
}

/// A binding from outside the window: its written type and whether it is declared `mut`.
struct Outer {
    ty: Option<String>,
    mutable: bool,
}

/// How the window touches one outside binding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// Read as a value: `x + 1`, `let y: T = x;`, an argument.
    Value,
    /// A method receiver, directly or through fields: `x.len()`, `x.inner.push(1)`.
    Receiver,
    /// A field or element read: `x.width`, `x[0]`.
    Place,
    /// Borrowed: `&x`, `&mut x`.
    Borrow,
}

/// How a binding crosses into the helper.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Value,
    /// By value into a `mut` parameter: the window mutates it and nothing reads it afterwards.
    ValueMut,
    Shared,
    Exclusive,
}

#[derive(Clone, PartialEq, Eq)]
struct Param {
    name: String,
    ty: String,
    pass: Pass,
}

#[derive(Clone, PartialEq, Eq)]
struct Output {
    name: String,
    ty: String,
    mutable: bool,
}

#[derive(PartialEq, Eq)]
struct Facts {
    params: Vec<Param>,
    outputs: Vec<Output>,
}

#[derive(Clone)]
struct Window {
    helper_file: String,
    helper: String,
    edits: BTreeMap<String, Vec<ByteEdit>>,
    sites: usize,
}

pub(super) fn extract_window(state: &RepositoryState, arguments: &Value) -> Value {
    let focus = match focus(state, arguments) {
        Ok(focus) => focus,
        Err(refusal) => return refusal,
    };
    let (funs, modules) = functions(state);
    let mut kept = Vec::new();
    let mut windows = Vec::new();
    let mut taken = BTreeMap::<String, BTreeSet<String>>::new();
    for (text, sites) in runs(&funs) {
        let partitions = by_cfg(&funs, &sites);
        let split = partitions.len() > 1;
        for group in partitions {
            if let Some((file, name)) = focus.as_ref()
                && !group
                    .iter()
                    .any(|site| funs[site.fun].file == *file && funs[site.fun].name == *name)
            {
                continue;
            }
            let outcome = if split && unique_sites(&group) < 2 {
                Err("cfg-split copies stay separate".to_owned())
            } else {
                prepare(state, &funs, &modules, &text, &group, &mut taken)
            };
            match outcome {
                Ok(window) => windows.push(window),
                Err(reason) => {
                    if let Some(site) = group.first() {
                        kept.push(site_row(&funs[site.fun], site, &reason));
                    }
                }
            }
            if windows.len() > MAX_WINDOWS {
                return json!({
                    "status": "BLOCKED",
                    "reason": format!(
                        "{MAX_WINDOWS} is the window cap; narrow the call with symbol. Nothing was planned."
                    ),
                });
            }
        }
    }
    let windows = accepting(state, windows, &mut kept);
    if windows.is_empty() {
        return nothing_planned(focus.is_some(), kept);
    }
    let plan = match plan_for(state, &windows) {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    let extracted = windows
        .iter()
        .map(|window| {
            json!({
                "helper": window.helper,
                "file": window.helper_file,
                "sites": window.sites,
            })
        })
        .collect::<Vec<_>>();
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": "PARTIAL",
        "extracted": extracted,
        "plan": plan,
        "warnings": ["EXPLICIT_TYPES_ONLY"],
        "next": NEXT,
    });
    report_kept(&mut answer, kept, focus.is_some());
    answer
}

/// `NO_EDITS`, or `UNPROVEN` when the selected function's window stayed for want of proof.
fn nothing_planned(focused: bool, kept: Vec<Value>) -> Value {
    let unproven = kept
        .iter()
        .find(|row| row.get("unproven").and_then(Value::as_bool) == Some(true))
        .and_then(|row| row.get("reason").and_then(Value::as_str))
        .map(str::to_owned);
    let mut answer = match unproven {
        Some(reason) if focused => json!({"status": "UNPROVEN", "reason": reason}),
        _ => json!({
            "status": "NO_EDITS",
            "reason": "no repeated straight-line window that every copy can share unchanged",
        }),
    };
    report_kept(&mut answer, kept, focused);
    answer
}

/// Adds the kept rows: all of them for a selected function, otherwise counts by reason and the
/// first few rows, so a repository-wide answer stays short.
fn report_kept(answer: &mut Value, kept: Vec<Value>, focused: bool) {
    let Value::Object(fields) = answer else {
        return;
    };
    if focused {
        fields.insert("kept".to_owned(), Value::Array(kept));
        return;
    }
    let mut by_reason = BTreeMap::<String, u64>::new();
    for row in &kept {
        let reason = row
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        *by_reason.entry(reason.to_owned()).or_default() += 1;
    }
    let count = kept.len();
    let listed = kept.into_iter().take(KEPT_LISTED).collect::<Vec<_>>();
    fields.insert("keptCount".to_owned(), Value::from(count));
    fields.insert(
        "keptByReason".to_owned(),
        Value::Object(
            by_reason
                .into_iter()
                .map(|(reason, count)| (reason, Value::from(count)))
                .collect(),
        ),
    );
    fields.insert("kept".to_owned(), Value::Array(listed));
}

fn focus(state: &RepositoryState, arguments: &Value) -> Result<Option<(String, String)>, Value> {
    let Some(value) = arguments.get("symbol") else {
        return Ok(None);
    };
    let Some(symbol) = value.as_str() else {
        return Err(super::invalid_args("extract_window", &["symbol"]));
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    let Some(node) = state.graph().node_at(index) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    if !matches!(node.kind, NodeKind::Function | NodeKind::Method) {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "extract_window reads a function or method",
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
    Ok(Some((
        span.file.clone(),
        node.label.trim_end_matches("()").to_owned(),
    )))
}

fn functions(state: &RepositoryState) -> (Vec<Fun>, BTreeMap<String, Option<Module>>) {
    let mut files = BTreeSet::new();
    for node in state.graph().nodes() {
        if let Some(span) = node.span.as_ref()
            && edits::is_rust(&span.file)
        {
            files.insert(span.file.clone());
        }
    }
    let mut found = Vec::new();
    let mut modules = BTreeMap::new();
    for file in files {
        let Some(source) = read_source(state.root(), &file) else {
            continue;
        };
        if !spans_match_source(&source) {
            continue;
        }
        let Ok(parsed) = syn::parse_file(&source) else {
            continue;
        };
        let module = rust_scope::file_place(state, &file).map(|place| Module {
            scope: Scope::of(place.path(), &parsed.items),
            place,
        });
        modules.insert(file.clone(), module);
        collect_items(&file, &source, &parsed.items, &mut found);
    }
    (found, modules)
}

fn spans_match_source(source: &str) -> bool {
    if source.starts_with('\u{feff}') {
        return false;
    }
    !source.starts_with("#!") || source.starts_with("#![")
}

/// Where a function was found: its file and the generics of its `impl`, if any.
struct Origin<'a> {
    file: &'a str,
    source: &'a str,
    outer_generics: BTreeSet<String>,
}

fn collect_items(file: &str, source: &str, items: &[syn::Item], found: &mut Vec<Fun>) {
    for item in items {
        match item {
            syn::Item::Fn(func) => {
                let origin = Origin {
                    file,
                    source,
                    outer_generics: BTreeSet::new(),
                };
                push_fun(&origin, &func.sig, &func.attrs, &func.block, found);
            }
            syn::Item::Impl(block) => {
                let origin = Origin {
                    file,
                    source,
                    outer_generics: generics_of(&block.generics),
                };
                for inner in &block.items {
                    if let syn::ImplItem::Fn(func) = inner {
                        push_fun(&origin, &func.sig, &func.attrs, &func.block, found);
                    }
                }
            }
            _ => {}
        }
    }
}

fn generics_of(generics: &syn::Generics) -> BTreeSet<String> {
    generics
        .params
        .iter()
        .map(|parameter| match parameter {
            syn::GenericParam::Type(item) => item.ident.to_string(),
            syn::GenericParam::Const(item) => item.ident.to_string(),
            syn::GenericParam::Lifetime(item) => format!("'{}", item.lifetime.ident),
        })
        .collect()
}

fn push_fun(
    origin: &Origin<'_>,
    signature: &syn::Signature,
    attrs: &[syn::Attribute],
    block: &syn::Block,
    found: &mut Vec<Fun>,
) {
    let source = origin.source;
    let Some(cfg) = cfg_text(source, attrs) else {
        return;
    };
    let mut stmts = Vec::new();
    let mut body_items = BTreeSet::new();
    let mut body_uses = false;
    for stmt in &block.stmts {
        if let syn::Stmt::Item(item) = stmt {
            match body_item(item) {
                BodyItem::Named(name) => {
                    body_items.insert(name);
                }
                BodyItem::Opaque => body_uses = true,
                BodyItem::Inert => {}
            }
        }
        let range = stmt.span().byte_range();
        if range.start > range.end || range.end > source.len() {
            return;
        }
        let Some(text) = source.get(range.clone()) else {
            return;
        };
        stmts.push(Piece {
            start: range.start,
            end: range.end,
            text: text.to_owned(),
            stmt: stmt.clone(),
        });
    }
    let mut generics = origin.outer_generics.clone();
    generics.extend(generics_of(&signature.generics));
    found.push(Fun {
        file: origin.file.to_owned(),
        name: signature.ident.to_string(),
        cfg,
        source: source.to_owned(),
        signature: signature.clone(),
        generics,
        body_items,
        body_uses,
        stmts,
    });
}

/// What an item inside a function body means for a helper outside it.
enum BodyItem {
    /// Declares this name, which only the body sees.
    Named(String),
    /// A `use`, an `extern crate` or a macro invocation: it may bring names (trait methods
    /// included) into the body's scope that cannot be listed.
    Opaque,
    /// An `impl`: it applies crate-wide, so a helper sees it too.
    Inert,
}

fn body_item(item: &syn::Item) -> BodyItem {
    let ident = match item {
        syn::Item::Const(item) => &item.ident,
        syn::Item::Enum(item) => &item.ident,
        syn::Item::Fn(item) => &item.sig.ident,
        syn::Item::Mod(item) => &item.ident,
        syn::Item::Static(item) => &item.ident,
        syn::Item::Struct(item) => &item.ident,
        syn::Item::Trait(item) => &item.ident,
        syn::Item::TraitAlias(item) => &item.ident,
        syn::Item::Type(item) => &item.ident,
        syn::Item::Union(item) => &item.ident,
        syn::Item::Macro(syn::ItemMacro {
            ident: Some(ident), ..
        }) => ident,
        syn::Item::Impl(_) => return BodyItem::Inert,
        _ => return BodyItem::Opaque,
    };
    BodyItem::Named(ident.to_string())
}

fn cfg_text(source: &str, attrs: &[syn::Attribute]) -> Option<String> {
    let mut parts = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("cfg") {
            continue;
        }
        let range = attr.span().byte_range();
        parts.push(source.get(range)?.to_owned());
    }
    Some(parts.join("\n"))
}

fn runs(funs: &[Fun]) -> BTreeMap<String, Vec<Site>> {
    let mut index = BTreeMap::<&str, Vec<(usize, usize)>>::new();
    for (fun_index, fun) in funs.iter().enumerate() {
        for (stmt_index, piece) in fun.stmts.iter().enumerate() {
            index
                .entry(piece.text.as_str())
                .or_default()
                .push((fun_index, stmt_index));
        }
    }
    let mut grouped = BTreeMap::<String, Vec<Site>>::new();
    for (left, fun) in funs.iter().enumerate() {
        for start in 0..fun.stmts.len() {
            let Some(hits) = index.get(fun.stmts[start].text.as_str()) else {
                continue;
            };
            for &(right, other) in hits {
                if right < left || (right == left && other <= start) {
                    continue;
                }
                extend_run(funs, left, start, right, other, &mut grouped);
            }
        }
    }
    grouped.retain(|_, sites| unique_sites(sites) >= 2);
    grouped
}

fn extend_run(
    funs: &[Fun],
    left: usize,
    start: usize,
    right: usize,
    other: usize,
    grouped: &mut BTreeMap<String, Vec<Site>>,
) {
    if start > 0
        && other > 0
        && funs[left].stmts[start - 1].text == funs[right].stmts[other - 1].text
    {
        return;
    }
    let mut length = 0_usize;
    while start.saturating_add(length) < funs[left].stmts.len()
        && other.saturating_add(length) < funs[right].stmts.len()
        && funs[left].stmts[start + length].text == funs[right].stmts[other + length].text
    {
        length += 1;
    }
    if !proper(&funs[left], start, length) || !proper(&funs[right], other, length) {
        return;
    }
    let left_text = window_text(&funs[left], start, length);
    let right_text = window_text(&funs[right], other, length);
    if left_text != right_text || line_count(&left_text) < 4 {
        return;
    }
    let sites = grouped.entry(left_text).or_default();
    sites.push(Site {
        fun: left,
        from: start,
        to: start.saturating_add(length),
    });
    sites.push(Site {
        fun: right,
        from: other,
        to: other.saturating_add(length),
    });
}

fn proper(fun: &Fun, from: usize, length: usize) -> bool {
    length > 0 && (from > 0 || from.saturating_add(length) < fun.stmts.len())
}

fn window_text(fun: &Fun, from: usize, length: usize) -> String {
    let start = fun.stmts[from].start;
    let end = fun.stmts[from.saturating_add(length).saturating_sub(1)].end;
    fun.source
        .get(start..end)
        .map(str::to_owned)
        .unwrap_or_default()
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.matches('\n').count().saturating_add(1)
    }
}

fn unique_sites(sites: &[Site]) -> usize {
    dedup(sites).len()
}

/// The copies of one window, grouped by the `cfg` attributes of their functions.
fn by_cfg(funs: &[Fun], sites: &[Site]) -> Vec<Vec<Site>> {
    let mut grouped = BTreeMap::<&str, Vec<Site>>::new();
    for site in dedup(sites) {
        grouped
            .entry(funs[site.fun].cfg.as_str())
            .or_default()
            .push(site);
    }
    grouped.into_values().collect()
}

fn prepare(
    state: &RepositoryState,
    funs: &[Fun],
    modules: &BTreeMap<String, Option<Module>>,
    text: &str,
    sites: &[Site],
    taken: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<Window, String> {
    let sites = dedup(sites);
    if sites.len() < 2 {
        return Err("the window is not repeated".to_owned());
    }
    if overlaps_itself(funs, &sites) {
        return Err("the span overlaps another copy".to_owned());
    }
    let mut facts = Vec::new();
    for site in &sites {
        facts.push(analyze(&funs[site.fun], site.from, site.to)?);
    }
    if facts.iter().any(|fact| *fact != facts[0]) {
        return Err(
            "the copies disagree on a binding's type or on how the helper must take it".to_owned(),
        );
    }
    let ordered = ordered(funs, &sites);
    let typed = typed_text(text, &facts[0]);
    for site in &ordered {
        foreign_names(&funs[site.fun], &typed)?;
    }
    let prefix = reachable(funs, modules, &ordered, &facts[0], &typed)?;
    build_window(
        state,
        funs,
        text,
        &ordered,
        &facts[0],
        prefix.as_deref(),
        taken,
    )
}

fn dedup(sites: &[Site]) -> Vec<Site> {
    let mut seen = BTreeSet::new();
    sites
        .iter()
        .filter(|site| seen.insert((site.fun, site.from, site.to)))
        .cloned()
        .collect()
}

fn ordered(funs: &[Fun], sites: &[Site]) -> Vec<Site> {
    let mut ordered = sites.to_vec();
    ordered.sort_by(|left, right| {
        (&funs[left.fun].file, funs[left.fun].stmts[left.from].start).cmp(&(
            &funs[right.fun].file,
            funs[right.fun].stmts[right.from].start,
        ))
    });
    ordered
}

fn overlaps_itself(funs: &[Fun], sites: &[Site]) -> bool {
    for (left, site) in sites.iter().enumerate() {
        let start = funs[site.fun].stmts[site.from].start;
        let end = funs[site.fun].stmts[site.to - 1].end;
        for other in sites.iter().skip(left + 1) {
            if site.fun != other.fun {
                continue;
            }
            let other_start = funs[other.fun].stmts[other.from].start;
            let other_end = funs[other.fun].stmts[other.to - 1].end;
            if start < other_end && other_start < end {
                return true;
            }
        }
    }
    false
}

/// The window text followed by the types the helper signature will spell.
fn typed_text(text: &str, facts: &Facts) -> String {
    let mut typed = text.to_owned();
    for ty in facts
        .params
        .iter()
        .map(|param| &param.ty)
        .chain(facts.outputs.iter().map(|output| &output.ty))
    {
        typed.push('\n');
        typed.push_str(ty);
    }
    typed
}

/// Refuses a window that names something only its function can see.
fn foreign_names(fun: &Fun, typed: &str) -> Result<(), String> {
    if fun.body_uses {
        return Err(format!(
            "`{}` declares a `use` or a macro item in its body, which a helper outside it would not see",
            fun.name
        ));
    }
    let code = crate::lexical::code_only(&fun.file, typed);
    for name in &fun.generics {
        let named = if name.starts_with('\'') {
            contains_lifetime(&code, name)
        } else {
            reads(&fun.file, typed, name)
        };
        if named {
            return Err(format!(
                "the window names `{name}`, a generic parameter of `{}`",
                fun.name
            ));
        }
    }
    for name in &fun.body_items {
        if reads(&fun.file, typed, name) {
            return Err(format!(
                "the window names `{name}`, which `{}` declares inside its body",
                fun.name
            ));
        }
    }
    if rust_scope::words(&fun.file, typed).relative {
        return Err("the window names `Self` or a `self::` / `super::` path".to_owned());
    }
    Ok(())
}

fn contains_lifetime(code: &str, lifetime: &str) -> bool {
    code.match_indices(lifetime).any(|(at, found)| {
        code[at + found.len()..]
            .chars()
            .next()
            .is_none_or(|next| !(next.is_alphanumeric() || next == '_'))
    })
}

/// Whether `text` has a code occurrence of `name` that is not a field, a method, or a later
/// path segment: a possible read of a binding or an item named so.
fn reads(file: &str, text: &str, name: &str) -> bool {
    crate::lexical::occurrences(file, text, name)
        .iter()
        .any(|found| found.context.is_code() && !member(text, found.start))
}

fn member(text: &str, start: usize) -> bool {
    let mut before = text
        .get(..start)
        .unwrap_or_default()
        .chars()
        .rev()
        .filter(|character| !character.is_whitespace());
    match (before.next(), before.next()) {
        (Some('.'), second) => second != Some('.'),
        (Some(':'), Some(':')) => true,
        _ => false,
    }
}

/// Checks every copy shares one crate with the helper's file, reaches it, and reads every name
/// in the window the way the helper's module does. Returns the path that names the helper's
/// module from the other files, or `None` when every copy is in the helper's file.
fn reachable(
    funs: &[Fun],
    modules: &BTreeMap<String, Option<Module>>,
    ordered: &[Site],
    facts: &Facts,
    typed: &str,
) -> Result<Option<String>, String> {
    let home_file = &funs[ordered[0].fun].file;
    if ordered.iter().all(|site| funs[site.fun].file == *home_file) {
        return Ok(None);
    }
    let Some(Some(home)) = modules.get(home_file) else {
        return Err(format!(
            "the crate or module path of {home_file} is not known"
        ));
    };
    let mut words = rust_scope::words(home_file, typed);
    words
        .bound
        .extend(facts.params.iter().map(|param| param.name.clone()));
    for site in ordered {
        let file = &funs[site.fun].file;
        if file == home_file {
            continue;
        }
        let Some(Some(module)) = modules.get(file) else {
            return Err(format!("the crate or module path of {file} is not known"));
        };
        if module.place.krate != home.place.krate {
            return Err(format!(
                "the copies compile into different crates (`{}` and `{}`)",
                home.place.krate, module.place.krate
            ));
        }
        if let Some(reason) = home.place.hidden_from(module.scope.path()) {
            return Err(format!(
                "a helper in {home_file} would be out of reach from {file}: {reason}"
            ));
        }
        if let Some(reason) = rust_scope::disagreement(&home.scope, &module.scope, &words, "") {
            return Err(format!(
                "the window would mean something else in the helper's module: {reason}"
            ));
        }
    }
    Ok(Some(home.place.path_text()))
}

fn analyze(fun: &Fun, from: usize, to: usize) -> Result<Facts, String> {
    let env = outer_bindings(fun, from);
    let mut walk = Walk {
        env: &env,
        introduced: Vec::new(),
        uses: BTreeMap::new(),
        order: Vec::new(),
    };
    for piece in fun.stmts.iter().take(to).skip(from) {
        walk.stmt(&piece.stmt)?;
    }
    let window_end = fun.stmts[to - 1].end;
    let body_end = fun.stmts.last().map_or(window_end, |piece| piece.end);
    let Some(later) = fun.source.get(window_end..body_end) else {
        return Err(
            "the code after the window could not be read, so its reads are unproven".to_owned(),
        );
    };
    let mut params = Vec::new();
    for name in &walk.order {
        let Some(outer) = env.get(name) else {
            return Err(UNTYPED.to_owned());
        };
        let Some(ty) = outer.ty.clone() else {
            return Err(UNTYPED.to_owned());
        };
        let uses = walk.uses.get(name).map_or(&[][..], Vec::as_slice);
        let pass = pass_for(
            name,
            &ty,
            outer.mutable,
            uses,
            reads(&fun.file, later, name),
        )?;
        params.push(Param {
            name: name.clone(),
            ty,
            pass,
        });
    }
    let mut outputs = Vec::new();
    for (name, ty, mutable) in &walk.introduced {
        if !reads(&fun.file, later, name) {
            continue;
        }
        let Some(ty) = ty else {
            return Err(format!(
                "`{name}` may be read after the window but has no written type"
            ));
        };
        if ty.starts_with('&') {
            return Err(format!(
                "`{name}` is a borrow read after the window; a helper cannot hand it back"
            ));
        }
        outputs.push(Output {
            name: name.clone(),
            ty: ty.clone(),
            mutable: *mutable,
        });
    }
    Ok(Facts { params, outputs })
}

/// The typed parameters and the simple `let` bindings before the window.
fn outer_bindings(fun: &Fun, from: usize) -> BTreeMap<String, Outer> {
    let mut env = BTreeMap::new();
    for input in &fun.signature.inputs {
        let syn::FnArg::Typed(typed) = input else {
            continue;
        };
        let Some((name, inner, mutable)) = binding(&typed.pat) else {
            continue;
        };
        env.insert(
            name,
            Outer {
                ty: render_type(&typed.ty).or(inner),
                mutable,
            },
        );
    }
    for piece in fun.stmts.iter().take(from) {
        if let Some((name, ty, mutable)) = simple_let(&piece.stmt) {
            env.insert(name, Outer { ty, mutable });
        }
    }
    env
}

/// How the helper must take `name`, or why no way is safe.
fn pass_for(
    name: &str,
    ty: &str,
    mutable: bool,
    uses: &[Use],
    read_later: bool,
) -> Result<Pass, String> {
    let mutating = mutable
        && uses
            .iter()
            .any(|how| matches!(how, Use::Receiver | Use::Borrow));
    if is_copy(ty) {
        return match (mutating, read_later) {
            (false, _) => Ok(Pass::Value),
            (true, false) => Ok(Pass::ValueMut),
            (true, true) => Err(format!(
                "the window may mutate `{name}` through a method or a borrow, and `{name}` is read after it"
            )),
        };
    }
    if ty.strip_prefix('&').is_some_and(reference_is_mut) {
        return Ok(Pass::Value);
    }
    if !read_later {
        return Ok(if mutable { Pass::ValueMut } else { Pass::Value });
    }
    if uses
        .iter()
        .all(|how| matches!(how, Use::Receiver | Use::Place))
    {
        return Ok(if mutable {
            Pass::Exclusive
        } else {
            Pass::Shared
        });
    }
    Err(format!(
        "ownership of `{name}` is unclear: it is read after the window, and the window moves or borrows it"
    ))
}

fn is_copy(ty: &str) -> bool {
    match ty.strip_prefix('&') {
        Some(rest) => !reference_is_mut(rest),
        None => COPY_TYPES.contains(&ty),
    }
}

/// Whether the text after a reference's `&` (`'a mut T`, `mut T`, `T`) is mutable.
fn reference_is_mut(rest: &str) -> bool {
    let rest = rest.trim_start();
    let rest = match rest.strip_prefix('\'') {
        Some(lifetime) => lifetime.split_once(' ').map_or("", |(_, tail)| tail),
        None => rest,
    };
    rest.trim_start().starts_with("mut ")
}

fn simple_let(stmt: &syn::Stmt) -> Option<(String, Option<String>, bool)> {
    let syn::Stmt::Local(local) = stmt else {
        return None;
    };
    if local
        .init
        .as_ref()
        .is_some_and(|init| init.diverge.is_some())
    {
        return None;
    }
    binding(&local.pat)
}

/// A plain binding pattern: its name, written type, and whether it is `mut`.
fn binding(pat: &syn::Pat) -> Option<(String, Option<String>, bool)> {
    match pat {
        syn::Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => {
            Some((ident.ident.to_string(), None, ident.mutability.is_some()))
        }
        syn::Pat::Type(typed) => {
            let (name, _, mutable) = binding(&typed.pat)?;
            Some((name, render_type(&typed.ty), mutable))
        }
        _ => None,
    }
}

/// What a window reads from outside it and binds itself, statement by statement.
struct Walk<'a> {
    env: &'a BTreeMap<String, Outer>,
    introduced: Vec<(String, Option<String>, bool)>,
    uses: BTreeMap<String, Vec<Use>>,
    order: Vec<String>,
}

impl Walk<'_> {
    fn stmt(&mut self, stmt: &syn::Stmt) -> Result<(), String> {
        match stmt {
            syn::Stmt::Local(local) => {
                if local
                    .init
                    .as_ref()
                    .is_some_and(|init| init.diverge.is_some())
                {
                    return Err("the window leaves the function".to_owned());
                }
                if let Some(init) = &local.init {
                    self.expr(&init.expr, Use::Value)?;
                }
                let Some((name, ty, mutable)) = binding(&local.pat) else {
                    return Err("the window is not straight-line".to_owned());
                };
                if let Some(existing) = self.introduced.iter_mut().find(|item| item.0 == name) {
                    existing.1 = ty;
                    existing.2 = mutable;
                } else {
                    self.introduced.push((name, ty, mutable));
                }
                Ok(())
            }
            syn::Stmt::Expr(expr, _) => self.expr(expr, Use::Value),
            syn::Stmt::Item(_) | syn::Stmt::Macro(_) => {
                Err("the window is not straight-line".to_owned())
            }
        }
    }

    fn expr(&mut self, expr: &syn::Expr, how: Use) -> Result<(), String> {
        match expr {
            syn::Expr::Lit(_) => Ok(()),
            syn::Expr::Paren(inner) => self.expr(&inner.expr, how),
            syn::Expr::Reference(inner) => self.expr(&inner.expr, Use::Borrow),
            syn::Expr::Unary(inner) => self.expr(&inner.expr, Use::Value),
            syn::Expr::Cast(inner) => self.expr(&inner.expr, Use::Value),
            syn::Expr::Field(field) => {
                let base = if how == Use::Receiver {
                    Use::Receiver
                } else {
                    Use::Place
                };
                self.expr(&field.base, base)
            }
            syn::Expr::Path(path) => self.path(path, how),
            syn::Expr::Binary(binary) => {
                if assigns(&binary.op) {
                    self.outer_write(&binary.left)?;
                }
                self.expr(&binary.left, Use::Value)?;
                self.expr(&binary.right, Use::Value)
            }
            syn::Expr::Assign(assign) => {
                self.outer_write(&assign.left)?;
                self.expr(&assign.right, Use::Value)
            }
            syn::Expr::Index(index) => {
                self.expr(&index.expr, Use::Place)?;
                self.expr(&index.index, Use::Value)
            }
            syn::Expr::MethodCall(call) => {
                if is_self(&call.receiver) {
                    return Err("the window reads self".to_owned());
                }
                self.expr(&call.receiver, Use::Receiver)?;
                for argument in &call.args {
                    self.expr(argument, Use::Value)?;
                }
                Ok(())
            }
            syn::Expr::Tuple(tuple) => self.values(&tuple.elems),
            syn::Expr::Array(array) => self.values(&array.elems),
            syn::Expr::Repeat(repeat) => {
                self.expr(&repeat.expr, Use::Value)?;
                self.expr(&repeat.len, Use::Value)
            }
            syn::Expr::Return(_)
            | syn::Expr::Break(_)
            | syn::Expr::Continue(_)
            | syn::Expr::Yield(_)
            | syn::Expr::Await(_)
            | syn::Expr::Try(_) => Err("the window leaves the function".to_owned()),
            _ => Err("the window is not straight-line".to_owned()),
        }
    }

    fn values(
        &mut self,
        exprs: &syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
    ) -> Result<(), String> {
        for expr in exprs {
            self.expr(expr, Use::Value)?;
        }
        Ok(())
    }

    fn path(&mut self, path: &syn::ExprPath, how: Use) -> Result<(), String> {
        if path.qself.is_some() || path.path.segments.len() != 1 {
            return Err("the window is not straight-line".to_owned());
        }
        let Some(name) = path
            .path
            .segments
            .first()
            .map(|segment| segment.ident.to_string())
        else {
            return Err("the window is not straight-line".to_owned());
        };
        if name == "self" {
            return Err("the window reads self".to_owned());
        }
        if self.introduced.iter().any(|item| item.0 == name) {
            return Ok(());
        }
        match self.env.get(&name) {
            Some(outer) if outer.ty.is_some() => {
                if !self.uses.contains_key(&name) {
                    self.order.push(name.clone());
                }
                self.uses.entry(name).or_default().push(how);
                Ok(())
            }
            _ => Err(UNTYPED.to_owned()),
        }
    }

    fn outer_write(&self, left: &syn::Expr) -> Result<(), String> {
        let refused = || Err("the window writes a binding from outside".to_owned());
        let syn::Expr::Path(path) = left else {
            return refused();
        };
        if path.path.segments.len() != 1 {
            return refused();
        }
        let name = path
            .path
            .segments
            .first()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        if self.introduced.iter().any(|item| item.0 == name) {
            Ok(())
        } else {
            refused()
        }
    }
}

fn is_self(expr: &syn::Expr) -> bool {
    matches!(expr, syn::Expr::Path(path) if path.qself.is_none() && path.path.is_ident("self"))
}

const fn assigns(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::AddAssign(_)
            | syn::BinOp::SubAssign(_)
            | syn::BinOp::MulAssign(_)
            | syn::BinOp::DivAssign(_)
            | syn::BinOp::RemAssign(_)
            | syn::BinOp::BitXorAssign(_)
            | syn::BinOp::BitAndAssign(_)
            | syn::BinOp::BitOrAssign(_)
            | syn::BinOp::ShlAssign(_)
            | syn::BinOp::ShrAssign(_)
    )
}

fn build_window(
    state: &RepositoryState,
    funs: &[Fun],
    body: &str,
    ordered: &[Site],
    facts: &Facts,
    prefix: Option<&str>,
    taken: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<Window, String> {
    let helper_file = funs[ordered[0].fun].file.clone();
    let Some(source) = read_source(state.root(), &helper_file) else {
        return Err("the edit does not parse".to_owned());
    };
    let base = facts.outputs.first().map_or_else(
        || "shared_block".to_owned(),
        |output| format!("{}_block", output.name),
    );
    let files = ordered
        .iter()
        .map(|site| funs[site.fun].file.as_str())
        .collect::<BTreeSet<_>>();
    let reserved = taken.entry(helper_file.clone()).or_default();
    let helper = fresh_name(state, &files, &base, reserved)?;
    let mut edits = BTreeMap::<String, Vec<ByteEdit>>::new();
    for site in ordered {
        let fun = &funs[site.fun];
        let callee = match prefix {
            Some(path) if fun.file != helper_file => format!("{path}::{helper}"),
            _ => helper.clone(),
        };
        let start = fun.stmts[site.from].start;
        let end = fun.stmts[site.to - 1].end;
        edits
            .entry(fun.file.clone())
            .or_default()
            .push(ByteEdit::new(start, end, call_text(&callee, facts)));
    }
    let cfg = if funs[ordered[0].fun].cfg.is_empty() {
        String::new()
    } else {
        format!("{}\n", funs[ordered[0].fun].cfg)
    };
    edits
        .entry(helper_file.clone())
        .or_default()
        .push(ByteEdit::new(
            source.len(),
            source.len(),
            helper_text(&cfg, files.len() > 1, &helper, facts, body),
        ));
    if !files_parse(state, &edits) {
        return Err("the edit does not parse".to_owned());
    }
    reserved.insert(helper.clone());
    Ok(Window {
        helper_file,
        helper,
        edits,
        sites: ordered.len(),
    })
}

/// A helper name that no involved file uses and no other helper in this plan took.
fn fresh_name(
    state: &RepositoryState,
    files: &BTreeSet<&str>,
    base: &str,
    reserved: &BTreeSet<String>,
) -> Result<String, String> {
    let sources = files
        .iter()
        .filter_map(|file| read_source(state.root(), file).map(|source| (*file, source)))
        .collect::<Vec<_>>();
    if sources.len() != files.len() {
        return Err("a file with a copy is unreadable".to_owned());
    }
    let free = |name: &str| {
        !reserved.contains(name)
            && sources.iter().all(|(file, source)| {
                crate::lexical::occurrences(file, source, name)
                    .iter()
                    .all(|found| !found.context.is_code())
            })
    };
    if free(base) {
        return Ok(base.to_owned());
    }
    (2..40_u32)
        .map(|suffix| format!("{base}_{suffix}"))
        .find(|name| free(name))
        .ok_or_else(|| format!("no free helper name near `{base}`"))
}

fn call_text(callee: &str, facts: &Facts) -> String {
    let args = facts
        .params
        .iter()
        .map(|param| match param.pass {
            Pass::Value | Pass::ValueMut => param.name.clone(),
            Pass::Shared => format!("&{}", param.name),
            Pass::Exclusive => format!("&mut {}", param.name),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let call = format!("{callee}({args})");
    let bound = |output: &Output| {
        if output.mutable {
            format!("mut {}", output.name)
        } else {
            output.name.clone()
        }
    };
    match facts.outputs.as_slice() {
        [] => format!("{call};"),
        [one] => format!("let {} = {call};", bound(one)),
        many => {
            let names = many.iter().map(bound).collect::<Vec<_>>().join(", ");
            format!("let ({names}) = {call};")
        }
    }
}

fn helper_text(cfg: &str, public: bool, name: &str, facts: &Facts, body: &str) -> String {
    let visibility = if public { "pub(crate) " } else { "" };
    let args = facts
        .params
        .iter()
        .map(|param| match param.pass {
            Pass::Value => format!("{}: {}", param.name, param.ty),
            Pass::ValueMut => format!("mut {}: {}", param.name, param.ty),
            Pass::Shared => format!("{}: &{}", param.name, param.ty),
            Pass::Exclusive => format!("{}: &mut {}", param.name, param.ty),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let ret = match facts.outputs.as_slice() {
        [] => String::new(),
        [one] => format!(" -> {}", one.ty),
        many => {
            let types = many
                .iter()
                .map(|output| output.ty.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!(" -> ({types})")
        }
    };
    let tail = match facts.outputs.as_slice() {
        [] => String::new(),
        [one] => format!("\n    {}", one.name),
        many => {
            let names = many
                .iter()
                .map(|output| output.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("\n    ({names})")
        }
    };
    format!(
        "\n{cfg}{visibility}fn {name}({args}){ret} {{\n{}{tail}\n}}\n",
        indent_body(body)
    )
}

fn indent_body(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("    ");
        out.push_str(line.trim_start());
    }
    out
}

fn files_parse(state: &RepositoryState, edits: &BTreeMap<String, Vec<ByteEdit>>) -> bool {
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

fn accepting(state: &RepositoryState, windows: Vec<Window>, kept: &mut Vec<Value>) -> Vec<Window> {
    let mut accepted = Vec::new();
    for window in windows {
        let mut trial = accepted.clone();
        trial.push(window);
        if files_parse(state, &merged(&trial)) {
            accepted = trial;
        } else if let Some(last) = trial.last() {
            kept.push(json!({
                "symbol": last.helper,
                "file": last.helper_file,
                "reason": "the edit does not parse",
            }));
        }
    }
    accepted
}

/// Every window's edits by file; helpers appended at the same end of file are concatenated.
fn merged(windows: &[Window]) -> BTreeMap<String, Vec<ByteEdit>> {
    let mut by_file = BTreeMap::<String, Vec<ByteEdit>>::new();
    for window in windows {
        for (file, edits) in &window.edits {
            let slot = by_file.entry(file.clone()).or_default();
            for edit in edits {
                if let Some(existing) = slot.iter_mut().find(|item| {
                    item.start == edit.start && item.end == edit.end && item.start == item.end
                }) {
                    existing.after.push_str(&edit.after);
                } else {
                    slot.push(edit.clone());
                }
            }
        }
    }
    by_file
}

fn plan_for(state: &RepositoryState, windows: &[Window]) -> Result<Value, Value> {
    let mut builder = PlanBuilder::new("extract_window");
    for (file, edits) in merged(windows) {
        let Some(source) = read_source(state.root(), &file) else {
            return Err(super::stale_graph(&file));
        };
        builder = edits::push_edits(builder, &file, &source, &edits)?;
    }
    Ok(builder.build())
}

fn site_row(fun: &Fun, site: &Site, reason: &str) -> Value {
    let line = edits::position(&fun.source, fun.stmts[site.from].start).map_or(0, |(line, _)| line);
    let mut row = json!({
        "symbol": fun.name,
        "file": fun.file,
        "line": line,
        "reason": reason,
    });
    if !OUT_OF_SHAPE.contains(&reason)
        && let Value::Object(fields) = &mut row
    {
        fields.insert("unproven".to_owned(), Value::from(true));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::{Pass, Use, extract_window, pass_for};
    use crate::test_support::fixture_state;
    use blazingly_json::{Value, json};

    #[test]
    fn a_repository_without_a_window_plans_nothing() {
        let state = fixture_state();
        let answer = extract_window(&state, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
    }

    #[test]
    fn a_non_string_symbol_is_invalid_args() {
        let state = fixture_state();
        let answer = extract_window(&state, &json!({"symbol": 1}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("INVALID_ARGS")
        );
    }

    #[test]
    fn copy_values_pass_by_value_and_owned_values_read_later_pass_by_reference() {
        let value = pass_for("n", "u32", false, &[Use::Value], true);
        assert!(matches!(value, Ok(Pass::Value)));
        let shared = pass_for("name", "String", false, &[Use::Receiver], true);
        assert!(matches!(shared, Ok(Pass::Shared)));
        let exclusive = pass_for("buf", "String", true, &[Use::Receiver], true);
        assert!(matches!(exclusive, Ok(Pass::Exclusive)));
        let dead = pass_for("name", "String", false, &[Use::Value], false);
        assert!(matches!(dead, Ok(Pass::Value)));
        let moved = pass_for("name", "String", false, &[Use::Value], true);
        assert!(moved.is_err());
        let mutated_copy = pass_for("n", "u32", true, &[Use::Receiver], true);
        assert!(mutated_copy.is_err());
        let reference = pass_for("out", "&mut String", false, &[Use::Receiver], true);
        assert!(matches!(reference, Ok(Pass::Value)));
    }
}
