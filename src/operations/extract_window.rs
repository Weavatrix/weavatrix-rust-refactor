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
//! * a binding from outside the window is passed by value when it is `Copy`, or dead after the
//!   window and free of an observable `Drop`; by `&` or `&mut` when the function reads it
//!   afterwards, a borrow taken before the window may still point into it, or dropping it in the
//!   helper would run its `Drop` early (`&mut` when it is declared `mut` and the window calls
//!   methods on it); the window stays when none of these is safe — a field moved out of a
//!   binding read later, a value borrowed and moved;
//! * a binding the window creates and does not hand back must be free of an observable `Drop`
//!   (a guard would be released when the helper returns), and the function's tail expression is
//!   never part of a window;
//! * a binding with no written type — a parameter or `let` shadowed by a destructuring or
//!   `let .. else` pattern, or a name a macro statement may bind, counts — a type that names the
//!   function's generics, lifetimes or `Self`, an item declared inside the function, a `self`
//!   read, and a borrowed output keep the window; a name no binding in scope has is an item of
//!   the module (a constant, a static), which the helper names too;
//! * the helper carries the `cfg` of the function and of its `impl`, and goes at the end of the
//!   first copy's file that every other copy's module can reach, where every name in the window
//!   must mean the same item, and every trait a method call may resolve through must be in scope
//!   alike;
//! * the helper is `const fn` when a copy sits in a `const fn`, which may call nothing else, and
//!   `unsafe fn`, called inside `unsafe { .. }`, when every copy sits in an `unsafe fn`, whose
//!   body may read a union field or call `get_unchecked` without a block; a copy in a
//!   `#[target_feature]` function stays ([`helper_qualifiers`]). A window is a run of a function
//!   body's own statements: a `const` or `static` initializer, a `const { .. }` block and an item
//!   in a body are never part of one.
//!
//! A window kept for want of proof is marked `unproven`, and a call scoped to a function whose
//! window stays with one of those answers `UNPROVEN`. The plan is `COMPLETE` when `syn` parses
//! every edited file and every window that calls a method from a module other than the helper's
//! was compared through exactly the traits each module brings into scope. Whether an import
//! names a trait is read from its name, so when one of those modules imports a `lower_case` or
//! `UPPER_CASE` name from outside the standard library, taken for no trait by its case alone,
//! the plan is `PARTIAL`, warns `TRAIT_IMPORTS_MATCHED_BY_NAME`, and lists each such file under
//! `uncertainReferences` with what to check.

use super::edits::{self, ByteEdit};
use super::helper_qualifiers::{self, Enclosing, Qualifiers};
use super::name_net::{OpenPoints, TRAIT_IMPORTS_MATCHED_BY_NAME, trait_match_reference};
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
const OUT_OF_SHAPE: [&str; 8] = [
    "the window is not straight-line",
    "the window leaves the function",
    "the window reads self",
    "the window is not repeated",
    "cfg-split copies stay separate",
    "the span overlaps another copy",
    "the edit does not parse",
    helper_qualifiers::TARGET_FEATURE,
];
const UNTYPED: &str = "a binding has no written type";
/// Types whose values are copied, never moved or mutated through a call.
const COPY_TYPES: [&str; 18] = [
    "bool", "char", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128",
    "isize", "f32", "f64", "()", "&str",
];
/// Standard-library `Copy` types, as the module's imports resolve them.
const STD_COPY_TYPES: [&str; 14] = [
    "std::time::Duration",
    "core::time::Duration",
    "std::time::Instant",
    "std::time::SystemTime",
    "std::cmp::Ordering",
    "core::cmp::Ordering",
    "std::net::IpAddr",
    "std::net::Ipv4Addr",
    "std::net::Ipv6Addr",
    "std::net::SocketAddr",
    "core::net::IpAddr",
    "core::net::Ipv4Addr",
    "core::net::Ipv6Addr",
    "core::net::SocketAddr",
];
/// Standard-library owned types whose `Drop` only frees memory, so when it runs is not
/// observable. `prelude::String` is `String` resolved by no import or declaration.
const STD_OWNED_TYPES: [&str; 5] = [
    "prelude::String",
    "std::string::String",
    "alloc::string::String",
    "std::path::PathBuf",
    "std::ffi::OsString",
];
/// Standard macros that, as a statement, neither declare a binding nor leave a borrow alive.
const PLAIN_MACROS: [&str; 15] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "eprint",
    "eprintln",
    "format",
    "print",
    "println",
    "vec",
    "write",
    "writeln",
];

struct Piece {
    start: usize,
    end: usize,
    text: String,
    stmt: syn::Stmt,
    /// The function's tail expression: its value is the function's, so no window takes it.
    tail: bool,
}

struct Fun {
    file: String,
    name: String,
    cfg: String,
    source: String,
    signature: syn::Signature,
    /// Whether it is `const` or `unsafe`, or enables a target feature: what its body may do
    /// that a plain helper's may not.
    enclosing: Enclosing,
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
    /// A field read as a value where nothing shows it is `Copy`: `let name: String = x.name;`
    /// moves the field out.
    Part,
    /// A method receiver, directly or through fields: `x.len()`, `x.inner.push(1)`.
    Receiver,
    /// A field or element read that copies or compares: `x.width` in a `u32` `let`, `x[0]`.
    Place,
    /// Borrowed: `&x`, `&mut x`.
    Borrow,
}

/// What a binding's written type shows about moving and dropping it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `Copy`: a primitive, a shared reference, a known standard type.
    Copy,
    /// `&mut T`, which a call reborrows.
    ExclusiveRef,
    /// Owned, and dropping it has no observable effect: `String`.
    Inert,
    /// Anything else: it may have a `Drop` that matters.
    Opaque,
}

