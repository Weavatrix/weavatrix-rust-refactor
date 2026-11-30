//! Plan a shared helper for identical method bodies on different types.
//!
//! Both methods stay. The helper takes the fields the body reads, in the order they appear, and
//! each method becomes a wrapper that passes them. Same-type copies stay with
//! `remove_duplicates`. The plan is not written here.
//!
//! A field is passed the way the body can use it without changing ownership:
//!
//! * a field whose resolved type is known to be `Copy` (a primitive, a shared reference, a few
//!   `std` value types) is passed by value, exactly as the body read it, unless the body calls a
//!   method on it from a `&mut self` method: that call may change the field, so it gets
//!   `&mut self.f` (or the family is refused when the field is also read by value);
//! * any other field is passed by reference when the body only calls methods on it: `&self.f`
//!   from `&self` methods, `&mut self.f` from `&mut self` methods. Otherwise the family is
//!   refused: reading the field by value would move it out of `self`, and methods that borrow
//!   `self` differently have no single borrow to pass.
//!
//! A method that returns a borrow takes its lifetime from `&self`. When the helper has more than
//! one input lifetime, it declares `<'a>` and ties every borrowed field and the returned borrow
//! to it ([`lifetimes`]); when no field is borrowed, there is nothing to tie it to and the family
//! is refused.
//!
//! Field and return types must resolve to the same item in every copy, through each module's
//! aliases and imports ([`rust_module`]); the same text is not enough. A type a free function
//! cannot write (`Self::Out`, the struct's `'a`, a generic parameter) is refused. The methods
//! must be compiled under the same `cfg` conditions, module-level ones included ([`placement`]:
//! `#[cfg(test)] mod a;`, `#![cfg(test)]`), and the helper is placed under them; a type the
//! helper names that is imported only under some other `cfg` is refused. When the body calls a
//! method, a wrapper's file that imports a name it never writes (a trait the call may need) is
//! refused, since the wrapper would leave the import unused. The helper's name must not occur in
//! the repository's code yet ([`NameNet`]), so adding it shadows and collides with nothing. Each
//! wrapper keeps the body's own surrounding whitespace, and the helper is written in the file's
//! line endings.
//!
//! The helper is `const fn` when one method is, since a `const fn` may call nothing else, and
//! `unsafe fn`, called inside `unsafe { .. }`, when every method is; a method that enables a
//! target feature keeps its body ([`super::helper_qualifiers`]).
//!
//! The plan is `COMPLETE` when `syn` parses every edited file and no shared body calls a method
//! from a wrapper in another file than the helper. A body that does is resolved, in the helper,
//! through the helper file's traits, which were matched with the wrapper's by the names it
//! imports, so such a plan is `PARTIAL`, warns `TRAIT_IMPORTS_MATCHED_BY_NAME`, and lists each
//! such wrapper under `uncertainReferences` with what to check.

mod lifetimes;
mod placement;
mod rust_module;

use super::edits::{self, ByteEdit, with_line_endings_of};
use super::helper_qualifiers::Qualifiers;
use super::name_net::{
    Explained, NameNet, OpenPoints, TRAIT_IMPORTS_MATCHED_BY_NAME, trait_match_reference,
};
use super::rust_type::render_type;
use crate::declaration::locate;
use crate::evidence::read_source;
use crate::plan::PlanBuilder;
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use rust_module::{Fields, Receiver, Resolved, RustModule, StructLookup, is_copy};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_parse::{Language, tokenize};
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

const MAX_METHODS: usize = 200;
const NEXT: &str = "apply with apply_edit_plan (preview -> confirm).";

struct Copy {
    id: String,
    label: String,
    file: String,
    line: u32,
    owner_id: Option<String>,
    owner_name: String,
    owner_file: String,
    interior: String,
    body_start: usize,
    body_end: usize,
    output: syn::ReturnType,
}

#[derive(Clone)]
struct Family {
    helper_file: String,
    helper: String,
    edits: BTreeMap<String, Vec<ByteEdit>>,
    methods: Vec<usize>,
    /// The body calls a method and a wrapper sits in another file than the helper: the traits
    /// in scope there were matched with the helper's by name.
    traits_by_name: bool,
}

/// How a field reaches the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// `self.f`, for a `Copy` type.
    Value,
    /// `&self.f`
    Shared,
    /// `&mut self.f`
    Mut,
}

struct Param {
    name: String,
    /// The field's type as the helper writes it, before any `&`.
    ty: String,
    pass: Pass,
    /// The lifetimes the field's own type holds (`&'static str` holds one).
    lifetimes: usize,
}

/// The helper's signature and the `cfg` conditions it is placed under.
struct Shape {
    params: Vec<Param>,
    ret: String,
    /// The `cfg` attributes written on the helper.
    cfgs: Vec<String>,
    /// The helper declares `<'a>` and ties its borrowed fields and its returned borrow to it.
    lifetime: bool,
    /// `const` and `unsafe`, as the methods need them.
    qualifiers: Qualifiers,
}

/// One field the body reads: whether every read, and whether any read, is a method call on it.
struct FieldUse {
    name: String,
    receiver_only: bool,
    receiver_any: bool,
}

/// What the body reads, and whether it calls any method.
struct BodyUse {
    fields: Vec<FieldUse>,
    calls: bool,
}

/// What the members share: how each borrows `self`, the `cfg` conditions all of them are
/// compiled under (module-level ones included), the subset the helper must carry itself, the
/// generic parameters any of their signatures may name, and the qualifiers the helper needs.
struct Context {
    receivers: Vec<Receiver>,
    cfgs: Vec<String>,
    emitted: Vec<String>,
    generics: Vec<String>,
    qualifiers: Qualifiers,
}

/// A field's type as the helper writes it, what it resolves to, and the type itself.
struct FieldType {
    text: String,
    key: Option<String>,
    ty: syn::Type,
}

/// Each Rust file parsed at most once per call.
struct Modules<'a> {
    state: &'a RepositoryState,
    parsed: BTreeMap<String, Option<RustModule>>,
}

