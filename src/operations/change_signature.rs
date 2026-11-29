//! Adding and removing a parameter, with the call sites that pass it.
//!
//! The plan edits the declaration and the calls it can prove, and lists everything else. A
//! missed site here is worse than in a rename, where it merely keeps an old name: it keeps an
//! argument the function no longer takes, or binds an argument to the wrong parameter, and in
//! JavaScript or Python nothing complains until it runs. So the plan is `COMPLETE` only when
//! every occurrence of the name in every indexed file is accounted for — the declaration, a
//! proven call it rewrites, or a use the language itself rules out — and every file was read;
//! a single listed occurrence keeps it `PARTIAL`. A Rust doc test that names the function is
//! such an occurrence (`cargo test --doc` compiles it). A default export never is accounted
//! for: its importers call it under names of their own, which a search for its name cannot
//! find, so it is listed as `DEFAULT_EXPORT` and the calls through each linked default import
//! are listed with it.
//!
//! Each edit names what placed it: the declaration's parameter list is `EXTRACTED` (parsed); a
//! call is `RESOLVED` only when a graph edge's resolver bound it (scope, an exact imported-name
//! binding), and `EXTRACTED` when the proof is read from the syntax (an exact `use`/`import`
//! of the declaration behind a name-only edge, a namespace import, a receiver of the owning
//! type). A graph edge that merely matched the name is never `RESOLVED`.
//!
//! So a call is rewritten only on evidence ([`sites`] says which, through the binding in effect
//! at the call that [`scope`] finds), and the argument is chosen the way the call actually binds
//! it ([`args`]): `self` counted by call syntax, Python keyword arguments by name. Every other
//! occurrence of the name in an indexed file — a call the graph did not record, a name a local
//! binding shadows, a receiver of another or unknown type, `f.call(...)`, a function passed as a
//! value, a same-named declaration, a call through an `as` alias ([`imports`]) — lands in
//! `uncertainReferences`.
//!
//! What cannot be made safe is refused rather than planned: a language whose call surgery is not
//! implemented, or a `const` whose type annotation fixes the signature (`NOT_SUPPORTED`); a
//! parameter the body or another parameter's default still reads, or a body that reads
//! `arguments` (`BLOCKED`); a new parameter whose name the body already uses (`CONFLICT`); a Rust
//! parameter without an explicit type (`INVALID_ARGS`). In Rust a `default` is the value each
//! existing call passes, since Rust has no default parameters.

mod args;
mod imports;
mod params;
mod scope;
mod sites;
mod source;

use crate::coordinates::utf16_offset;
use crate::operations::name_net::{Completeness, Provenance};
use crate::operations::signature::removal;
use crate::plan::{PlanBuilder, sha256_of};
use crate::resolve::resolve_symbol;
use args::Surgery;
use blazingly_json::{Value, json};
use params::{Declaration, Receiver};
use sites::Discovery;
use source::Family;
use std::collections::BTreeMap;

/// How many uncertain references an answer lists before it only counts them.
const MOST_UNCERTAIN: usize = 200;

/// What the caller asked for.
enum Change {
    Add {
        name: String,
        default: Option<String>,
        ty: Option<String>,
        value: Option<String>,
    },
    Remove {
        index: usize,
    },
}

/// One replacement waiting to be placed in the plan.
struct Pending {
    range: (usize, usize),
    after: String,
    note: Option<Value>,
    /// What placed it: the parsed declaration, or the proof of the call it rewrites.
    provenance: Provenance,
}

