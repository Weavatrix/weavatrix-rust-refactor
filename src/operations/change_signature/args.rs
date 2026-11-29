//! Argument surgery at one proven call site.
//!
//! The parameter index is the declaration's: `self` counts in a Rust or Python method. A call
//! that passes the receiver in its syntax (`x.m(a)`) has one argument fewer, so its argument
//! `i - 1` is parameter `i`; a call that passes it explicitly (`T::m(x, a)`, `T.m(x, a)`) does
//! not. Python arguments are matched by keyword first, then by position. Anything that hides
//! which argument is which (a spread, `*args`, `**kwargs`, a closure whose commas split the list)
//! is reported, not edited.

use super::params::{Declaration, Receiver};
use super::sites::Site;
use super::source::Family;
use crate::operations::signature::{Item, removal};
use blazingly_json::{Value, json};

/// The outcome at one call site.
pub(super) enum Surgery {
    /// Replace `range` with `after`.
    Edit {
        range: (usize, usize),
        after: String,
        note: Value,
    },
    /// The call is already correct (it does not pass the parameter).
    Unchanged,
    /// The call could not be rewritten safely.
    Refused(Value),
}

fn refused(site: &Site, kind: &str, reason: &str) -> Surgery {
    Surgery::Refused(json!({
        "file": site.file,
        "line": site.line,
        "context": site.context,
        "kind": kind,
        "reason": reason,
    }))
}

/// `name` when the item is a Python keyword argument `name=value`.
fn keyword(item: &Item) -> Option<&str> {
    let text = item.text.trim_start();
    let end = text
        .char_indices()
        .find(|(_, character)| !(character.is_alphanumeric() || *character == '_'))
        .map_or(text.len(), |(index, _)| index);
    let (name, rest) = text.split_at(end);
    let rest = rest.trim_start();
    (!name.is_empty() && rest.starts_with('=') && !rest.starts_with("==")).then_some(name)
}

/// Why the argument list cannot be split reliably, if it cannot.
fn unreadable(decl: &Declaration, items: &[Item]) -> Option<(&'static str, &'static str)> {
    // Rust has no spread: a leading `*` there dereferences one argument.
    if decl.family() != Family::Rust && items.iter().any(|item| item.spread) {
        return Some((
            "SPREAD_ARGUMENT",
            "the call spreads its arguments, so which one sits at this index is only known at \
             run time",
        ));
    }
    let closure = match decl.family() {
        Family::Rust => items.iter().any(|item| item.text.contains('|')),
        Family::Python => items
            .iter()
            .any(|item| item.text.split_whitespace().any(|word| word == "lambda")),
        Family::Script => false,
    };
    closure.then_some((
        "CALL_UNPARSED",
        "a closure among the arguments makes the comma split unreliable",
    ))
}

/// How many arguments a call passes when every parameter is passed positionally.
fn expected(decl: &Declaration, site: &Site) -> usize {
    decl.params.len() - usize::from(implicit(decl, site))
}

fn implicit(decl: &Declaration, site: &Site) -> bool {
    match decl.receiver {
        Receiver::None => false,
        Receiver::Class => true,
        Receiver::Instance => site.implicit_receiver,
    }
}

/// Removes the argument for declared parameter `index`.
pub(super) fn remove(decl: &Declaration, site: &Site, index: usize) -> Surgery {
    let items = &site.list.items;
    if let Some((kind, reason)) = unreadable(decl, items) {
        return refused(site, kind, reason);
    }
    let Some(position) = index.checked_sub(usize::from(implicit(decl, site))) else {
        return refused(site, "RECEIVER_ARGUMENT", "the receiver cannot be removed");
    };
    let target = match decl.family() {
        Family::Python => match python_target(decl, site, index, position) {
            Ok(target) => target,
            Err(surgery) => return surgery,
        },
        Family::Rust => {
            if items.len() != expected(decl, site) {
                return refused(
                    site,
                    "ARITY_MISMATCH",
                    "the call passes a different number of arguments than the declaration takes",
                );
            }
            Some(position)
        }
        Family::Script => (position < items.len()).then_some(position),
    };
    let Some(target) = target else {
        return Surgery::Unchanged;
    };
    let Some(range) = removal(items, target) else {
        return Surgery::Unchanged;
    };
    Surgery::Edit {
        range,
        after: String::new(),
        note: json!({
            "file": site.file,
            "line": site.line,
            "removed": items[target].text.trim(),
            "evidence": site.evidence.as_str(),
            "provenance": site.evidence.provenance().as_str(),
        }),
    }
}