impl<'a> Modules<'a> {
    fn new(state: &'a RepositoryState) -> Self {
        Self {
            state,
            parsed: BTreeMap::new(),
        }
    }

    fn load(&mut self, file: &str) {
        if !self.parsed.contains_key(file) {
            let module = read_source(self.state.root(), file)
                .and_then(|source| RustModule::parse(file, &source));
            self.parsed.insert(file.to_owned(), module);
        }
    }

    fn module(&self, file: &str) -> Option<&RustModule> {
        self.parsed.get(file).and_then(Option::as_ref)
    }

    fn resolve(&mut self, file: &str, ty: &syn::Type) -> Option<Resolved> {
        self.load(file);
        self.module(file)?.resolve(ty)
    }
}

pub(super) fn share_method_body(state: &RepositoryState, arguments: &Value) -> Value {
    let selected = match selected(state, arguments) {
        Ok(text) => text,
        Err(refusal) => return refusal,
    };
    let copies = methods(state);
    let mut modules = Modules::new(state);
    let mut kept = Vec::new();
    let mut families = Vec::new();
    let mut reserved = BTreeMap::<String, BTreeSet<String>>::new();
    for members in groups(&copies, selected.as_deref()) {
        consider(
            &copies,
            &members,
            &mut reserved,
            &mut families,
            &mut kept,
            &mut modules,
        );
        let queued = families
            .iter()
            .map(|family| family.methods.len())
            .sum::<usize>();
        if queued > MAX_METHODS {
            return json!({
                "status": "BLOCKED",
                "reason": format!(
                    "{MAX_METHODS} is the method cap; narrow the call with symbol. Nothing was planned."
                ),
            });
        }
    }
    let families = accepting(state, &copies, families, &mut kept);
    if families.is_empty() {
        return json!({
            "status": "NO_EDITS",
            "reason": "no identical method body on different types could be shared safely",
            "kept": kept,
        });
    }
    let plan = match plan_for(state, &families) {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    let helpers = families
        .iter()
        .map(|family| helper_row(&copies, family))
        .collect::<Vec<_>>();
    let completeness = completeness(state, &families);
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": completeness.label(),
        "helpers": helpers,
        "kept": kept,
        "plan": plan,
        "warnings": completeness.warnings(),
        "next": NEXT,
    });
    let matched = trait_matches(&copies, &families);
    if !matched.is_empty()
        && let Some(object) = answer.as_object_mut()
    {
        object.insert("uncertainReferences".to_owned(), Value::Array(matched));
    }
    answer
}

/// The wrappers whose body calls a method that now runs in a helper in another file: each one's
/// traits were matched with the helper file's by name ([`TRAIT_IMPORTS_MATCHED_BY_NAME`]).
fn trait_matches(copies: &[Copy], families: &[Family]) -> Vec<Value> {
    families
        .iter()
        .filter(|family| family.traits_by_name)
        .flat_map(|family| {
            family
                .methods
                .iter()
                .map(|index| &copies[*index])
                .filter(|copy| copy.file != family.helper_file)
                .map(|copy| {
                    trait_match_reference(
                        &copy.file,
                        Some(copy.line),
                        &family.helper,
                        &family.helper_file,
                    )
                })
        })
        .collect()
}

/// The plan's completeness. Every helper already stands on its evidence: a body of field reads,
/// each field's type resolved to the same item in every copy and passed without changing
/// ownership, the same `cfg`, a helper name no code in the repository uses. Open points: an
/// edited file `syn` does not parse, and a body that calls a method from a wrapper in another
/// file than the helper, where the traits in scope were matched by name.
fn completeness(state: &RepositoryState, families: &[Family]) -> OpenPoints {
    let mut completeness = OpenPoints::new();
    for (file, file_edits) in merged(families) {
        match read_source(state.root(), &file)
            .and_then(|source| edits::rewrite(&source, &file_edits))
        {
            Some(rewritten) => completeness.syntax(&file, &rewritten),
            None => completeness.open(super::name_net::SYNTAX_CHECK_FAILED),
        };
    }
    completeness.open_if(
        families.iter().any(|family| family.traits_by_name),
        TRAIT_IMPORTS_MATCHED_BY_NAME,
    );
    completeness
}

fn selected(state: &RepositoryState, arguments: &Value) -> Result<Option<String>, Value> {
    let Some(value) = arguments.get("symbol") else {
        return Ok(None);
    };
    let Some(symbol) = value.as_str() else {
        return Err(super::invalid_args("share_method_body", &["symbol"]));
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    let Some(node) = state.graph().node_at(index) else {
        return Err(super::not_found(state.graph(), symbol));
    };
    if node.kind != NodeKind::Method {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "share_method_body reads a method",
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
    let Some(text) = source.get(range.start..range.end) else {
        return Err(super::stale_graph(&span.file));
    };
    let Some((_, _, interior)) = interior_at(text) else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the declaration end is not proven, so the body cannot be shared",
            "symbol": symbol,
        }));
    };
    Ok(Some(interior))
}

fn methods(state: &RepositoryState) -> Vec<Copy> {
    let graph = state.graph();
    let mut sources = BTreeMap::<String, String>::new();
    let mut found = Vec::new();
    for node in graph.nodes() {
        if node.kind != NodeKind::Method {
            continue;
        }
        let Some(span) = node.span.as_ref() else {
            continue;
        };
        if !sources.contains_key(&span.file) {
            let Some(text) = read_source(state.root(), &span.file) else {
                continue;
            };
            sources.insert(span.file.clone(), text);
        }
        let Some(source) = sources.get(&span.file) else {
            continue;
        };
        let Some(copy) = one_method(state, node, source) else {
            continue;
        };
        found.push(copy);
    }
    found
}