/// Reads the `operation` object, which the contract leaves untyped.
fn change(arguments: &Value) -> Result<Change, Value> {
    let Some(operation) = arguments.get("operation") else {
        return Err(super::invalid_args("change_signature", &["operation"]));
    };
    let text = |key: &str| {
        operation
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    match operation.get("kind").and_then(Value::as_str) {
        Some("add_parameter") => {
            let Some(name) = text("name").filter(|name| is_identifier(name)) else {
                return Err(super::invalid_args("change_signature", &["operation.name"]));
            };
            Ok(Change::Add {
                name,
                default: text("default"),
                ty: text("type"),
                value: text("value"),
            })
        }
        Some("remove_parameter") => {
            let Some(index) = operation
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
            else {
                return Err(super::invalid_args(
                    "change_signature",
                    &["operation.index"],
                ));
            };
            Ok(Change::Remove { index })
        }
        _ => Err(json!({
            "status": "INVALID_ARGS",
            "operation": "change_signature",
            "reason": "operation.kind must be \"add_parameter\" or \"remove_parameter\"",
        })),
    }
}

fn is_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_' || first == '$')
        && characters
            .all(|character| character.is_alphanumeric() || character == '_' || character == '$')
}

fn refusal(status: &str, reason: impl Into<String>) -> Value {
    json!({"status": status, "operation": "change_signature", "reason": reason.into()})
}

/// The 1-based lines of the body where `name` is read as a variable: not as a property
/// (`x.name`), an object or struct key (`{ name: 1 }`), or a Python keyword (`f(name=1)`).
fn body_uses(decl: &Declaration, name: &str) -> Vec<u32> {
    decl.body
        .map(|(start, end)| reads_in(decl, start, end, name))
        .unwrap_or_default()
}

/// The lines of the other parameters (their defaults and types) that read `name`. In
/// JavaScript/TypeScript a parameter's default (`factor = legacy`) or type (`typeof legacy`)
/// sees the parameters before it; Python defaults are evaluated outside the function and Rust
/// has none.
fn parameter_uses(decl: &Declaration, index: usize, name: &str) -> Vec<u32> {
    if decl.family() != Family::Script {
        return Vec::new();
    }
    let mut lines = decl
        .list
        .items
        .iter()
        .enumerate()
        .filter(|(at, _)| *at != index)
        .flat_map(|(_, item)| reads_in(decl, item.start, item.end, name))
        .collect::<Vec<_>>();
    lines.dedup();
    lines
}

/// The lines in `start..end` of the declaration's file where `name` is read as a variable.
fn reads_in(decl: &Declaration, start: usize, end: usize, name: &str) -> Vec<u32> {
    let body = &decl.source.text[start..end];
    let python = decl.family() == Family::Python;
    let mut lines = crate::lexical::occurrences(&decl.path, body, name)
        .into_iter()
        .filter(|found| found.context.is_code())
        .filter(|found| {
            let before = body[..found.start].trim_end();
            let after = body[found.end..].trim_start();
            let member =
                (before.ends_with('.') && !before.ends_with("...")) || before.ends_with("::");
            let opens = before.ends_with('{') || before.ends_with(',');
            let key = !python && opens && after.starts_with(':') && !after.starts_with("::");
            let keyword = python
                && (before.ends_with('(') || before.ends_with(','))
                && after.starts_with('=')
                && !after.starts_with("==");
            !member && !key && !keyword
        })
        .map(|found| decl.source.line_of(start + found.start))
        .collect::<Vec<_>>();
    lines.dedup();
    lines
}