impl Kind {
    fn of(ty: &str, scope: Option<&Scope>) -> Self {
        if copy_type(ty, scope) {
            Self::Copy
        } else if ty.strip_prefix('&').is_some_and(reference_is_mut) {
            Self::ExclusiveRef
        } else if inert_type(ty, scope) {
            Self::Inert
        } else {
            Self::Opaque
        }
    }
}

/// What the analysis knows about one outside binding the window reads.
struct Crossing<'a> {
    name: &'a str,
    kind: Kind,
    mutable: bool,
    uses: &'a [Use],
    read_later: bool,
    borrowed_before: bool,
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
    /// The window calls a method, a copy sits in another module than the helper, and one of
    /// the modules imports a name that was taken for no trait by its case alone.
    traits_by_name: bool,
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
    let completeness = completeness(state, &windows);
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": completeness.label(),
        "extracted": extracted,
        "plan": plan,
        "warnings": completeness.warnings(),
        "next": NEXT,
    });
    let matched = trait_matches(&windows);
    if !matched.is_empty()
        && let Some(object) = answer.as_object_mut()
    {
        object.insert("uncertainReferences".to_owned(), Value::Array(matched));
    }
    report_kept(&mut answer, kept, focus.is_some());
    answer
}

/// The files whose window calls a method that now runs in a helper in another file: each one's
/// traits were matched with the helper file's by name ([`TRAIT_IMPORTS_MATCHED_BY_NAME`]).
fn trait_matches(windows: &[Window]) -> Vec<Value> {
    windows
        .iter()
        .filter(|window| window.traits_by_name)
        .flat_map(|window| {
            window
                .edits
                .keys()
                .filter(|file| **file != window.helper_file)
                .map(|file| trait_match_reference(file, None, &window.helper, &window.helper_file))
        })
        .collect()
}