fn one_method(state: &RepositoryState, node: &weavatrix_graph::Node, source: &str) -> Option<Copy> {
    let span = node.span.as_ref()?;
    let name = node.label.trim_end_matches("()");
    let range = locate(source, &span.file, name, span.start.line)?;
    if !range.end_proven {
        return None;
    }
    let text = source.get(range.start..range.end)?;
    let (relative_start, relative_end, interior) = interior_at(text)?;
    let method: syn::ImplItemFn = syn::parse_str(text).ok()?;
    let (owner_id, owner_name, owner_file) = owner_of(state, node.id.as_str()).map_or_else(
        || (None, String::new(), String::new()),
        |(id, owner_name, owner_file)| (Some(id), owner_name, owner_file),
    );
    Some(Copy {
        id: node.id.as_str().to_owned(),
        label: name.to_owned(),
        file: span.file.clone(),
        line: span.start.line,
        owner_id,
        owner_name,
        owner_file,
        interior,
        body_start: range.start.saturating_add(relative_start),
        body_end: range.start.saturating_add(relative_end),
        output: method.sig.output,
    })
}

fn owner_of(state: &RepositoryState, id: &str) -> Option<(String, String, String)> {
    let graph = state.graph();
    let index = graph.node_index(id)?;
    let edge = graph
        .incoming_at(index)
        .find(|edge| edge.kind == EdgeKind::Method)?;
    let owner_index = graph.node_index(edge.source.as_str())?;
    let owner = graph.node_at(owner_index)?;
    let file = owner
        .span
        .as_ref()
        .map(|span| span.file.clone())
        .unwrap_or_default();
    Some((
        edge.source.as_str().to_owned(),
        owner.label.trim_end_matches("()").to_owned(),
        file,
    ))
}

fn interior_at(text: &str) -> Option<(usize, usize, String)> {
    let (from, to) = brace_interior(text)?;
    Some((from, to, text.get(from..to)?.to_owned()))
}

fn brace_interior(text: &str) -> Option<(usize, usize)> {
    let tokens = tokenize(text, Language::Rust);
    let mut depth = 0_i32;
    let mut open = None;
    for token in &tokens {
        match token.text(text) {
            "{" => {
                if depth == 0 {
                    open = Some(token.end);
                }
                depth += 1;
            }
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return Some((open?, token.start));
                }
            }
            _ => {}
        }
    }
    None
}

fn groups(copies: &[Copy], only: Option<&str>) -> Vec<Vec<usize>> {
    let mut grouped = BTreeMap::<&str, Vec<usize>>::new();
    for (index, copy) in copies.iter().enumerate() {
        if only.is_some_and(|text| text != copy.interior) {
            continue;
        }
        grouped
            .entry(copy.interior.as_str())
            .or_default()
            .push(index);
    }
    grouped
        .into_values()
        .filter(|members| members.len() >= 2)
        .collect()
}

fn consider(
    copies: &[Copy],
    members: &[usize],
    reserved: &mut BTreeMap<String, BTreeSet<String>>,
    families: &mut Vec<Family>,
    kept: &mut Vec<Value>,
    modules: &mut Modules<'_>,
) {
    let mut ordered = members.to_vec();
    sort_by_place(copies, &mut ordered);
    match assemble(copies, &ordered, reserved, modules) {
        Ok(family) => {
            reserved
                .entry(family.helper_file.clone())
                .or_default()
                .insert(family.helper.clone());
            families.push(family);
        }
        Err(reason) => kept.push(row(&copies[ordered[0]], reason)),
    }
}

fn assemble(
    copies: &[Copy],
    members: &[usize],
    reserved: &BTreeMap<String, BTreeSet<String>>,
    modules: &mut Modules<'_>,
) -> Result<Family, &'static str> {
    if members
        .iter()
        .any(|index| !edits::is_rust(&copies[*index].file))
    {
        return Err("a shared method body is implemented for Rust");
    }
    distinct_parents(copies, members)?;
    let context = shared_context(copies, members, modules)?;
    let uses = field_uses(&copies[members[0]].interior)?;
    let shape = shape(copies, members, modules, &uses.fields, &context)?;
    let wrappers = wrapper_bodies(copies, members);
    if !wrappers.is_empty() {
        placement::helper_reachable(modules, &copies[members[0]].file, wrappers.keys())?;
    }
    if uses.calls {
        placement::imports_stay_used(modules, &wrappers)?;
    }
    let mut family = build_family(modules.state, copies, members, &shape, reserved)?;
    family.traits_by_name = uses.calls && !wrappers.is_empty();
    Ok(family)
}

/// The files that only receive wrappers, with the byte ranges of the bodies replaced there.
fn wrapper_bodies(copies: &[Copy], members: &[usize]) -> BTreeMap<String, Vec<(usize, usize)>> {
    let helper_file = &copies[members[0]].file;
    let mut bodies = BTreeMap::<String, Vec<(usize, usize)>>::new();
    for index in members {
        let copy = &copies[*index];
        if copy.file != *helper_file {
            bodies
                .entry(copy.file.clone())
                .or_default()
                .push((copy.body_start, copy.body_end));
        }
    }
    bodies
}

fn distinct_parents(copies: &[Copy], members: &[usize]) -> Result<(), &'static str> {
    let mut seen = BTreeSet::new();
    for index in members {
        let Some(owner) = &copies[*index].owner_id else {
            return Err("the owning type is not in the graph");
        };
        if !seen.insert(owner.clone()) {
            return Err("same-type methods stay with remove_duplicates");
        }
    }
    Ok(())
}