/// Refuses what this engine cannot change safely.
fn check(decl: &Declaration, change: &Change) -> Result<(), Value> {
    let family = decl.family();
    if family == Family::Script
        && decl
            .params
            .first()
            .is_some_and(|param| param.text.starts_with("this"))
    {
        return Err(refusal(
            "NOT_SUPPORTED",
            "a TypeScript `this` parameter is never passed by position; this signature is not \
             rewritten",
        ));
    }
    if decl.body.is_none() {
        return Err(refusal(
            "NOT_SUPPORTED",
            format!(
                "{}:{}: the declaration has no body whose extent is proven (an abstract method, an \
                 overload or interface signature, or an unreadable body). Whether the body reads a \
                 parameter cannot be checked, and implementations elsewhere would not change.",
                decl.path, decl.line
            ),
        ));
    }
    if family == Family::Python
        && decl
            .params
            .iter()
            .any(|param| param.variadic || param.text.contains("lambda"))
    {
        return Err(refusal(
            "NOT_SUPPORTED",
            "the Python signature has *args, **kwargs, a bare * or / marker, or a lambda default; \
             which call argument binds to which parameter is not rewritten safely",
        ));
    }
    match change {
        Change::Remove { index } => check_remove(decl, *index),
        Change::Add {
            name,
            default,
            ty,
            value,
        } => {
            check_add(decl, name, default.as_deref(), ty.as_deref())?;
            // Passing a value at each call changes what `arguments` sees.
            if value.is_some() {
                reads_arguments(decl)?;
            }
            Ok(())
        }
    }
}

fn check_remove(decl: &Declaration, index: usize) -> Result<(), Value> {
    let Some(param) = decl.params.get(index) else {
        return Err(json!({
            "status": "NO_CHANGE",
            "reason": format!(
                "{} declares {} parameter(s); index {index} is not one of them",
                decl.name,
                decl.params.len()
            ),
        }));
    };
    if index == 0 && decl.receiver != Receiver::None {
        return Err(refusal(
            "NOT_SUPPORTED",
            "parameter 0 is the method's receiver (self/cls), which cannot be removed",
        ));
    }
    if param.variadic {
        return Err(refusal(
            "NOT_SUPPORTED",
            "a rest or variadic parameter collects any number of arguments; removing it is not \
             a single-argument edit",
        ));
    }
    if param.property {
        return Err(json!({
            "status": "BLOCKED",
            "reason": "the parameter is a TypeScript parameter property, which also declares a \
                       class field; removing it removes the field",
            "uses": [{"kind": "PARAMETER_PROPERTY", "file": decl.path, "line": decl.line}],
        }));
    }
    let uses = param
        .names
        .iter()
        .flat_map(|name| {
            let mut lines = body_uses(decl, name);
            lines.extend(parameter_uses(decl, index, name));
            lines.into_iter().map(move |line| {
                json!({
                    "kind": "PARAMETER_STILL_USED",
                    "file": decl.path,
                    "line": line,
                    "name": name,
                })
            })
        })
        .collect::<Vec<_>>();
    if uses.is_empty() {
        return reads_arguments(decl);
    }
    Err(json!({
        "status": "BLOCKED",
        "reason": format!(
            "the body or another parameter's default still reads `{}`; removing the parameter \
             would leave an unresolved name (or silently bind an outer one). Remove those uses \
             first.",
            param.names.join("`, `")
        ),
        "uses": uses,
    }))
}

/// JavaScript's `arguments` reads the arguments by position, so a call that passes one fewer
/// (or one more) changes what `arguments[i]` and `arguments.length` see.
fn reads_arguments(decl: &Declaration) -> Result<(), Value> {
    let lines = if decl.family() == Family::Script {
        body_uses(decl, "arguments")
    } else {
        Vec::new()
    };
    if lines.is_empty() {
        return Ok(());
    }
    Err(json!({
        "status": "BLOCKED",
        "reason": "the body reads the `arguments` object, which sees arguments by position; \
                   changing how many each call passes changes what it reads",
        "uses": lines
            .into_iter()
            .map(|line| json!({"kind": "ARGUMENTS_OBJECT", "file": decl.path, "line": line}))
            .collect::<Vec<_>>(),
    }))
}

