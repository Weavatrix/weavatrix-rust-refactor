//! What the moved code reaches only because it is written inside its old module.
//!
//! A private field, a private method and a private item are visible in the module that declares
//! them and in its descendants. Moved code that used one from inside the old module stops
//! compiling at the destination (E0616 reading a field, E0624 calling a method, E0451 building or
//! matching a struct, E0603 naming an item by path) unless the destination is inside that module
//! too. Free names of siblings are checked in [`super::rust_needs`]; this module checks members
//! of types the moved code uses (`s.x`, `s.secret()`, `S { x }`, `S::secret()`) and absolute
//! paths (`crate::a::secret()`).
//!
//! The check is by name, without types: a private member named like one the moved code uses on
//! a value of a type it also names refuses the move; one whose type the moved code never names
//! leaves the plan `PARTIAL`.

use super::rust_items::{Item, Kind, RustFile};
use super::rust_modules::{self, Files, rust_path};
use super::rust_needs::Context;
use super::text::{self, Before};
use blazingly_json::{Value, json};
use std::collections::BTreeSet;

/// A member only modules inside `module` can reach.
struct Private {
    module: Vec<String>,
    /// The type it belongs to, when the `impl` names one.
    owner: Option<String>,
    member: String,
    field: bool,
}

/// What the destination loses sight of.
#[derive(Default)]
struct Lost {
    members: Vec<Private>,
    /// Structs and unions with a private field: they cannot be built or matched outside.
    sealed: BTreeSet<String>,
}

/// Adds a refusal to `blocked` (or a doubt to `uncertain`) for each private member or path the
/// moved code would lose sight of.
pub(super) fn check(
    context: &Context<'_, '_>,
    files: &mut Files<'_>,
    blocked: &mut Vec<Value>,
    uncertain: &mut Vec<Value>,
) {
    let Some(scope) = context.layout.lost_scope() else {
        return;
    };
    let lost = lost(context, files, &scope);
    members(context, &lost, blocked, uncertain);
    paths(context, files, &scope, blocked, uncertain);
}

/// The private members of every type declared in the modules from `scope` down to the old one.
fn lost(context: &Context<'_, '_>, files: &mut Files<'_>, scope: &[String]) -> Lost {
    let layout = context.layout;
    let mut found = Lost::default();
    for depth in scope.len()..=layout.from.path.len() {
        let Some(module) = layout.from.path.get(..depth) else {
            continue;
        };
        let parsed = if depth == layout.from.path.len() {
            Some(context.source.clone())
        } else {
            rust_modules::module_file(files, &layout.prefix, &layout.root, module)
                .and_then(|file| files.parsed(&file))
        };
        let Some(parsed) = parsed else {
            continue;
        };
        collect(&parsed, module, context, &mut found);
    }
    found
}

fn collect(parsed: &RustFile, module: &[String], context: &Context<'_, '_>, found: &mut Lost) {
    let moving = |item: &Item| module == context.layout.from.path && context.moving.contains(item);
    for item in parsed.items.iter().filter(|item| !moving(item)) {
        let (owner, field) = match item.kind {
            Kind::Struct | Kind::Union => (item.name.clone(), true),
            Kind::Impl => (
                item.impl_target
                    .as_ref()
                    .and_then(|target| target.ident.clone()),
                false,
            ),
            _ => continue,
        };
        if field
            && !item.private_members.is_empty()
            && let Some(name) = &owner
        {
            found.sealed.insert(name.clone());
        }
        for member in &item.private_members {
            found.members.push(Private {
                module: module.to_vec(),
                owner: owner.clone(),
                member: member.clone(),
                field,
            });
        }
    }
}