/// How each member borrows `self`, the `cfg` conditions all of them are compiled under, and the
/// generic parameters their signatures may name.
///
/// Members in different files must agree on module-level `cfg` too: the helper sits in the
/// first member's file and every other member calls it there.
fn shared_context(
    copies: &[Copy],
    members: &[usize],
    modules: &mut Modules<'_>,
) -> Result<Context, &'static str> {
    let helper_file = &copies[members[0]].file;
    let cross_file = members
        .iter()
        .any(|index| copies[*index].file != *helper_file);
    let helper_module = if cross_file {
        placement::module_cfgs(modules, helper_file)?
    } else {
        Vec::new()
    };
    let mut receivers = Vec::new();
    let mut generics = Vec::new();
    let mut enclosing = Vec::new();
    let mut shared: Option<Vec<String>> = None;
    for index in members {
        let copy = &copies[*index];
        let mut cfgs = if cross_file {
            placement::module_cfgs(modules, &copy.file)?
        } else {
            Vec::new()
        };
        modules.load(&copy.file);
        let context = modules
            .module(&copy.file)
            .ok_or("the method's file does not parse")?
            .method(&copy.owner_name, &copy.label)?;
        cfgs.extend(context.cfgs.iter().cloned());
        cfgs.sort();
        cfgs.dedup();
        if shared.as_ref().is_some_and(|known| *known != cfgs) {
            return Err(
                "the methods are compiled under different cfg conditions, so no one place fits \
                 the helper",
            );
        }
        shared = Some(cfgs);
        receivers.push(context.receiver);
        generics.extend(context.generics.iter().cloned());
        enclosing.push(context.enclosing);
    }
    let qualifiers = Qualifiers::of(enclosing)?;
    let cfgs = shared.unwrap_or_default();
    // What the helper's own file is already compiled under needs no attribute of its own.
    let emitted = cfgs
        .iter()
        .filter(|cfg| !helper_module.contains(cfg))
        .cloned()
        .collect();
    Ok(Context {
        receivers,
        cfgs,
        emitted,
        generics,
        qualifiers,
    })
}

fn field_uses(interior: &str) -> Result<BodyUse, &'static str> {
    let wrapped = format!("{{{interior}}}");
    let block: syn::Block = syn::parse_str(&wrapped).map_err(|_| "the body is not a field read")?;
    let mut uses = BodyUse {
        fields: Vec::new(),
        calls: false,
    };
    for stmt in &block.stmts {
        let syn::Stmt::Expr(expr, _) = stmt else {
            return Err("the body reads a local");
        };
        walk(expr, &mut uses)?;
    }
    if uses.fields.is_empty() {
        return Err("the body has no field read");
    }
    Ok(uses)
}

fn walk(expr: &syn::Expr, uses: &mut BodyUse) -> Result<(), &'static str> {
    match expr {
        syn::Expr::Lit(_) => Ok(()),
        syn::Expr::Paren(inner) => walk(&inner.expr, uses),
        syn::Expr::Group(inner) => walk(&inner.expr, uses),
        syn::Expr::Unary(inner) => walk(&inner.expr, uses),
        syn::Expr::Binary(binary) if arithmetic(&binary.op) => {
            walk(&binary.left, uses)?;
            walk(&binary.right, uses)
        }
        syn::Expr::Field(field) => note_field(field, &mut uses.fields, false),
        syn::Expr::MethodCall(call) => {
            uses.calls = true;
            note_call(call, uses)
        }
        syn::Expr::Path(path) if path.qself.is_none() && path.path.is_ident("self") => {
            Err("the body reads self")
        }
        _ => Err("the body reads more than a field"),
    }
}

/// Records a read of `self.name`; `receiver` says it is the receiver of a method call.
fn note_field(
    field: &syn::ExprField,
    fields: &mut Vec<FieldUse>,
    receiver: bool,
) -> Result<(), &'static str> {
    let base_is_self = matches!(
        field.base.as_ref(),
        syn::Expr::Path(path) if path.qself.is_none() && path.path.is_ident("self")
    );
    if !base_is_self {
        return Err("the body reads more than a field");
    }
    let syn::Member::Named(name) = &field.member else {
        return Err("the body reads more than a field");
    };
    let name = name.to_string();
    match fields.iter_mut().find(|known| known.name == name) {
        Some(known) => {
            known.receiver_only &= receiver;
            known.receiver_any |= receiver;
        }
        None => fields.push(FieldUse {
            name,
            receiver_only: receiver,
            receiver_any: receiver,
        }),
    }
    Ok(())
}

fn note_call(call: &syn::ExprMethodCall, uses: &mut BodyUse) -> Result<(), &'static str> {
    match call.receiver.as_ref() {
        syn::Expr::Path(path) if path.qself.is_none() && path.path.is_ident("self") => {
            return Err("the body calls a method on self");
        }
        syn::Expr::Field(field) => note_field(field, &mut uses.fields, true)?,
        receiver => walk(receiver, uses)?,
    }
    for argument in &call.args {
        walk(argument, uses)?;
    }
    Ok(())
}

fn arithmetic(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::Add(_)
            | syn::BinOp::Sub(_)
            | syn::BinOp::Mul(_)
            | syn::BinOp::Div(_)
            | syn::BinOp::Rem(_)
    )
}

// ---------------------------------------------------------------------------------------------
// Types, resolved per module
// ---------------------------------------------------------------------------------------------

/// The helper's parameters, return type and placement, or why the copies cannot share one.
fn shape(
    copies: &[Copy],
    members: &[usize],
    modules: &mut Modules<'_>,
    uses: &[FieldUse],
    context: &Context,
) -> Result<Shape, &'static str> {
    let mut helper_cfgs = BTreeSet::new();
    let (ret, output) = return_type(copies, members, modules, context, &mut helper_cfgs)?;
    let returns_borrow = output.as_ref().is_some_and(|ty| lifetimes::elided(ty) > 0);
    let mut params = Vec::new();
    for field in uses {
        let typed = field_type(copies, members, modules, &field.name, &mut helper_cfgs)?;
        let pass = passing(
            typed.key.as_deref(),
            field,
            &context.receivers,
            returns_borrow,
        )?;
        params.push(Param {
            name: field.name.clone(),
            ty: typed.text,
            pass,
            lifetimes: lifetimes::lifetime_positions(&typed.ty),
        });
    }
    if helper_cfgs.iter().any(|cfg| !context.cfgs.contains(cfg)) {
        return Err(
            "a type the helper names is imported only under a cfg the methods are not compiled \
             under",
        );
    }
    let (lifetime, ret) = match output.filter(|_| returns_borrow) {
        Some(output) => returned_borrow(&params, &output, ret)?,
        None => (false, ret),
    };
    Ok(Shape {
        params,
        ret,
        cfgs: context.emitted.clone(),
        lifetime,
        qualifiers: context.qualifiers,
    })
}