fn check_add(
    decl: &Declaration,
    name: &str,
    default: Option<&str>,
    ty: Option<&str>,
) -> Result<(), Value> {
    match decl.family() {
        Family::Rust if ty.is_none() => {
            return Err(json!({
                "status": "INVALID_ARGS",
                "operation": "change_signature",
                "invalid": ["operation.type"],
                "reason": "a Rust parameter needs operation.type; the type is never invented. Pass \
                           operation.default (or operation.value) for the argument each existing \
                           call should pass.",
            }));
        }
        Family::Script if decl.params.last().is_some_and(|param| param.variadic) => {
            return Err(refusal(
                "NOT_SUPPORTED",
                "the last parameter is a rest parameter; nothing can follow it",
            ));
        }
        Family::Python if default.is_none() && decl.params.iter().any(|param| param.optional) => {
            return Err(refusal(
                "NOT_SUPPORTED",
                "a Python parameter without a default cannot follow one with a default; pass \
                 operation.default",
            ));
        }
        _ => {}
    }
    if decl
        .params
        .iter()
        .any(|param| param.names.iter().any(|existing| existing == name))
    {
        return Err(json!({
            "status": "CONFLICT",
            "reason": format!("`{name}` is already a parameter of {}", decl.name),
            "conflicts": [{"kind": "PARAMETER_EXISTS", "file": decl.path, "line": decl.line}],
        }));
    }
    let captured = body_uses(decl, name);
    if captured.is_empty() {
        return Ok(());
    }
    Err(json!({
        "status": "CONFLICT",
        "reason": format!(
            "the body already reads `{name}` from an outer scope; a parameter of that name would \
             capture it and change what the body computes"
        ),
        "conflicts": captured
            .into_iter()
            .map(|line| json!({"kind": "NAME_CAPTURED", "file": decl.path, "line": line}))
            .collect::<Vec<_>>(),
    }))
}

/// The declared text of a new parameter.
fn declared(family: Family, name: &str, default: Option<&str>, ty: Option<&str>) -> String {
    match (family, ty, default) {
        (Family::Rust, ty, _) => format!("{name}: {}", ty.unwrap_or_default()),
        (Family::Python, None, Some(value)) => format!("{name}={value}"),
        (_, Some(ty), Some(value)) => format!("{name}: {ty} = {value}"),
        (_, Some(ty), None) => format!("{name}: {ty}"),
        (_, None, Some(value)) => format!("{name} = {value}"),
        (_, None, None) => name.to_owned(),
    }
}

/// The declaration's own edit.
fn declaration_edit(decl: &Declaration, change: &Change) -> Option<Pending> {
    let list = &decl.list;
    match change {
        Change::Remove { index } => Some(Pending {
            range: removal(&list.items, *index)?,
            after: String::new(),
            note: None,
            provenance: Provenance::Extracted,
        }),
        Change::Add {
            name, default, ty, ..
        } => {
            let text = declared(decl.family(), name, default.as_deref(), ty.as_deref());
            let (range, after) = list.items.last().map_or_else(
                || ((list.open, list.close + 1), format!("({text})")),
                |item| ((item.start, item.end), format!("{}, {text}", item.text)),
            );
            Some(Pending {
                range,
                after,
                note: None,
                provenance: Provenance::Extracted,
            })
        }
    }
}

/// The edit (or the report) at every proven call site.
fn call_edits(
    decl: &Declaration,
    change: &Change,
    discovery: &Discovery,
    edits: &mut BTreeMap<String, Vec<Pending>>,
    uncertain: &mut Vec<Value>,
) {
    for site in &discovery.sites {
        let surgery = match change {
            Change::Remove { index } => args::remove(decl, site, *index),
            Change::Add {
                name,
                default,
                value,
                ..
            } => {
                let passed = value.as_deref().or(if decl.family() == Family::Rust {
                    default.as_deref()
                } else {
                    None
                });
                match (passed, default) {
                    (Some(passed), _) => args::append(decl, site, name, passed),
                    (None, Some(_)) => {
                        if let Some(risk) = args::defaulted_addition_risk(decl, site) {
                            uncertain.push(risk);
                        }
                        Surgery::Unchanged
                    }
                    (None, None) => Surgery::Refused(json!({
                        "file": site.file,
                        "line": site.line,
                        "context": site.context,
                        "kind": "VALUE_REQUIRED",
                        "reason": "the parameter has no default, so this call needs an argument \
                                   that only you can choose (pass operation.value)",
                    })),
                }
            }
        };
        match surgery {
            Surgery::Edit { range, after, note } => {
                edits.entry(site.file.clone()).or_default().push(Pending {
                    range,
                    after,
                    note: Some(note),
                    provenance: site.evidence.provenance(),
                });
            }
            Surgery::Unchanged => {}
            Surgery::Refused(entry) => uncertain.push(entry),
        }
    }
}

