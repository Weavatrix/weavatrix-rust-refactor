//! Whether anything outside the copies' own declarations could still mean the copy that goes.
//!
//! The graph's use edges miss a call inside a macro argument, a function passed as a callback
//! or a `key=`, an `export { name }` clause, a static initializer. The repository-wide
//! [`NameNet`] sees every one of them as an occurrence of the name. An occurrence is let go only
//! when it provably means a copy that stays:
//!
//! * it sits inside one of the copies' own declarations (its name, its docs, a recursive call);
//! * it is reached through a module path (`side_g::name`, `use crate::side_g::{name}`) whose
//!   module is exactly one indexed file, that file declares a kept copy at its top level, and it
//!   is not the candidate's module;
//! * or it is a bare name in a file where the kept copy is in scope — declared in that file, or
//!   targeted by a graph use edge on that line — and no glob import could bring the candidate in.
//!
//! Anything else — the candidate's own file, a receiver expression (`f().name`), a path through
//! the candidate's module, every string, comment and unreadable file — keeps the copy.

use super::members::Decl;
use super::scope::{
    Modules, Qualifier, Sources, imports_a_glob, is_rust, module_name, qualifier, rust_use_head,
    use_module,
};
use crate::lexical::RepoOccurrence;
use crate::operations::name_net::NameNet;

/// Code occurrences in `decl`'s own file, outside every copy's declaration: uses the graph
/// missed, and so a reason to keep that copy.
pub(super) fn own_file(net: &NameNet, decl: &Decl, family: &[&Decl]) -> NameNet {
    NameNet {
        unexplained: net
            .unexplained
            .iter()
            .filter(|found| {
                found.file == decl.file
                    && !family.iter().any(|member| {
                        member.covers(&found.file, found.occurrence.start, found.occurrence.end)
                    })
            })
            .cloned()
            .collect(),
        text: Vec::new(),
        unreadable: Vec::new(),
    }
}

/// What the copy that goes is checked against.
pub(super) struct Scope<'a> {
    pub candidate: &'a Decl,
    /// Every copy with the same text, whatever its attributes.
    pub family: &'a [&'a Decl],
    /// The copies that stay.
    pub kept: &'a [&'a Decl],
    pub modules: &'a Modules,
}

/// Every occurrence that could still mean the candidate once it is gone.
pub(super) fn unexplained(net: &NameNet, scope: &Scope<'_>, sources: &mut Sources<'_>) -> NameNet {
    let mut remaining = |found: &[RepoOccurrence]| {
        found
            .iter()
            .filter(|occurrence| !explained(scope, &net.unexplained, occurrence, sources))
            .cloned()
            .collect::<Vec<_>>()
    };
    NameNet {
        unexplained: remaining(&net.unexplained),
        text: remaining(&net.text),
        unreadable: net.unreadable.clone(),
    }
}

fn explained(
    scope: &Scope<'_>,
    code_occurrences: &[RepoOccurrence],
    found: &RepoOccurrence,
    sources: &mut Sources<'_>,
) -> bool {
    let at = &found.occurrence;
    let candidate = scope.candidate;
    if candidate.covers(&found.file, at.start, at.end) {
        return true;
    }
    let inside = scope
        .family
        .iter()
        .find(|member| member.covers(&found.file, at.start, at.end));
    if !at.context.is_code() {
        // The copies' docs and strings are the same text as the candidate's own.
        return inside.is_some();
    }
    if inside.is_some_and(|member| member.file == candidate.file) {
        return inside.and_then(|member| name_token(member, code_occurrences)) == Some(at.start);
    }
    if inside.is_none() && found.file == candidate.file {
        return false;
    }
    let Some(code) = sources.code(&found.file) else {
        return false;
    };
    match reach(&code, found) {
        Qualifier::Path(module) => module_proves(scope, &module),
        Qualifier::Unknown => false,
        Qualifier::Bare if inside.is_some() => true,
        Qualifier::Bare => {
            let declared_here = scope
                .kept
                .iter()
                .any(|kept| kept.top_level && kept.file == found.file);
            !imports_a_glob(&found.file, &code, declared_here) && in_scope_of_kept(scope, found)
        }
    }
}

/// The first code occurrence inside a declaration: its own name.
fn name_token(member: &Decl, code: &[RepoOccurrence]) -> Option<usize> {
    code.iter()
        .filter(|found| {
            found.file == member.file
                && found.occurrence.start >= member.start
                && found.occurrence.end <= member.end
        })
        .map(|found| found.occurrence.start)
        .min()
}

/// How the occurrence is reached: bare, through a module, or through something unreadable.
fn reach(code: &str, found: &RepoOccurrence) -> Qualifier {
    let start = found.occurrence.start;
    if start > code.len() || !code.is_char_boundary(start) {
        return Qualifier::Unknown;
    }
    if is_rust(&found.file)
        && let Some(head) = rust_use_head(code, start)
    {
        return use_module(head);
    }
    qualifier(code, start)
}

/// A module path proves the kept copy when the module is one file, that file declares a kept
/// copy at its top level, and it is not the candidate's module.
fn module_proves(scope: &Scope<'_>, module: &str) -> bool {
    module_name(&scope.candidate.file).as_deref() != Some(module)
        && scope.modules.unique(module)
        && scope
            .kept
            .iter()
            .any(|kept| kept.top_level && module_name(&kept.file).as_deref() == Some(module))
}

/// A bare name resolves to the kept copy declared in its file, or to the one a graph use edge
/// on its line targets.
fn in_scope_of_kept(scope: &Scope<'_>, found: &RepoOccurrence) -> bool {
    let line = found.occurrence.line;
    scope.kept.iter().any(|kept| {
        (kept.top_level && kept.file == found.file)
            || kept
                .uses
                .iter()
                .any(|(file, first, last)| *file == found.file && *first <= line && line <= *last)
    })
}