/// Whether the helper must name the lifetime of the borrow it returns, and the return type as
/// it then writes it.
///
/// Elision gives a returned borrow the lifetime of the inputs only when they hold exactly one.
/// The method's one was `&self`; the helper's are its borrowed fields and any reference fields
/// passed by value. With more than one, every borrowed field and the returned borrow share a
/// declared `'a`, which is what borrowing them all from `self` meant.
fn returned_borrow(
    params: &[Param],
    output: &syn::Type,
    ret: String,
) -> Result<(bool, String), &'static str> {
    let inputs = params
        .iter()
        .map(|param| param.lifetimes + usize::from(param.pass != Pass::Value))
        .sum::<usize>();
    if inputs == 1 {
        return Ok((false, ret));
    }
    if params.iter().all(|param| param.pass == Pass::Value) {
        return Err(
            "the method returns a borrow of self, and no field reaches the helper by reference \
             to borrow it from",
        );
    }
    let lifetime: syn::Lifetime =
        syn::parse_str("'a").map_err(|_| "the helper's lifetime cannot be written")?;
    let text = render_type(&lifetimes::with_lifetime(output, &lifetime))
        .ok_or("the return type is not a plain path")?;
    Ok((true, text))
}

/// One copy's view of a type: the file it is written in, what it resolves to, and its text.
type View = (String, Option<Resolved>, String);

/// Whether every copy names the same type.
///
/// Resolved types agree by what they resolve to. A type that does not resolve everywhere agrees
/// only when every copy writes the same text in the helper's own file, where it means one thing.
fn agree(views: &[View], helper_file: &str, reason: &'static str) -> Result<(), &'static str> {
    if views.iter().all(|(_, resolved, _)| resolved.is_some()) {
        let first = views.first().and_then(|(_, resolved, _)| resolved.as_ref());
        let same = views.iter().all(|(_, resolved, _)| {
            resolved.as_ref().map(|resolved| &resolved.key) == first.map(|first| &first.key)
        });
        return if same { Ok(()) } else { Err(reason) };
    }
    let first_text = views.first().map(|(_, _, text)| text);
    let local = views
        .iter()
        .all(|(file, _, text)| file == helper_file && Some(text) == first_text);
    if local {
        Ok(())
    } else {
        Err("a type does not resolve to one definition across the files involved")
    }
}

/// The helper's return type text, and the type itself (`None` for `()`), when all copies agree.
fn return_type(
    copies: &[Copy],
    members: &[usize],
    modules: &mut Modules<'_>,
    context: &Context,
    helper_cfgs: &mut BTreeSet<String>,
) -> Result<(String, Option<syn::Type>), &'static str> {
    let mut views = Vec::new();
    for index in members {
        let copy = &copies[*index];
        let view = match &copy.output {
            syn::ReturnType::Default => (
                copy.file.clone(),
                Some(Resolved {
                    key: "()".to_owned(),
                    cfgs: Vec::new(),
                }),
                String::new(),
            ),
            syn::ReturnType::Type(_, ty) => {
                let text = render_type(ty).ok_or("the return type is not a plain path")?;
                if let Some(reason) = lifetimes::unnameable(ty, &context.generics) {
                    return Err(reason);
                }
                (copy.file.clone(), modules.resolve(&copy.file, ty), text)
            }
        };
        views.push(view);
    }
    let helper_file = &copies[members[0]].file;
    agree(
        &views,
        helper_file,
        "the copies disagree on the return type once aliases and imports are resolved",
    )?;
    let (_, resolved, text) = views.swap_remove(0);
    if let Some(resolved) = resolved {
        helper_cfgs.extend(resolved.cfgs);
    }
    let output = match &copies[members[0]].output {
        syn::ReturnType::Default => None,
        syn::ReturnType::Type(_, ty) => Some((**ty).clone()),
    };
    Ok((text, output))
}

/// The helper's type for field `name`, and what it resolves to, when all copies agree.
fn field_type(
    copies: &[Copy],
    members: &[usize],
    modules: &mut Modules<'_>,
    name: &str,
    helper_cfgs: &mut BTreeSet<String>,
) -> Result<FieldType, &'static str> {
    let helper_file = copies[members[0]].file.clone();
    let mut views = Vec::new();
    let mut first_type = None;
    for index in members {
        let copy = &copies[*index];
        let (declared_in, fields) = struct_of(modules, &copy.owner_file, &copy.owner_name)?;
        let ty = fields
            .into_iter()
            .find(|(field, _)| field == name)
            .map(|(_, ty)| ty)
            .ok_or("the owning type has no such field")?;
        let text = render_type(&ty).ok_or("a field type is not a plain path")?;
        let generics = modules
            .module(&declared_in)
            .map(|module| module.struct_generics(&copy.owner_name).to_vec())
            .unwrap_or_default();
        if let Some(reason) = lifetimes::unnameable(&ty, &generics) {
            return Err(reason);
        }
        let resolved = modules.resolve(&declared_in, &ty);
        views.push((declared_in, resolved, text));
        first_type.get_or_insert(ty);
    }
    agree(
        &views,
        &helper_file,
        "the copies disagree on a field type once aliases and imports are resolved",
    )?;
    let (declared_in, resolved, text) = views.swap_remove(0);
    // The helper writes the type in its own file, which need not be where the struct is.
    let in_helper = if declared_in == helper_file {
        resolved.clone()
    } else {
        first_type
            .as_ref()
            .and_then(|ty| modules.resolve(&helper_file, ty))
    };
    match (&resolved, in_helper) {
        (Some(declared), Some(helper)) if declared.key == helper.key => {
            helper_cfgs.extend(helper.cfgs);
        }
        (None, _) if declared_in == helper_file => {}
        _ => return Err("a field type does not name the same item where the helper is placed"),
    }
    let ty = first_type.ok_or("the owning type has no such field")?;
    Ok(FieldType {
        text,
        key: resolved.map(|resolved| resolved.key),
        ty,
    })
}