/// Orders one file's edits and drops those another edit already deletes (an inner call inside
/// an argument that goes). A partial overlap cannot be applied, so the later edit is reported.
fn settle(
    file: &str,
    text: &str,
    mut pending: Vec<Pending>,
    uncertain: &mut Vec<Value>,
) -> Vec<Pending> {
    pending.sort_by_key(|edit| (edit.range.0, std::cmp::Reverse(edit.range.1)));
    let mut kept: Vec<Pending> = Vec::new();
    for edit in pending {
        if let Some(last) = kept.last() {
            let contained = edit.range.0 >= last.range.0 && edit.range.1 <= last.range.1;
            if contained && last.after.is_empty() {
                continue;
            }
            if edit.range.0 < last.range.1 {
                let line = text[..edit.range.0.min(text.len())].matches('\n').count() + 1;
                uncertain.push(json!({
                    "file": file,
                    "line": line,
                    "context": "CODE",
                    "kind": "OVERLAPPING_EDIT",
                    "reason": "this call overlaps another rewritten call and was left unchanged",
                }));
                continue;
            }
        }
        kept.push(edit);
    }
    kept
}

/// The (line, byte column) of a byte offset, both 1-based.
fn position_of(text: &str, offset: usize) -> (u32, u32) {
    let before = &text[..offset.min(text.len())];
    let line = u32::try_from(before.matches('\n').count() + 1).unwrap_or(u32::MAX);
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    (
        line,
        u32::try_from(offset - line_start + 1).unwrap_or(u32::MAX),
    )
}

/// The plan coordinates of a byte range, or `None` when it cannot be expressed exactly.
fn coordinates(text: &str, range: (usize, usize)) -> Option<(u32, u32, u32, u32, &str)> {
    let (start_line, start_column) = position_of(text, range.0);
    let (end_line, end_column) = position_of(text, range.1);
    let start_char = utf16_offset(text, start_line, start_column).ok()?;
    let end_char = utf16_offset(text, end_line, end_column).ok()?;
    Some((
        start_line,
        start_char,
        end_line,
        end_char,
        text.get(range.0..range.1)?,
    ))
}