/// `value.member`, `Type::member`, `Type { .. }` and `Type(..)` in the moved code.
fn members(
    context: &Context<'_, '_>,
    lost: &Lost,
    blocked: &mut Vec<Value>,
    uncertain: &mut Vec<Value>,
) {
    let code = &context.moving.code;
    let words = text::words(code);
    let named = words
        .iter()
        .filter(|(offset, _)| text::before(code, *offset) != Before::Member)
        .map(|(_, word)| *word)
        .collect::<BTreeSet<_>>();
    let mut refused = BTreeSet::new();
    let mut doubted = BTreeSet::new();
    for (offset, word) in &words {
        match text::before(code, *offset) {
            Before::Member => {
                // `.name(` and `.name::<T>(` call a method; anything else reads a field.
                let call = code.get(offset + word.len()..).is_some_and(|rest| {
                    let rest = rest.trim_start();
                    rest.starts_with('(') || rest.starts_with("::")
                });
                for private in lost
                    .members
                    .iter()
                    .filter(|private| private.member == *word && private.field != call)
                {
                    let owner_named = private
                        .owner
                        .as_deref()
                        .is_none_or(|owner| named.contains(owner));
                    let label = label(private);
                    if owner_named {
                        refused.insert(label);
                    } else {
                        doubted.insert(label);
                    }
                }
            }
            Before::Path => {
                let segment = segment_before(code, *offset);
                for private in lost.members.iter().filter(|private| {
                    !private.field && private.member == *word && private.owner.as_deref() == segment
                }) {
                    refused.insert(label(private));
                }
            }
            Before::Other => {
                if lost.sealed.contains(*word) && text::builds(code, *offset, word) {
                    refused.insert(format!("`{word} {{ .. }}` (a private field)"));
                }
            }
        }
    }
    // `w.0` reads a private tuple field: refused when the moved code names the tuple struct
    // (like a named field), doubted when it does not. A receiver whose annotation the moved code
    // writes (`pair: (u32, u32)`, `w: &W`) decides by that type instead.
    for private in lost.members.iter().filter(|private| {
        private
            .member
            .starts_with(|first: char| first.is_ascii_digit())
    }) {
        for receiver in reads_index(code, &private.member) {
            let annotated = receiver.and_then(|receiver| annotation(code, receiver));
            let owner_named = private
                .owner
                .as_deref()
                .is_some_and(|owner| named.contains(owner));
            match (annotated, private.owner.as_deref()) {
                (Some(written), Some(owner)) => {
                    if text::words(written).iter().any(|(_, word)| *word == owner) {
                        refused.insert(label(private));
                    }
                }
                _ if owner_named => {
                    refused.insert(label(private));
                }
                _ => {
                    doubted.insert(label(private));
                }
            }
        }
    }
    let from = context.layout.from.rust_path();
    let to = context.layout.to.rust_path();
    for label in refused {
        blocked.push(json!({
            "name": label,
            "reason": format!(
                "the moved code uses {label}, which is private to {from}; {to} cannot reach it"
            ),
        }));
    }
    for label in doubted {
        uncertain.push(json!({
            "file": context.request.to,
            "reason": format!(
                "the moved code uses a member named like {label}, which is private to {from}; if \
                 the value is of that type, {to} cannot reach it"
            ),
        }));
    }
}

/// Every read of tuple field `index` of a value in `code` (`w.0`, `f().0`, `a[1].0`), not a
/// float literal (`1.0`): the identifier read from, or `None` for another expression.
fn reads_index<'c>(code: &'c str, index: &str) -> Vec<Option<&'c str>> {
    code.match_indices(&format!(".{index}"))
        .filter_map(|(at, found)| {
            let follows = code
                .get(at + found.len()..)
                .and_then(|rest| rest.chars().next())
                .is_none_or(|next| !next.is_ascii_digit());
            let head = code.get(..at).unwrap_or_default();
            let word = head.trim_end_matches(|character: char| {
                character == '_' || character.is_alphanumeric()
            });
            let receiver = head.get(word.len()..).unwrap_or_default();
            if word.len() < head.len() {
                // An identifier, not the integer part of a float.
                (follows && !receiver.starts_with(|first: char| first.is_ascii_digit()))
                    .then_some(Some(receiver))
            } else {
                (follows && head.ends_with([')', ']'])).then_some(None)
            }
        })
        .collect()
}