/// The file declaring struct `name` and its named fields: the owner's own file first, then the
/// one other Rust file that declares it.
fn struct_of(
    modules: &mut Modules<'_>,
    file: &str,
    name: &str,
) -> Result<(String, Fields), &'static str> {
    modules.load(file);
    match modules
        .module(file)
        .map_or(StructLookup::Missing, |module| module.struct_fields(name))
    {
        StructLookup::Fields(fields) => return Ok((file.to_owned(), fields.to_vec())),
        StructLookup::Ambiguous => return Err("the owning type is declared more than once"),
        StructLookup::Missing => {}
    }
    let mut files = BTreeSet::new();
    for node in modules.state.graph().nodes() {
        if let Some(span) = node.span.as_ref()
            && edits::is_rust(&span.file)
            && span.file != file
        {
            files.insert(span.file.clone());
        }
    }
    let mut found = None;
    for candidate in files {
        modules.load(&candidate);
        match modules
            .module(&candidate)
            .map_or(StructLookup::Missing, |module| module.struct_fields(name))
        {
            StructLookup::Missing => {}
            StructLookup::Fields(fields) if found.is_none() => {
                found = Some((candidate.clone(), fields.to_vec()));
            }
            _ => return Err("the owning type is not in the graph"),
        }
    }
    found.ok_or("the owning type is not in the graph")
}

/// How a field reaches the helper without moving it out of `self` or losing a change to it.
fn passing(
    key: Option<&str>,
    field: &FieldUse,
    receivers: &[Receiver],
    returns_borrow: bool,
) -> Result<Pass, &'static str> {
    if let Some(key) = key.filter(|key| is_copy(key)) {
        return copy_passing(key.starts_with('&'), field, receivers, returns_borrow);
    }
    if !field.receiver_only {
        return Err(
            "a field whose type is not known to be Copy is read by value; passing it would move \
             it out of self",
        );
    }
    if receivers
        .iter()
        .all(|receiver| *receiver == Receiver::Shared)
    {
        Ok(Pass::Shared)
    } else if receivers.iter().all(|receiver| *receiver == Receiver::Mut) {
        Ok(Pass::Mut)
    } else if receivers
        .iter()
        .all(|receiver| *receiver == Receiver::Other)
    {
        Err("the methods take self by value, so whether a field may be borrowed is unclear")
    } else {
        Err(
            "the methods borrow self differently, so a field passed by reference has no single borrow",
        )
    }
}

/// How a field of a `Copy` type reaches the helper. `reference` says the type is `&T`.
///
/// Reading it by value copies it. A method called on it is another matter: from `&mut self` it
/// may change the field (`self.c.make_ascii_uppercase()`), and on a copy that change is lost, so
/// the field is borrowed mutably instead. A call on a copy that the method then returns a borrow
/// of would return a borrow of the helper's own local.
fn copy_passing(
    reference: bool,
    field: &FieldUse,
    receivers: &[Receiver],
    returns_borrow: bool,
) -> Result<Pass, &'static str> {
    if !field.receiver_any {
        return Ok(Pass::Value);
    }
    if returns_borrow && !reference {
        return Err(
            "a Copy field is the receiver of a call in a method that returns a borrow; the \
             helper would return a borrow of its own copy",
        );
    }
    if receivers
        .iter()
        .all(|receiver| *receiver == Receiver::Shared)
    {
        return Ok(Pass::Value);
    }
    if field.receiver_only && receivers.iter().all(|receiver| *receiver == Receiver::Mut) {
        return Ok(Pass::Mut);
    }
    Err(
        "a Copy field is the receiver of a call in a method that takes self mutably or by value; \
         the call may change it, and a copy would lose the change",
    )
}

// ---------------------------------------------------------------------------------------------
// The edits
// ---------------------------------------------------------------------------------------------

fn build_family(
    state: &RepositoryState,
    copies: &[Copy],
    members: &[usize],
    shape: &Shape,
    reserved: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Family, &'static str> {
    let helper_file = copies[members[0]].file.clone();
    let Some(source) = read_source(state.root(), &helper_file) else {
        return Err("the edit does not parse");
    };
    let base = format!("{}_of", copies[members[0]].label);
    let helper = fresh_name(
        state,
        &helper_file,
        &source,
        reserved.get(&helper_file),
        &base,
    )
    .ok_or("no free name for the helper")?;
    let public = members
        .iter()
        .any(|index| copies[*index].file != helper_file);
    let names = shape
        .params
        .iter()
        .map(|param| param.name.clone())
        .collect::<Vec<_>>();
    let arguments = shape
        .params
        .iter()
        .map(|param| format!("{}self.{}", borrow(param.pass), param.name))
        .collect::<Vec<_>>();
    let mut edits = BTreeMap::<String, Vec<ByteEdit>>::new();
    for index in members {
        let copy = &copies[*index];
        let callee = callee(&helper_file, &copy.file, &helper)?;
        add_edit(
            edits.entry(copy.file.clone()).or_default(),
            &ByteEdit::new(
                copy.body_start,
                copy.body_end,
                invocation(
                    &shape
                        .qualifiers
                        .call(&format!("{callee}({})", arguments.join(", "))),
                    &copy.interior,
                ),
            ),
        );
    }
    let body = indent_body(&strip_self(&copies[members[0]].interior, &names));
    let text = helper_source(&source, shape, public, &helper, &body);
    add_edit(
        edits.entry(helper_file.clone()).or_default(),
        &ByteEdit::new(
            source.len(),
            source.len(),
            with_line_endings_of(&source, &text),
        ),
    );
    if !files_parse(state, &edits) {
        return Err("the edit does not parse");
    }
    Ok(Family {
        helper_file,
        helper,
        edits,
        methods: members.to_vec(),
        traits_by_name: false,
    })
}