/// Builds the plan and the answer.
fn answer(decl: &Declaration, change: &Change, discovery: &Discovery) -> Value {
    let mut uncertain = discovery.uncertain.clone();
    let mut edits: BTreeMap<String, Vec<Pending>> = BTreeMap::new();
    let Some(own) = declaration_edit(decl, change) else {
        return refusal("NO_CHANGE", "nothing to remove");
    };
    if discovery
        .sources
        .get(&decl.path)
        .is_some_and(|source| source.text != decl.source.text)
    {
        return super::stale_graph(&decl.path);
    }
    edits.entry(decl.path.clone()).or_default().push(own);
    call_edits(decl, change, discovery, &mut edits, &mut uncertain);

    let mut builder = PlanBuilder::new("change_signature");
    let mut call_sites = Vec::new();
    let mut unbacked = 0_usize;
    for (file, pending) in edits {
        let text = if file == decl.path {
            decl.source.text.as_str()
        } else if let Some(source) = discovery.sources.get(&file) {
            source.text.as_str()
        } else {
            continue;
        };
        builder = builder.file(&file, &sha256_of(text));
        for edit in settle(&file, text, pending, &mut uncertain) {
            let Some((start_line, start_char, end_line, end_char, before)) =
                coordinates(text, edit.range)
            else {
                if edit.note.is_none() {
                    return refusal(
                        "NOT_SUPPORTED",
                        "the declaration's edit cannot be expressed in plan coordinates",
                    );
                }
                uncertain.push(json!({
                    "file": file,
                    "kind": "EDIT_UNEXPRESSIBLE",
                    "reason": "this call's edit cannot be expressed in plan coordinates",
                }));
                continue;
            };
            builder = builder.edit(
                start_line,
                start_char,
                end_line,
                end_char,
                before,
                edit.after.as_str(),
                edit.provenance.as_str(),
            );
            unbacked += usize::from(!edit.provenance.is_backed());
            call_sites.extend(edit.note);
        }
    }
    if builder.is_empty() {
        return refusal("NO_CHANGE", "the requested change produced no edit");
    }
    let mut answer = report(
        decl,
        change,
        call_sites,
        Doubts {
            uncertain,
            unbacked,
        },
        builder,
    );
    if let Some(object) = answer.as_object_mut() {
        // In Rust, `x.name(...)` cannot reach a free function and `name(...)` cannot reach a
        // method: those occurrences are other symbols, counted rather than listed.
        object.insert("otherSymbolCount".to_owned(), Value::from(discovery.other));
    }
    answer
}

/// What a plan leaves unproven: the sites it lists, and how many of its edits only a text match
/// places.
struct Doubts {
    uncertain: Vec<Value>,
    unbacked: usize,
}

fn report(
    decl: &Declaration,
    change: &Change,
    call_sites: Vec<Value>,
    doubts: Doubts,
    builder: PlanBuilder,
) -> Value {
    let Doubts {
        mut uncertain,
        unbacked,
    } = doubts;
    let key = |entry: &Value| {
        (
            entry
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            entry
                .get("line")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        )
    };
    uncertain.sort_by_key(key);
    uncertain.dedup();
    let count = uncertain.len();
    uncertain.truncate(MOST_UNCERTAIN);
    // Every occurrence of the name was examined: each one listed is a call this plan could not
    // prove is, or is not, of this declaration, or a proven call it could not rewrite.
    let completeness = Completeness::from_evidence(unbacked, count);
    let requested = match change {
        Change::Remove { index } => json!({
            "kind": "remove_parameter",
            "index": index,
            "parameter": decl.params.get(*index).map(|param| param.text.clone()),
        }),
        Change::Add { name, .. } => json!({"kind": "add_parameter", "parameter": name}),
    };
    json!({
        "status": "PLANNED",
        "completeness": completeness.as_str(),
        "backend": "graph+lexical",
        "symbol": decl.name,
        "declaration": decl.path,
        "language": decl.family().name(),
        "change": requested,
        "callSites": Value::Array(call_sites),
        "uncertainReferences": uncertain,
        "uncertainCount": count,
        "truncated": count > MOST_UNCERTAIN,
        "plan": builder.build(),
        "warnings": if completeness.is_complete() {
            Vec::new()
        } else {
            vec!["GRAPH_PROVEN_CALL_SITES_ONLY"]
        },
        "next": if completeness.is_complete() {
            "apply with apply_edit_plan (preview -> confirm). Every occurrence of the name in the \
             indexed files is the declaration, a call this plan rewrites, or a use the language \
             rules out."
        } else {
            "apply with apply_edit_plan (preview -> confirm). Review every uncertainReference \
             first: each is an occurrence this could not prove is, or is not, a call of this \
             declaration, or a call it could not rewrite, and none of them was edited."
        },
    })
}