/// The type annotation the code writes for the binding `name` (`name: &W` in a parameter list
/// or a `let`), as written.
fn annotation<'c>(code: &'c str, name: &str) -> Option<&'c str> {
    text::words(code).into_iter().find_map(|(offset, word)| {
        if word != name || text::before(code, offset) != Before::Other {
            return None;
        }
        let rest = code.get(offset + word.len()..)?.trim_start();
        let written = rest
            .strip_prefix(':')
            .filter(|tail| !tail.starts_with(':'))?;
        let end = written
            .find([',', ')', '=', ';', '{', '|'])
            .unwrap_or(written.len());
        written.get(..end)
    })
}

fn label(private: &Private) -> String {
    let kind = if private.field { "field" } else { "method" };
    match &private.owner {
        Some(owner) => format!(
            "{kind} `{owner}::{}` of {}",
            private.member,
            rust_path(&private.module)
        ),
        None => format!(
            "{kind} `{}` of {}",
            private.member,
            rust_path(&private.module)
        ),
    }
}

/// The path segment right before `offset` in `Type::member`.
fn segment_before(code: &str, offset: usize) -> Option<&str> {
    let head = code
        .get(..offset)?
        .trim_end()
        .strip_suffix("::")?
        .trim_end();
    text::words(head)
        .last()
        .filter(|(start, word)| start + word.len() == head.len())
        .map(|(_, word)| *word)
}

/// `crate::<module>::<item>` paths in the moved code that lead into the lost `scope`.
fn paths(
    context: &Context<'_, '_>,
    files: &mut Files<'_>,
    scope: &[String],
    blocked: &mut Vec<Value>,
    uncertain: &mut Vec<Value>,
) {
    let layout = context.layout;
    let request = context.request;
    for segments in crate_paths(&context.moving.code) {
        let mut module: Vec<String> = Vec::new();
        for segment in &segments {
            let inside = module.starts_with(scope);
            if !inside && !scope.starts_with(&module) {
                break; // the path leads elsewhere; its visibility does not change with the move
            }
            if inside && module == layout.from.path && segment == request.name {
                break; // the moved item itself
            }
            let found =
                rust_modules::item_in(files, &layout.prefix, &layout.root, &module, segment);
            let Some(item) = found else {
                if inside {
                    uncertain.push(json!({
                        "file": request.to,
                        "reason": format!(
                            "the moved code names {}::{segment}, which cannot be proven visible \
                             from {}",
                            rust_path(&module),
                            layout.to.rust_path()
                        ),
                    }));
                }
                break;
            };
            let visible = item
                .vis
                .scope(&module)
                .is_some_and(|reach| layout.to.path.starts_with(&reach));
            if inside && !visible {
                blocked.push(json!({
                    "name": format!("{}::{segment}", rust_path(&module)),
                    "reason": format!(
                        "the moved code names {}::{segment}, which is private to {}; {} cannot \
                         reach it",
                        rust_path(&module),
                        rust_path(&module),
                        layout.to.rust_path()
                    ),
                }));
                break;
            }
            if item.kind != Kind::Mod || item.inline {
                break;
            }
            module.push(segment.clone());
        }
    }
}

/// The segments after `crate::` of every absolute path in `code`.
fn crate_paths(code: &str) -> Vec<Vec<String>> {
    let mut paths = Vec::new();
    for (offset, word) in text::words(code) {
        if word != "crate" || text::before(code, offset) == Before::Path {
            continue;
        }
        let mut rest = code.get(offset + word.len()..).unwrap_or_default();
        let mut segments = Vec::new();
        while let Some(tail) = rest.trim_start().strip_prefix("::") {
            let tail = tail.trim_start();
            let end = tail
                .char_indices()
                .find(|(_, character)| !(*character == '_' || character.is_alphanumeric()))
                .map_or(tail.len(), |(index, _)| index);
            let Some(segment) = tail.get(..end).filter(|segment| !segment.is_empty()) else {
                break;
            };
            segments.push(segment.to_owned());
            rest = tail.get(end..).unwrap_or_default();
        }
        if !segments.is_empty() {
            paths.push(segments);
        }
    }
    paths
}