/// The plan's completeness. Every extracted window already stands on its evidence: a written
/// type for every binding that crosses, a pass mode its uses prove, every name meaning the same
/// item where the helper goes. Open points: an edited file `syn` does not parse, and a window
/// that calls a method from another module than the helper's, where an import was taken for no
/// trait by its name alone. A window kept for want of proof is not one: it is not edited.
fn completeness(state: &RepositoryState, windows: &[Window]) -> OpenPoints {
    let mut completeness = OpenPoints::new();
    for (file, file_edits) in merged(windows) {
        match read_source(state.root(), &file)
            .and_then(|source| edits::rewrite(&source, &file_edits))
        {
            Some(rewritten) => completeness.syntax(&file, &rewritten),
            None => completeness.open(super::name_net::SYNTAX_CHECK_FAILED),
        };
    }
    completeness.open_if(
        windows.iter().any(|window| window.traits_by_name),
        TRAIT_IMPORTS_MATCHED_BY_NAME,
    );
    completeness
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
    let layout = rust_scope::Layout::new(state);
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
        let module = rust_scope::file_place(&layout, &file).map(|place| Module {
            scope: Scope::of(place.path(), &parsed.items).in_edition(layout.modern(&place)),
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

/// Where a function was found: its file, and the generics and `cfg` of its `impl`, if any.
struct Origin<'a> {
    file: &'a str,
    source: &'a str,
    outer_generics: BTreeSet<String>,
    outer_cfg: String,
}

fn collect_items(file: &str, source: &str, items: &[syn::Item], found: &mut Vec<Fun>) {
    for item in items {
        match item {
            syn::Item::Fn(func) => {
                let origin = Origin {
                    file,
                    source,
                    outer_generics: BTreeSet::new(),
                    outer_cfg: String::new(),
                };
                push_fun(&origin, &func.sig, &func.attrs, &func.block, found);
            }
            syn::Item::Impl(block) => {
                let Some(outer_cfg) = cfg_text(source, &block.attrs) else {
                    continue;
                };
                let origin = Origin {
                    file,
                    source,
                    outer_generics: generics_of(&block.generics),
                    outer_cfg,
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
    let Some(own_cfg) = cfg_text(source, attrs) else {
        return;
    };
    let cfg = [origin.outer_cfg.as_str(), own_cfg.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let mut stmts = Vec::new();
    let mut body_items = BTreeSet::new();
    let mut body_uses = false;
    let count = block.stmts.len();
    for (index, stmt) in block.stmts.iter().enumerate() {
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
            tail: index + 1 == count && yields_value(stmt),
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
        enclosing: Enclosing::of(signature, attrs),
        generics,
        body_items,
        body_uses,
        stmts,
    });
}

/// Whether a block's last statement is its value: an expression or a macro without `;`.
const fn yields_value(stmt: &syn::Stmt) -> bool {
    matches!(
        stmt,
        syn::Stmt::Expr(_, None)
            | syn::Stmt::Macro(syn::StmtMacro {
                semi_token: None,
                ..
            })
    )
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
            if piece.tail {
                continue;
            }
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
        && !funs[left].stmts[start + length].tail
        && !funs[right].stmts[other + length].tail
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
    let qualifiers =
        Qualifiers::of(sites.iter().map(|site| funs[site.fun].enclosing)).map_err(str::to_owned)?;
    let mut facts = Vec::new();
    let mut early_drop = None;
    for site in &sites {
        let fun = &funs[site.fun];
        let scope = modules
            .get(&fun.file)
            .and_then(Option::as_ref)
            .map(|module| &module.scope);
        let (fact, dropped) = analyze(fun, site.from, site.to, scope)?;
        facts.push(fact);
        early_drop = early_drop.or(dropped);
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
    let (helper_file, prefix) = placement(funs, modules, &ordered, &facts[0], &typed)?;
    if let Some(reason) = early_drop {
        return Err(reason);
    }
    let mut window = build_window(
        state,
        funs,
        text,
        &ordered,
        &facts[0],
        (&helper_file, prefix.as_deref(), qualifiers),
        taken,
    )?;
    // The traits of the modules were compared exactly unless one imports a name that was taken
    // for no trait by its case alone.
    window.traits_by_name &= ordered.iter().any(|site| {
        modules
            .get(&funs[site.fun].file)
            .and_then(Option::as_ref)
            .is_none_or(|module| module.scope.reads_traits_by_name())
    });
    Ok(window)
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

/// The file the helper goes into — the first copy's file every other copy can share it from —
/// and the path that names its module from the other files, or `None` when every copy is in
/// that file. When no file can host it, the first file's reason.
fn placement(
    funs: &[Fun],
    modules: &BTreeMap<String, Option<Module>>,
    ordered: &[Site],
    facts: &Facts,
    typed: &str,
) -> Result<(String, Option<String>), String> {
    let mut files = Vec::<&String>::new();
    for site in ordered {
        let file = &funs[site.fun].file;
        if !files.contains(&file) {
            files.push(file);
        }
    }
    if let [only] = files.as_slice() {
        return Ok(((*only).clone(), None));
    }
    let mut first_refusal = None;
    for home in files {
        match reachable(funs, modules, ordered, facts, typed, home) {
            Ok(prefix) => return Ok((home.clone(), Some(prefix))),
            Err(reason) => {
                first_refusal.get_or_insert(reason);
            }
        }
    }
    Err(first_refusal.unwrap_or_else(|| "the copies have no file in common".to_owned()))
}

/// Checks every copy shares one crate with `home_file`, reaches it, and reads every name in the
/// window the way its module does. Returns the path that names the helper's module.
fn reachable(
    funs: &[Fun],
    modules: &BTreeMap<String, Option<Module>>,
    ordered: &[Site],
    facts: &Facts,
    typed: &str,
    home_file: &str,
) -> Result<String, String> {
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
    Ok(home.place.path_text())
}

/// What crosses into and out of the helper for one copy, and why the helper would drop a value
/// the window creates earlier than the function did, if it would. That refusal is reported only
/// after the more specific ones (a generic, a name meaning another item).
fn analyze(
    fun: &Fun,
    from: usize,
    to: usize,
    scope: Option<&Scope>,
) -> Result<(Facts, Option<String>), String> {
    let env = outer_bindings(fun, from);
    let mut walk = Walk {
        env: &env,
        scope,
        introduced: Vec::new(),
        lets: Vec::new(),
        copies: BTreeMap::new(),
        uses: BTreeMap::new(),
        order: Vec::new(),
        copying: false,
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
        let crossing = Crossing {
            name,
            kind: Kind::of(&ty, scope),
            mutable: outer.mutable,
            uses: walk.uses.get(name).map_or(&[][..], Vec::as_slice),
            read_later: reads(&fun.file, later, name),
            borrowed_before: borrowed_before(fun, from, name, scope),
        };
        let pass = pass_for(&crossing)?;
        params.push(Param {
            name: name.clone(),
            ty,
            pass,
        });
    }
    let outputs = outputs(fun, &walk, later)?;
    let dropped = walk.dropped_in_helper(&outputs).err();
    Ok((Facts { params, outputs }, dropped))
}

/// The values the window defines that later code may read, which the helper returns.
fn outputs(fun: &Fun, walk: &Walk<'_>, later: &str) -> Result<Vec<Output>, String> {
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
    Ok(outputs)
}

/// Every binding in scope where the window starts: the typed parameters and the simple `let`s
/// before it with their written types. A name a destructuring or `let .. else` pattern binds,
/// or a macro statement may bind, is there without a type: it may no longer be the parameter or
/// `let` that wrote one, or it is no item. A name that is not here is no binding at all.
fn outer_bindings(fun: &Fun, from: usize) -> BTreeMap<String, Outer> {
    let mut env = BTreeMap::new();
    for input in &fun.signature.inputs {
        let syn::FnArg::Typed(typed) = input else {
            continue;
        };
        match binding(&typed.pat) {
            Some((name, inner, mutable)) => {
                let ty = render_type(&typed.ty).or(inner);
                env.insert(name, Outer { ty, mutable });
            }
            None => untyped(&typed.pat, &mut env),
        }
    }
    for piece in fun.stmts.iter().take(from) {
        match &piece.stmt {
            syn::Stmt::Local(local) => {
                if let Some((name, ty, mutable)) = simple_let(&piece.stmt) {
                    env.insert(name, Outer { ty, mutable });
                } else {
                    untyped(&local.pat, &mut env);
                }
            }
            syn::Stmt::Macro(statement) if !plain_macro(&statement.mac) => {
                let words = rust_scope::words(&fun.file, &piece.text);
                for name in words.free.iter().chain(words.bound.iter()) {
                    let outer = env.entry(name.clone()).or_insert(Outer {
                        ty: None,
                        mutable: false,
                    });
                    outer.ty = None;
                }
            }
            _ => {}
        }
    }
    env
}

/// Records every name `pattern` binds as a binding without a written type.
fn untyped(pattern: &syn::Pat, env: &mut BTreeMap<String, Outer>) {
    let mut names = BTreeSet::new();
    rust_scope::pattern_names(pattern, &mut names);
    for name in names {
        env.insert(
            name,
            Outer {
                ty: None,
                mutable: false,
            },
        );
    }
}

fn plain_macro(mac: &syn::Macro) -> bool {
    mac.path
        .get_ident()
        .is_some_and(|ident| PLAIN_MACROS.contains(&ident.to_string().as_str()))
}

/// Whether a statement before the window may have left a borrow of `name` alive: one that
/// mentions it and is not a `let` of an owned primitive or `String`, nor a printing macro. A
/// `let` that binds `name` again starts over.
fn borrowed_before(fun: &Fun, from: usize, name: &str, scope: Option<&Scope>) -> bool {
    let (Some(first), Some(window)) = (fun.stmts.first(), fun.stmts.get(from)) else {
        return true;
    };
    let Some(prefix) = fun.source.get(first.start..window.start) else {
        return true;
    };
    let mentions = crate::lexical::occurrences(&fun.file, prefix, name)
        .into_iter()
        .filter(|found| found.context.is_code() && !member(prefix, found.start))
        .map(|found| first.start + found.start)
        .collect::<Vec<_>>();
    let mut borrowed = false;
    for piece in fun.stmts.iter().take(from) {
        if mentions
            .iter()
            .any(|at| (piece.start..piece.end).contains(at))
            && !holds_no_borrow(&piece.stmt, scope)
        {
            borrowed = true;
        }
        if let syn::Stmt::Local(local) = &piece.stmt {
            let mut names = BTreeSet::new();
            rust_scope::pattern_names(&local.pat, &mut names);
            if names.contains(name) {
                borrowed = false;
            }
        }
    }
    borrowed
}

/// A statement whose result cannot hold a borrow: a `let` of an owned primitive or `String`, or
/// a printing or asserting macro.
fn holds_no_borrow(stmt: &syn::Stmt, scope: Option<&Scope>) -> bool {
    match stmt {
        syn::Stmt::Local(_) => simple_let(stmt)
            .and_then(|(_, ty, _)| ty)
            .is_some_and(|ty| !ty.starts_with('&') && inert_type(&ty, scope)),
        syn::Stmt::Macro(statement) => {
            statement.semi_token.is_some() && plain_macro(&statement.mac)
        }
        _ => false,
    }
}

/// How the helper must take a binding, or why no way is safe.
fn pass_for(crossing: &Crossing<'_>) -> Result<Pass, String> {
    let name = crossing.name;
    let has = |wanted: &[Use]| crossing.uses.iter().any(|how| wanted.contains(how));
    let mutating = crossing.mutable && has(&[Use::Receiver, Use::Borrow]);
    match crossing.kind {
        Kind::Copy => {
            return match (mutating, crossing.read_later) {
                (false, _) => Ok(Pass::Value),
                (true, false) => Ok(Pass::ValueMut),
                (true, true) => Err(format!(
                    "the window may mutate `{name}` through a method or a borrow, and `{name}` is read after it"
                )),
            };
        }
        Kind::ExclusiveRef => return Ok(Pass::Value),
        Kind::Inert | Kind::Opaque => {}
    }
    let shares = crossing
        .uses
        .iter()
        .all(|how| matches!(how, Use::Receiver | Use::Place));
    let by_reference = || {
        if crossing.mutable && has(&[Use::Receiver]) {
            Pass::Exclusive
        } else {
            Pass::Shared
        }
    };
    if crossing.read_later || crossing.borrowed_before {
        if !shares {
            return Err(format!(
                "ownership of `{name}` is unclear: it is read after the window or borrowed before it, and the window moves or borrows it"
            ));
        }
        if crossing.borrowed_before && crossing.mutable && has(&[Use::Receiver]) {
            return Err(format!(
                "the window may mutate `{name}` through a method while a borrow taken before the window is alive"
            ));
        }
        return Ok(by_reference());
    }
    let owned = if mutating {
        Pass::ValueMut
    } else {
        Pass::Value
    };
    if crossing.kind == Kind::Inert {
        return Ok(owned);
    }
    if shares {
        return Ok(by_reference());
    }
    if has(&[Use::Value]) && !has(&[Use::Part, Use::Borrow]) {
        return Ok(owned);
    }
    Err(format!(
        "the helper would own `{name}` and drop it when it returns, earlier than the function did, and `{name}` may have a `Drop`"
    ))
}

/// Whether a written type is `Copy`: a primitive, a shared reference, or a standard type the
/// module's imports resolve.
fn copy_type(ty: &str, scope: Option<&Scope>) -> bool {
    if let Some(rest) = ty.strip_prefix('&') {
        return !reference_is_mut(rest);
    }
    COPY_TYPES.contains(&ty)
        || standard_path(ty, scope).is_some_and(|path| STD_COPY_TYPES.contains(&path.as_str()))
}

/// Whether dropping a value of a written type has no observable effect: it is `Copy`, or a
/// standard owned type whose `Drop` only frees memory.
fn inert_type(ty: &str, scope: Option<&Scope>) -> bool {
    copy_type(ty, scope)
        || standard_path(ty, scope).is_some_and(|path| STD_OWNED_TYPES.contains(&path.as_str()))
}

/// The path a type name resolves to without its leading `::`: `std::time::Duration`, or
/// `prelude::String` for a name nothing in the module declares or imports.
fn standard_path(ty: &str, scope: Option<&Scope>) -> Option<String> {
    if ty.contains("::") {
        return Some(ty.trim_start_matches("::").to_owned());
    }
    let meaning = scope?.meaning(ty);
    if let Some(path) = meaning.strip_prefix("::") {
        return Some(path.to_owned());
    }
    (meaning == "the prelude or an extern crate").then(|| format!("prelude::{ty}"))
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
    scope: Option<&'a Scope>,
    introduced: Vec<(String, Option<String>, bool)>,
    /// Every `let` of the window in order, and whether its value provably has no observable
    /// `Drop`.
    lets: Vec<(String, bool)>,
    /// Whether each binding the window introduced so far is provably `Copy`.
    copies: BTreeMap<String, bool>,
    uses: BTreeMap<String, Vec<Use>>,
    order: Vec<String>,
    /// The value being read is `Copy` (a `let` typed so, a cast, a comparison), so a field
    /// read copies it rather than moving it out.
    copying: bool,
}

impl Walk<'_> {
    fn stmt(&mut self, stmt: &syn::Stmt) -> Result<(), String> {
        match stmt {
            syn::Stmt::Local(local) => self.local(local),
            syn::Stmt::Expr(expr, _) => self.copying_expr(false, expr, Use::Value),
            syn::Stmt::Item(_) | syn::Stmt::Macro(_) => {
                Err("the window is not straight-line".to_owned())
            }
        }
    }

    fn local(&mut self, local: &syn::Local) -> Result<(), String> {
        if local
            .init
            .as_ref()
            .is_some_and(|init| init.diverge.is_some())
        {
            return Err("the window leaves the function".to_owned());
        }
        let bound = binding(&local.pat);
        let written = bound.as_ref().and_then(|(_, ty, _)| ty.clone());
        let copy_written = written
            .as_deref()
            .is_some_and(|ty| copy_type(ty, self.scope));
        if let Some(init) = &local.init {
            self.copying_expr(copy_written, &init.expr, Use::Value)?;
        }
        let Some((name, ty, mutable)) = bound else {
            return Err("the window is not straight-line".to_owned());
        };
        let copy = match &written {
            Some(_) => copy_written,
            None => local
                .init
                .as_ref()
                .is_some_and(|init| self.copy_expr(&init.expr)),
        };
        let inert = copy
            || written
                .as_deref()
                .is_some_and(|ty| inert_type(ty, self.scope));
        self.copies.insert(name.clone(), copy);
        self.lets.push((name.clone(), inert));
        if let Some(existing) = self.introduced.iter_mut().find(|item| item.0 == name) {
            existing.1 = ty;
            existing.2 = mutable;
        } else {
            self.introduced.push((name, ty, mutable));
        }
        Ok(())
    }

    /// Refuses a binding the window creates, does not hand back, and that may run a `Drop`
    /// with an effect: the helper would drop it when it returns instead of where the function
    /// did (a lock guard released early).
    fn dropped_in_helper(&self, outputs: &[Output]) -> Result<(), String> {
        for (index, (name, inert)) in self.lets.iter().enumerate() {
            let last = !self.lets[index + 1..]
                .iter()
                .any(|(other, _)| other == name);
            let returned = last && outputs.iter().any(|output| output.name == *name);
            if !inert && !returned {
                return Err(format!(
                    "`{name}` is created in the window and may have a `Drop`; the helper would drop it when it returns, earlier than the function did"
                ));
            }
        }
        Ok(())
    }

    /// Whether an expression's value is provably `Copy`: literals, casts, comparisons, and
    /// arithmetic over `Copy` bindings.
    fn copy_expr(&self, expr: &syn::Expr) -> bool {
        match expr {
            syn::Expr::Lit(_) | syn::Expr::Cast(_) => true,
            syn::Expr::Paren(inner) => self.copy_expr(&inner.expr),
            syn::Expr::Unary(inner) => {
                !matches!(inner.op, syn::UnOp::Deref(_)) && self.copy_expr(&inner.expr)
            }
            syn::Expr::Binary(binary) if compares(&binary.op) => true,
            syn::Expr::Binary(binary) => {
                !assigns(&binary.op)
                    && self.copy_expr(&binary.left)
                    && self.copy_expr(&binary.right)
            }
            syn::Expr::Path(path) if path.qself.is_none() => {
                path.path.get_ident().is_some_and(|ident| {
                    let name = ident.to_string();
                    if self.introduced.iter().any(|item| item.0 == name) {
                        return self.copies.get(&name).copied().unwrap_or(false);
                    }
                    self.env
                        .get(&name)
                        .and_then(|outer| outer.ty.as_deref())
                        .is_some_and(|ty| copy_type(ty, self.scope))
                })
            }
            _ => false,
        }
    }

    fn copying_expr(&mut self, copying: bool, expr: &syn::Expr, how: Use) -> Result<(), String> {
        let saved = std::mem::replace(&mut self.copying, copying);
        let result = self.expr(expr, how);
        self.copying = saved;
        result
    }

    fn expr(&mut self, expr: &syn::Expr, how: Use) -> Result<(), String> {
        match expr {
            syn::Expr::Lit(_) => Ok(()),
            syn::Expr::Paren(inner) => self.expr(&inner.expr, how),
            syn::Expr::Reference(inner) => self.expr(&inner.expr, Use::Borrow),
            syn::Expr::Unary(inner) => self.expr(&inner.expr, Use::Value),
            syn::Expr::Cast(inner) => self.copying_expr(true, &inner.expr, Use::Value),
            syn::Expr::Field(field) => {
                let base = match how {
                    Use::Receiver => Use::Receiver,
                    Use::Value | Use::Part if !self.copying => Use::Part,
                    _ => Use::Place,
                };
                self.expr(&field.base, base)
            }
            syn::Expr::Path(path) => self.path(path, how),
            syn::Expr::Binary(binary) => {
                if assigns(&binary.op) {
                    self.outer_write(&binary.left)?;
                }
                let copying = self.copying
                    || compares(&binary.op)
                    || (assigns(&binary.op) && self.copy_expr(&binary.left));
                self.copying_expr(copying, &binary.left, Use::Value)?;
                self.copying_expr(copying, &binary.right, Use::Value)
            }
            syn::Expr::Assign(assign) => {
                self.outer_write(&assign.left)?;
                let copying = self.copy_expr(&assign.left);
                self.copying_expr(copying, &assign.right, Use::Value)
            }
            syn::Expr::Index(index) => {
                self.expr(&index.expr, Use::Place)?;
                self.copying_expr(false, &index.index, Use::Value)
            }
            syn::Expr::MethodCall(call) => {
                if is_self(&call.receiver) {
                    return Err("the window reads self".to_owned());
                }
                self.expr(&call.receiver, Use::Receiver)?;
                for argument in &call.args {
                    self.copying_expr(false, argument, Use::Value)?;
                }
                Ok(())
            }
            syn::Expr::Tuple(tuple) => self.values(&tuple.elems),
            syn::Expr::Array(array) => self.values(&array.elems),
            syn::Expr::Repeat(repeat) => {
                self.copying_expr(false, &repeat.expr, Use::Value)?;
                self.copying_expr(false, &repeat.len, Use::Value)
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
            self.copying_expr(false, expr, Use::Value)?;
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
            Some(_) => Err(UNTYPED.to_owned()),
            // No binding in scope has this name, so it names an item: a constant, a static, a
            // function or a unit value. The helper names it too, where `foreign_names` and the
            // placement check that it means the same item.
            None => Ok(()),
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

/// Comparisons and boolean operators: their operands are read by reference or are `bool`, and
/// the result is a `bool`.
const fn compares(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::Eq(_)
            | syn::BinOp::Ne(_)
            | syn::BinOp::Lt(_)
            | syn::BinOp::Le(_)
            | syn::BinOp::Gt(_)
            | syn::BinOp::Ge(_)
            | syn::BinOp::And(_)
            | syn::BinOp::Or(_)
    )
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

/// The edits of one window: each copy becomes a call, and the helper — in `helper_file`, named
/// from the other files through `prefix`, with the `qualifiers` its sources need — is appended.
fn build_window(
    state: &RepositoryState,
    funs: &[Fun],
    body: &str,
    ordered: &[Site],
    facts: &Facts,
    (helper_file, prefix, qualifiers): (&str, Option<&str>, Qualifiers),
    taken: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<Window, String> {
    let helper_file = helper_file.to_owned();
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
            .push(ByteEdit::new(
                start,
                end,
                call_text(&callee, facts, qualifiers),
            ));
    }
    let cfg = if funs[ordered[0].fun].cfg.is_empty() {
        String::new()
    } else {
        format!("{}\n", funs[ordered[0].fun].cfg)
    };
    let visibility = if files.len() > 1 { "pub(crate) " } else { "" };
    let mut appended = helper_text(
        &cfg,
        &format!("{visibility}{}", qualifiers.keywords()),
        &helper,
        facts,
        body,
    );
    if source.contains("\r\n") {
        appended = appended.replace('\n', "\r\n");
    }
    edits
        .entry(helper_file.clone())
        .or_default()
        .push(ByteEdit::new(source.len(), source.len(), appended));
    if !files_parse(state, &edits) {
        return Err("the edit does not parse".to_owned());
    }
    reserved.insert(helper.clone());
    let traits_by_name = files.len() > 1 && rust_scope::words(&helper_file, body).methods;
    Ok(Window {
        helper_file,
        helper,
        edits,
        sites: ordered.len(),
        traits_by_name,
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

fn call_text(callee: &str, facts: &Facts, qualifiers: Qualifiers) -> String {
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
    let call = qualifiers.call(&format!("{callee}({args})"));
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

/// The helper: its `cfg`, then `head` (visibility and qualifiers, each followed by a space),
/// then `fn name(..)` with the window as its body.
fn helper_text(cfg: &str, head: &str, name: &str, facts: &Facts, body: &str) -> String {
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
        "\n{cfg}{head}fn {name}({args}){ret} {{\n{}{tail}\n}}\n",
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
    use super::{Crossing, Kind, Pass, Use, extract_window, pass_for};
    use crate::test_support::{fixture_repository, fixture_state, remove_fixture_path};
    use blazingly_json::{Value, json};

    const MANIFEST: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    /// A four-line window over `x: u32` that defines `total`.
    const WINDOW: &str = "    let base: u32 = x + 1;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n";

    /// A function `head name(x: u32) -> u32` holding the window, then `total + tag`.
    fn holder(head: &str, name: &str, tag: u32) -> String {
        format!(
            "{head} {name}(x: u32) -> u32 {{\n    let tag: u32 = {tag};\n{WINDOW}    total + tag\n}}\n"
        )
    }

    /// The unscoped answer over `files` and a manifest.
    fn answer_for(name: &str, files: &[(&str, &str)]) -> Value {
        let mut all = vec![MANIFEST];
        all.extend_from_slice(files);
        let root = fixture_repository(name, &all);
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let answer = extract_window(engine.state(), &json!({}));
        remove_fixture_path(&root);
        answer
    }

    /// The text each edit of the plan writes, in order.
    fn edits(answer: &Value) -> Vec<String> {
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("PLANNED"),
            "{answer:?}"
        );
        let mut written = Vec::new();
        for file in answer
            .get("plan")
            .and_then(|plan| plan.get("files"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for edit in file
                .get("edits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let after = edit.get("after").and_then(Value::as_str);
                written.push(after.unwrap_or_default().to_owned());
            }
        }
        written
    }

    fn written(answer: &Value) -> String {
        edits(answer).join("\n")
    }

    #[test]
    fn a_window_in_const_fns_becomes_a_const_helper_their_constants_can_call() {
        let source = format!(
            "{}\n{}\npub const A: u32 = pa(1);\npub const B: u32 = pb(1);\n",
            holder("pub const fn", "pa", 1),
            holder("pub const fn", "pb", 2)
        );
        let answer = answer_for(
            "win-const-fn",
            &[("src/lib.rs", "pub mod cf;\n"), ("src/cf.rs", &source)],
        );
        let text = written(&answer);
        assert!(
            text.contains("\nconst fn total_block(x: u32) -> u32 {"),
            "{text}"
        );
        assert!(text.contains("let total = total_block(x);"), "{text}");
    }

    #[test]
    fn a_window_in_a_const_method_beside_a_plain_one_is_a_const_helper_in_crlf() {
        let indented = |text: String| {
            text.lines()
                .map(|line| ["    ", line, "\r\n"].concat())
                .collect::<String>()
        };
        let source = format!(
            "pub struct Calc;\r\n\r\nimpl Calc {{\r\n{}\r\n{}}}\r\n",
            indented(holder("pub const fn", "pa", 1)),
            indented(holder("pub fn", "pb", 2))
        );
        let answer = answer_for(
            "win-const-method",
            &[("src/lib.rs", "pub mod cm;\n"), ("src/cm.rs", &source)],
        );
        let text = written(&answer);
        let helper = edits(&answer)
            .into_iter()
            .find(|edit| edit.contains("const fn total_block"))
            .unwrap_or_default();
        assert!(
            helper.contains("\r\nconst fn total_block(x: u32) -> u32 {\r\n"),
            "{text:?}"
        );
        assert!(!helper.replace("\r\n", "").contains('\n'), "{helper:?}");
        assert_eq!(text.matches("total_block(x);").count(), 2, "{text:?}");
    }

    #[test]
    fn a_window_in_const_fns_of_two_files_is_a_crate_visible_const_helper() {
        let answer = answer_for(
            "win-const-files",
            &[
                ("src/lib.rs", "pub mod p;\npub mod r;\n"),
                ("src/p.rs", &holder("pub const fn", "first", 1)),
                ("src/r.rs", &holder("pub const fn", "second", 2)),
            ],
        );
        let text = written(&answer);
        assert!(
            text.contains("pub(crate) const fn total_block(x: u32) -> u32"),
            "{text}"
        );
        assert!(text.contains("crate::p::total_block(x)"), "{text}");
    }

    #[test]
    fn a_window_in_unsafe_fns_is_an_unsafe_helper_called_in_unsafe_blocks() {
        let holder = |name: &str, tag: u32| {
            format!(
                "pub unsafe fn {name}(v: &[u32]) -> u32 {{\n    let tag: u32 = {tag};\n    let base: u32 = *v.get_unchecked(0) + 1;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n    total + tag\n}}\n"
            )
        };
        let source = format!("{}\n{}", holder("pa", 1), holder("pb", 2));
        let answer = answer_for(
            "win-unsafe-fn",
            &[("src/lib.rs", "pub mod us;\n"), ("src/us.rs", &source)],
        );
        let text = written(&answer);
        assert!(
            text.contains("\nunsafe fn total_block(v: &[u32]) -> u32 {"),
            "{text}"
        );
        assert!(
            text.contains("let total = unsafe { total_block(v) };"),
            "{text}"
        );
    }

    #[test]
    fn a_window_shared_with_a_safe_async_or_extern_fn_is_a_plain_helper() {
        let source = format!(
            "{}\n{}\n{}",
            holder("pub unsafe fn", "pa", 1),
            holder("pub async fn", "pb", 2),
            holder("pub extern \"C\" fn", "pc", 3)
        );
        let answer = answer_for(
            "win-plain-mix",
            &[("src/lib.rs", "pub mod pm;\n"), ("src/pm.rs", &source)],
        );
        let text = written(&answer);
        assert!(text.contains("\nfn total_block(x: u32) -> u32 {"), "{text}");
        assert!(!text.contains("unsafe {"), "{text}");
        assert_eq!(
            text.matches("let total = total_block(x);").count(),
            3,
            "{text}"
        );
    }

    /// A window reading `K` in `pa` and `pb`, each written `head pa(params) -> u32` with
    /// `prelude` as its first statements.
    fn reading_k(head: &str, params: &str, prelude: &str) -> String {
        let one = |name: &str, tag: u32| {
            format!(
                "{head} {name}({params}) -> u32 {{\n{prelude}    let tag: u32 = {tag};\n    let base: u32 = x + K;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n    total + tag\n}}\n"
            )
        };
        format!("{}\n{}", one("pa", 1), one("pb", 2))
    }

    /// The reason of the first kept row.
    fn kept_reason(answer: &Value) -> String {
        assert!(answer.get("plan").is_none(), "{answer:?}");
        answer
            .get("kept")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn a_module_constant_is_named_by_the_helper_and_not_taken_for_a_binding() {
        let source = format!("const K: u32 = 2;\n\n{}", reading_k("pub fn", "x: u32", ""));
        let answer = answer_for(
            "win-module-const",
            &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &source)],
        );
        let text = written(&answer);
        assert!(text.contains("fn total_block(x: u32) -> u32 {"), "{text}");
        assert!(text.contains("let base: u32 = x + K;"), "{text}");
        let statics = format!(
            "static K: u32 = 2;\n\n{}",
            reading_k("pub fn", "x: u32", "")
        )
        .replace('\n', "\r\n");
        let answer = answer_for(
            "win-module-static",
            &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &statics)],
        );
        assert!(
            written(&answer).contains("\r\nfn total_block(x: u32) -> u32 {\r\n"),
            "{answer:?}"
        );
    }

    #[test]
    fn a_name_that_is_no_module_item_keeps_its_own_reason() {
        let in_body = reading_k("pub fn", "x: u32", "    const K: u32 = 3;\n");
        let answer = answer_for(
            "win-body-const",
            &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &in_body)],
        );
        assert!(
            kept_reason(&answer).contains("which `pa` declares inside its body"),
            "{answer:?}"
        );
        let generic =
            reading_k("pub fn", "x: u32", "").replace("(x: u32)", "<const K: u32>(x: u32)");
        let answer = answer_for(
            "win-const-generic",
            &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &generic)],
        );
        assert!(
            kept_reason(&answer).contains("a generic parameter"),
            "{answer:?}"
        );
        let destructured = reading_k("pub fn", "(x, K): (u32, u32)", "");
        let answer = answer_for(
            "win-destructured",
            &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &destructured)],
        );
        assert_eq!(kept_reason(&answer), super::UNTYPED, "{answer:?}");
        let macro_bound = format!(
            "macro_rules! bind {{\n    ($name:ident) => {{\n        let $name: u32 = 3;\n    }};\n}}\n\n{}",
            reading_k("pub fn", "x: u32", "    bind!(K);\n")
        );
        let answer = answer_for(
            "win-macro-bound",
            &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &macro_bound)],
        );
        assert_eq!(kept_reason(&answer), super::UNTYPED, "{answer:?}");
    }

    /// A repeated run inside a `const` or `static` initializer, or inside a `const { .. }` block
    /// of a function, is in const context, where a plain helper could not be called. It is never
    /// a window: windows are runs of a function body's own statements.
    #[test]
    fn a_run_in_a_const_initializer_or_a_const_block_is_never_a_window() {
        let block = |tail: &str| {
            format!(
                "{{\n    let base: u32 = 1 + 1;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n    {tail}\n}}"
            )
        };
        let source = format!(
            "pub const A: u32 = {};\n\npub static B: u32 = {};\n\npub fn pc(x: u32) -> u32 {{\n    let tag: u32 = const {};\n    tag + x\n}}\n\npub fn pd(x: u32) -> u32 {{\n    let tag: u32 = const {};\n    tag * x\n}}\n",
            block("total + 1"),
            block("total * 2"),
            block("total - 1").replace('\n', "\n    "),
            block("total - 2").replace('\n', "\n    "),
        );
        for (name, text) in [
            ("win-const-context", source.clone()),
            ("win-const-context-crlf", source.replace('\n', "\r\n")),
        ] {
            let answer = answer_for(
                name,
                &[("src/lib.rs", "pub mod cc;\n"), ("src/cc.rs", &text)],
            );
            assert_eq!(
                answer.get("status").and_then(Value::as_str),
                Some("NO_EDITS"),
                "{answer:?}"
            );
            assert!(answer.get("plan").is_none(), "{answer:?}");
        }
    }

    #[test]
    fn a_window_in_a_target_feature_fn_stays() {
        let source = format!(
            "#[target_feature(enable = \"avx2\")]\n{}\n{}",
            holder("pub fn", "pa", 1),
            holder("pub fn", "pb", 2)
        );
        let answer = answer_for(
            "win-target-feature",
            &[("src/lib.rs", "pub mod tf;\n"), ("src/tf.rs", &source)],
        );
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
        assert!(
            format!("{answer:?}").contains("target feature"),
            "{answer:?}"
        );
    }

    /// How a binding of a type that is `Copy`, inert, or neither, crosses into the helper.
    fn pass(ty: &str, mutable: bool, uses: &[Use], later: bool, before: bool) -> Option<Pass> {
        let crossing = Crossing {
            name: "x",
            kind: Kind::of(ty, None),
            mutable,
            uses,
            read_later: later,
            borrowed_before: before,
        };
        pass_for(&crossing).ok()
    }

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
        let value = pass("u32", false, &[Use::Value], true, false);
        assert!(matches!(value, Some(Pass::Value)));
        let shared = pass("String", false, &[Use::Receiver], true, false);
        assert!(matches!(shared, Some(Pass::Shared)));
        let exclusive = pass("String", true, &[Use::Receiver], true, false);
        assert!(matches!(exclusive, Some(Pass::Exclusive)));
        let dead = pass("String", false, &[Use::Value], false, false);
        assert!(matches!(dead, Some(Pass::Value)));
        let moved = pass("String", false, &[Use::Value], true, false);
        assert!(moved.is_none());
        let mutated_copy = pass("u32", true, &[Use::Receiver], true, false);
        assert!(mutated_copy.is_none());
        let reference = pass("&mut String", false, &[Use::Receiver], true, false);
        assert!(matches!(reference, Some(Pass::Value)));
    }

    #[test]
    fn a_borrow_taken_before_the_window_keeps_the_binding_with_the_caller() {
        let read = pass("String", false, &[Use::Receiver], false, true);
        assert!(matches!(read, Some(Pass::Shared)));
        let moved = pass("String", false, &[Use::Value], false, true);
        assert!(moved.is_none());
        let mutated = pass("String", true, &[Use::Receiver], false, true);
        assert!(mutated.is_none());
    }

    #[test]
    fn a_value_that_may_have_a_drop_stays_owned_by_the_caller() {
        let guard = pass("Guard", false, &[Use::Receiver], false, false);
        assert!(matches!(guard, Some(Pass::Shared)));
        let moved_on = pass("Guard", false, &[Use::Value], false, false);
        assert!(matches!(moved_on, Some(Pass::Value)));
        let field_moved = pass("Guard", false, &[Use::Part], false, false);
        assert!(field_moved.is_none());
        let field_moved_read_later = pass("Person", false, &[Use::Part], true, false);
        assert!(field_moved_read_later.is_none());
    }
}