pub(super) fn change_signature(
    state: &weavatrix_rust::RepositoryState,
    arguments: &Value,
) -> Value {
    let Some(symbol) = arguments.get("symbol").and_then(Value::as_str) else {
        return super::invalid_args("change_signature", &["symbol", "operation"]);
    };
    let change = match change(arguments) {
        Ok(change) => change,
        Err(refusal) => return refusal,
    };
    let Some(index) = resolve_symbol(state.graph(), symbol) else {
        return super::not_found(state.graph(), symbol);
    };
    let Some(node) = state.graph().node_at(index) else {
        return super::not_found(state.graph(), symbol);
    };
    let decl = match Declaration::read(state, index, node) {
        Ok(decl) => decl,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = check(&decl, &change) {
        return refusal;
    }
    let discovery = sites::discover(state, &decl);
    answer(&decl, &change, &discovery)
}

#[cfg(test)]
mod tests {
    use super::source::{Family, Source};

    fn parameters(source: &str, path: &str, name: &str) -> Vec<String> {
        let parsed = Source::new(source.to_owned(), path, Family::of(path).expect("family"));
        let index = (0..parsed.code.len())
            .find(|index| parsed.text_of(*index) == name)
            .expect("name");
        parsed
            .list_after(index)
            .map(|list| list.items.into_iter().map(|item| item.text).collect())
            .unwrap_or_default()
    }

    #[test]
    fn a_declaration_yields_its_parameters() {
        assert_eq!(
            parameters(
                "export function run(one, two) {\n  return one;\n}\n",
                "a.js",
                "run"
            ),
            ["one", "two"]
        );
    }

    #[test]
    fn a_generic_declaration_yields_the_parameters_not_the_type_arguments() {
        let items = parameters(
            "export function run<T, U>(one: T, two: Map<T, U>) {}\n",
            "a.ts",
            "run",
        );
        assert_eq!(items, ["one: T", "two: Map<T, U>"]);
    }

    #[test]
    fn a_nested_generic_closes_on_a_shift_token() {
        let items = parameters(
            "fn run<T: Into<Vec<u8>>>(one: T, two: u8) {}\n",
            "a.rs",
            "run",
        );
        assert_eq!(items, ["one: T", "two: u8"]);
    }

    #[test]
    fn an_optional_call_is_read_as_a_call() {
        assert_eq!(parameters("f?.(1, 2)\n", "a.js", "f"), ["1", "2"]);
    }

    #[test]
    fn kotlin_and_go_have_no_call_surgery() {
        assert!(Family::of("App.kt").is_none());
        assert!(Family::of("main.go").is_none());
        assert_eq!(Family::of("lib.rs"), Some(Family::Rust));
    }

    #[test]
    fn a_rust_signature_takes_the_given_type_and_never_invents_one() {
        let state = crate::test_support::fixture_state();
        let Some(id) = state.graph().nodes().iter().find_map(|node| {
            (node.label.trim_end_matches("()") == "used").then(|| node.id.as_str().to_owned())
        }) else {
            return;
        };
        let untyped = super::change_signature(
            &state,
            &blazingly_json::json!({
                "symbol": id,
                "operation": {"kind": "add_parameter", "name": "extra"},
            }),
        );
        assert_eq!(
            untyped
                .get("status")
                .and_then(blazingly_json::Value::as_str),
            Some("INVALID_ARGS"),
            "{untyped:?}"
        );
        let typed = super::change_signature(
            &state,
            &blazingly_json::json!({
                "symbol": id,
                "operation": {"kind": "add_parameter", "name": "extra", "type": "u64", "value": "7"},
            }),
        );
        assert_eq!(
            typed.get("status").and_then(blazingly_json::Value::as_str),
            Some("PLANNED"),
            "{typed:?}"
        );
        let plan =
            blazingly_json::to_string(typed.get("plan").unwrap_or(&blazingly_json::Value::Null))
                .unwrap_or_default();
        assert!(plan.contains("extra: u64"), "{plan}");
        assert!(
            plan.contains("\"after\":\"1, 7\""),
            "the proven call passes the value: {plan}"
        );
    }
}