fn borrow(pass: Pass) -> &'static str {
    match pass {
        Pass::Value => "",
        Pass::Shared => "&",
        Pass::Mut => "&mut ",
    }
}

fn callee(helper_file: &str, method_file: &str, name: &str) -> Result<String, &'static str> {
    if helper_file == method_file {
        return Ok(name.to_owned());
    }
    let module = edits::module_path(helper_file).ok_or("the module path is not a Rust path")?;
    Ok(format!("{module}::{name}"))
}

/// The call that replaces a body, inside the body's own leading and trailing whitespace, so the
/// closing brace stays where it was and the file keeps its line endings.
fn invocation(call: &str, interior: &str) -> String {
    let code = interior.trim();
    let lead_end = interior.len() - interior.trim_start().len();
    let lead = interior.get(..lead_end).unwrap_or_default();
    let trail = interior
        .get(lead_end.saturating_add(code.len())..)
        .unwrap_or_default();
    format!("{lead}{call}{trail}")
}

fn helper_source(source: &str, shape: &Shape, public: bool, name: &str, body: &str) -> String {
    let visibility = if public { "pub(crate) " } else { "" };
    let params = shape
        .params
        .iter()
        .map(|param| {
            let borrow = match (param.pass, shape.lifetime) {
                (Pass::Shared, true) => "&'a ",
                (Pass::Mut, true) => "&'a mut ",
                (pass, _) => borrow(pass),
            };
            format!("{}: {borrow}{}", param.name, param.ty)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let generics = if shape.lifetime { "<'a>" } else { "" };
    let arrow = if shape.ret.is_empty() {
        String::new()
    } else {
        format!(" -> {}", shape.ret)
    };
    let mut attributes = String::new();
    for cfg in &shape.cfgs {
        attributes.push_str("#[");
        attributes.push_str(cfg);
        attributes.push_str("]\n");
    }
    let separator = if source.ends_with('\n') { "\n" } else { "\n\n" };
    let qualifiers = shape.qualifiers.keywords();
    format!(
        "{separator}{attributes}{visibility}{qualifiers}fn {name}{generics}({params}){arrow} {{\n{body}\n}}\n"
    )
}

/// The body at one level of indentation, keeping the relative indentation of its lines.
fn indent_body(body: &str) -> String {
    let lines = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    let common = lines
        .iter()
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| {
            format!(
                "    {}",
                line.get(common..).unwrap_or_else(|| line.trim_start())
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_self(source: &str, fields: &[String]) -> String {
    let tokens = tokenize(source, Language::Rust);
    let significant = tokens
        .iter()
        .filter(|token| !token.is_trivia())
        .collect::<Vec<_>>();
    let mut cursor = 0_usize;
    let mut out = String::new();
    let mut index = 0_usize;
    while index < significant.len() {
        let token = significant[index];
        let field = significant
            .get(index.saturating_add(2))
            .filter(|_| index.saturating_add(2) < significant.len());
        let strips = token.text(source) == "self"
            && significant
                .get(index.saturating_add(1))
                .is_some_and(|dot| dot.text(source) == ".")
            && field.is_some_and(|field| fields.iter().any(|name| name == field.text(source)));
        if strips && let Some(field) = field {
            if let Some(prefix) = source.get(cursor..token.start) {
                out.push_str(prefix);
            }
            cursor = field.start;
            index = index.saturating_add(2);
            continue;
        }
        index = index.saturating_add(1);
    }
    if let Some(rest) = source.get(cursor..) {
        out.push_str(rest);
    }
    out
}

/// `base`, or `base_2`, `base_3`, ... — the first name nothing in the repository uses yet.
fn fresh_name(
    state: &RepositoryState,
    file: &str,
    source: &str,
    reserved: Option<&BTreeSet<String>>,
    base: &str,
) -> Option<String> {
    let mut name = base.to_owned();
    for suffix in 2..=40_u32 {
        let free = !reserved.is_some_and(|taken| taken.contains(&name))
            && !occurs_as_code(state, file, source, &name);
        if free {
            return Some(name);
        }
        name = format!("{base}_{suffix}");
    }
    None
}

/// Whether `name` already occurs as code: in the helper's own file, or in any indexed file.
///
/// A same-named item or import in the helper's module would collide with the new function, and
/// one elsewhere could become ambiguous through a glob import of it.
fn occurs_as_code(state: &RepositoryState, file: &str, source: &str, name: &str) -> bool {
    crate::lexical::occurrences(file, source, name)
        .iter()
        .any(|found| found.context.is_code())
        || !NameNet::scan(state, name, &Explained::new())
            .unexplained
            .is_empty()
}

fn add_edit(slot: &mut Vec<ByteEdit>, edit: &ByteEdit) {
    if let Some(existing) = slot
        .iter_mut()
        .find(|item| item.start == edit.start && item.end == edit.end && item.start == item.end)
    {
        existing.after.push_str(&edit.after);
    } else {
        slot.push(edit.clone());
    }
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

fn accepting(
    state: &RepositoryState,
    copies: &[Copy],
    families: Vec<Family>,
    kept: &mut Vec<Value>,
) -> Vec<Family> {
    let mut accepted = Vec::new();
    for family in families {
        let mut trial = accepted.clone();
        trial.push(family);
        if combined_parses(state, &trial) {
            accepted = trial;
        } else if let Some(last) = trial.last()
            && let Some(index) = last.methods.first()
        {
            kept.push(row(&copies[*index], "the edit does not parse"));
        }
    }
    accepted
}

fn combined_parses(state: &RepositoryState, families: &[Family]) -> bool {
    files_parse(state, &merged(families))
}

/// Every family's edits by file; helpers appended at the same end of file are concatenated.
fn merged(families: &[Family]) -> BTreeMap<String, Vec<ByteEdit>> {
    let mut by_file = BTreeMap::<String, Vec<ByteEdit>>::new();
    for family in families {
        for (file, edits) in &family.edits {
            let slot = by_file.entry(file.clone()).or_default();
            for edit in edits {
                add_edit(slot, edit);
            }
        }
    }
    by_file
}

fn plan_for(state: &RepositoryState, families: &[Family]) -> Result<Value, Value> {
    let mut builder = PlanBuilder::new("share_method_body");
    for (file, edits) in merged(families) {
        let Some(source) = read_source(state.root(), &file) else {
            return Err(super::stale_graph(&file));
        };
        builder = edits::push_edits(builder, &file, &source, &edits)?;
    }
    Ok(builder.build())
}

fn sort_by_place(copies: &[Copy], indexes: &mut [usize]) {
    indexes.sort_by(|&left, &right| {
        (&copies[left].file, copies[left].line, &copies[left].id).cmp(&(
            &copies[right].file,
            copies[right].line,
            &copies[right].id,
        ))
    });
}

fn row(copy: &Copy, reason: &str) -> Value {
    json!({
        "id": copy.id,
        "symbol": copy.label,
        "type": copy.owner_name,
        "file": copy.file,
        "line": copy.line,
        "reason": reason,
    })
}

fn helper_row(copies: &[Copy], family: &Family) -> Value {
    let methods = family
        .methods
        .iter()
        .map(|index| {
            json!({
                "symbol": copies[*index].label,
                "type": copies[*index].owner_name,
                "file": copies[*index].file,
                "line": copies[*index].line,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "helper": family.helper,
        "file": family.helper_file,
        "methods": methods,
    })
}

#[cfg(test)]
mod tests {
    use super::{indent_body, invocation, share_method_body};
    use crate::test_support::{fixture_repository, fixture_state, remove_fixture_path};
    use blazingly_json::{Value, json};

    /// Two shapes in `src/shapes.rs` whose `area` methods are `rect` and `square` (`pub const
    /// fn`, `pub unsafe fn`, ...), each `self.w * self.h`, with `extra` after them.
    fn shapes(rect: &str, square: &str, extra: &str) -> Value {
        let method = |head: &str| {
            format!("    {head} area(&self) -> u32 {{\n        self.w * self.h\n    }}\n")
        };
        let source = format!(
            "pub struct Rect {{\n    pub w: u32,\n    pub h: u32,\n}}\n\nimpl Rect {{\n{}}}\n\npub struct Square {{\n    pub w: u32,\n    pub h: u32,\n}}\n\nimpl Square {{\n{}}}\n{extra}",
            method(rect),
            method(square)
        );
        let root = fixture_repository(
            "share-qualifiers",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
                ),
                ("src/lib.rs", "pub mod shapes;\n"),
                ("src/shapes.rs", &source),
            ],
        );
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let answer = share_method_body(engine.state(), &json!({}));
        remove_fixture_path(&root);
        answer
    }

    /// The text the plan's edits write, one edit per line of the result.
    fn written(answer: &Value) -> String {
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("PLANNED"),
            "{answer:?}"
        );
        let files = answer
            .get("plan")
            .and_then(|plan| plan.get("files"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        files
            .iter()
            .filter_map(|file| file.get("edits").and_then(Value::as_array))
            .flatten()
            .filter_map(|edit| edit.get("after").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_const_method_shares_a_const_helper_its_constants_can_call() {
        let answer = shapes(
            "pub const fn",
            "pub fn",
            "\npub const AREA: u32 = Rect { w: 2, h: 3 }.area();\n",
        );
        let text = written(&answer);
        assert!(
            text.contains("\nconst fn area_of(w: u32, h: u32) -> u32 {"),
            "{text}"
        );
        assert_eq!(text.matches("area_of(self.w, self.h)").count(), 2, "{text}");
    }

    #[test]
    fn unsafe_methods_share_an_unsafe_helper_called_in_unsafe_blocks() {
        let text = written(&shapes("pub unsafe fn", "pub const unsafe fn", ""));
        assert!(
            text.contains("\nconst unsafe fn area_of(w: u32, h: u32) -> u32 {"),
            "{text}"
        );
        assert_eq!(
            text.matches("unsafe { area_of(self.w, self.h) }").count(),
            2,
            "{text}"
        );
        let mixed = written(&shapes("pub unsafe fn", "pub fn", ""));
        assert!(
            mixed.contains("\nfn area_of(w: u32, h: u32) -> u32 {"),
            "{mixed}"
        );
        assert!(!mixed.contains("unsafe {"), "{mixed}");
    }

    #[test]
    fn a_method_that_enables_a_target_feature_keeps_its_body() {
        let answer = shapes(
            "#[target_feature(enable = \"avx2\")]\n    pub fn",
            "pub fn",
            "",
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

    #[test]
    fn a_repository_without_shared_methods_plans_nothing() {
        let state = fixture_state();
        let answer = share_method_body(&state, &json!({}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("NO_EDITS"),
            "{answer:?}"
        );
    }

    #[test]
    fn a_non_string_symbol_is_invalid_args() {
        let state = fixture_state();
        let answer = share_method_body(&state, &json!({"symbol": 1}));
        assert_eq!(
            answer.get("status").and_then(Value::as_str),
            Some("INVALID_ARGS")
        );
    }

    #[test]
    fn the_call_keeps_the_body_whitespace_around_it() {
        let call = "area_of(self.w, self.h)";
        assert_eq!(
            invocation(call, "\r\n        self.w * self.h\r\n    "),
            "\r\n        area_of(self.w, self.h)\r\n    "
        );
        assert_eq!(
            invocation(call, " self.w * self.h "),
            " area_of(self.w, self.h) "
        );
    }

    #[test]
    fn the_helper_body_keeps_its_relative_indentation() {
        assert_eq!(
            indent_body("\n        a\n            .max(b)\n    "),
            "    a\n        .max(b)"
        );
    }
}