/// The item to remove in a Python call: the keyword argument by name, else the positional one.
fn python_target(
    decl: &Declaration,
    site: &Site,
    index: usize,
    position: usize,
) -> Result<Option<usize>, Surgery> {
    let items = &site.list.items;
    let positional = items
        .iter()
        .take_while(|item| keyword(item).is_none())
        .count();
    if items[positional..]
        .iter()
        .any(|item| keyword(item).is_none())
    {
        return Err(refused(
            site,
            "CALL_UNPARSED",
            "a positional argument follows a keyword argument",
        ));
    }
    let declared = decl
        .params
        .iter()
        .flat_map(|param| param.names.iter().map(String::as_str))
        .collect::<Vec<_>>();
    if positional > expected(decl, site)
        || items[positional..]
            .iter()
            .filter_map(keyword)
            .any(|name| !declared.contains(&name))
    {
        return Err(refused(
            site,
            "ARITY_MISMATCH",
            "the call's arguments do not match the declared parameters",
        ));
    }
    let name = decl.params[index].names.first().map(String::as_str);
    if let Some(found) = items
        .iter()
        .position(|item| keyword(item).is_some() && keyword(item) == name)
    {
        return Ok(Some(found));
    }
    Ok((position < positional).then_some(position))
}

/// Appends `value` for a new last parameter named `name`.
pub(super) fn append(decl: &Declaration, site: &Site, name: &str, value: &str) -> Surgery {
    let list = &site.list;
    if let Some((kind, reason)) = unreadable(decl, &list.items) {
        return refused(site, kind, reason);
    }
    let passed = list.items.len();
    let wanted = expected(decl, site);
    let after = match decl.family() {
        // Passed by keyword, which is correct however many optional parameters the call omits.
        Family::Python => format!("{name}={value}"),
        Family::Script if passed < wanted => {
            return refused(
                site,
                "CALL_OMITS_OPTIONAL",
                "the call omits optional arguments, so a value appended here would bind to an \
                 earlier parameter",
            );
        }
        Family::Script | Family::Rust if passed != wanted => {
            return refused(
                site,
                "ARITY_MISMATCH",
                "the call passes a different number of arguments than the declaration takes",
            );
        }
        Family::Script | Family::Rust => value.to_owned(),
    };
    let (range, text) = list.items.last().map_or_else(
        || ((list.open, list.close + 1), format!("({after})")),
        |item| ((item.start, item.end), format!("{}, {after}", item.text)),
    );
    Surgery::Edit {
        range,
        after: text,
        note: json!({
            "file": site.file,
            "line": site.line,
            "added": after,
            "evidence": site.evidence.as_str(),
            "provenance": site.evidence.provenance().as_str(),
        }),
    }
}

/// Why a proven call keeps working only by accident after a defaulted parameter is added, if
/// it does: extra arguments (JavaScript ignores them today) would bind to the new parameter.
pub(super) fn defaulted_addition_risk(decl: &Declaration, site: &Site) -> Option<Value> {
    let items = &site.list.items;
    if let Some((kind, reason)) = unreadable(decl, items) {
        return Some(json!({
            "file": site.file,
            "line": site.line,
            "context": site.context,
            "kind": kind,
            "reason": reason,
        }));
    }
    (decl.family() == Family::Script && items.len() > expected(decl, site)).then(|| {
        json!({
            "file": site.file,
            "line": site.line,
            "context": site.context,
            "kind": "EXTRA_ARGUMENTS",
            "reason": "the call passes more arguments than are declared; the extra one would \
                       bind to the new parameter instead of its default",
        })
    })
}
