//! Whether anything outside the copies' own declarations could still mean the copy that goes.
//!
//! The graph's use edges miss a call inside a macro argument, a function passed as a callback
//! or a `key=`, an `export { name }` clause, a static initializer. The repository-wide
//! [`NameNet`] sees every one of them as an occurrence of the name. An occurrence is let go only
//! when it provably means a copy that stays:
//!
//! * it sits inside one of the copies' own declarations (its name, its docs, a recursive call);
//! * it is reached through a module path (`side_g::name`, `use crate::side_g::{name}`) whose
//!   module is exactly one indexed file, that file declares a kept copy at its top level, it is
//!   not the candidate's module, and no alias (`use crate::side_b as side_g;`) or, in Python and
//!   JavaScript, other binding gives the module's name another meaning;
//! * or it is a bare name in a file where the kept copy is in scope — declared in that file, or
//!   targeted by a graph use edge on that line — and no glob import could bring the candidate in.
//!
//! A name among an import's names (`use crate::side_b::{other, name};` first in `mod tests {`,
//! `from side_b import name` inside a function, `import { name } from './side_b.mjs'`, `const {
//! name } = require(...)`) is never bare: it means the import's module, wherever it is written.
//! Anything else — the candidate's own file, a receiver expression (`f().name`), a path through
//! the candidate's module, every string, comment and unreadable file — keeps the copy.

use super::imports::{
    destructured, is_word, python_import, rust_use_tree, script_import, use_tree_module,
};
use super::members::Decl;
use super::scope::{
    Modules, Qualifier, Sources, imports_a_glob, is_python, is_rust, is_script, module_name,
    qualifier,
};
use crate::lexical::RepoOccurrence;
use crate::operations::name_net::NameNet;
use weavatrix_rust::RepositoryState;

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
    pub state: &'a RepositoryState,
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
    let (Some(code), Some(text)) = (sources.code(&found.file), sources.text(&found.file)) else {
        return false;
    };
    match reach(&code, &text, found) {
        Qualifier::Path(module) => module_proves(scope, &module, sources),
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
///
/// A name among an import's names is reached through the import's module, never bare, so the
/// copy in scope where the import is written cannot explain it.
fn reach(code: &str, text: &str, found: &RepoOccurrence) -> Qualifier {
    let (start, end) = (found.occurrence.start, found.occurrence.end);
    let Some(after) = code.get(end..) else {
        return Qualifier::Unknown;
    };
    if code.get(..start).is_none() {
        return Qualifier::Unknown;
    }
    let file = found.file.as_str();
    if is_rust(file) {
        if let Some(tree) = rust_use_tree(code, start) {
            if after.trim_start().starts_with("::") {
                // `use util::x`: a module named like the function.
                return Qualifier::Unknown;
            }
            return use_tree_module(tree);
        }
    } else if is_python(file) {
        if let Some(module) = python_import(code, start) {
            return module;
        }
    } else if is_script(file) {
        if let Some(module) = script_import(code, text, start, end) {
            return module;
        }
        if destructured(code, start, end) {
            return Qualifier::Unknown;
        }
    }
    qualifier(code, start)
}

/// A module path proves the kept copy when the module is one file, that file declares a kept
/// copy at its top level, it is not the candidate's module, and nothing in the repository binds
/// the module's name to anything else.
fn module_proves(scope: &Scope<'_>, module: &str, sources: &mut Sources<'_>) -> bool {
    module_name(&scope.candidate.file).as_deref() != Some(module)
        && scope.modules.unique(module)
        && scope
            .kept
            .iter()
            .any(|kept| kept.top_level && module_name(&kept.file).as_deref() == Some(module))
        && only_the_module(scope, module, sources)
}

/// Whether every code occurrence of `segment` in the repository leaves it meaning the module
/// file of that name.
///
/// An alias rebinds it (`use crate::side_b as side_a;`, `extern crate x as side_a`, `import
/// side_b as side_a`, `import * as side_a from './side_b.mjs'`), anywhere, since a re-export
/// carries it to other files. In Python and JavaScript a module is a value, so any other binding
/// of the name — an assignment, a parameter, a default import — could hold the candidate's
/// module too; only imports of the module and uses as a qualifier are let through.
fn only_the_module(scope: &Scope<'_>, segment: &str, sources: &mut Sources<'_>) -> bool {
    let found = sources.occurrences(scope.state, segment);
    found
        .iter()
        .filter(|found| found.occurrence.context.is_code())
        .all(|found| {
            let (Some(code), Some(text)) = (sources.code(&found.file), sources.text(&found.file))
            else {
                return false;
            };
            means_the_module(&code, &text, found, segment)
        })
}

fn means_the_module(code: &str, text: &str, found: &RepoOccurrence, segment: &str) -> bool {
    let (start, end) = (found.occurrence.start, found.occurrence.end);
    let file = found.file.as_str();
    let (Some(before), Some(after)) = (code.get(..start), code.get(end..)) else {
        return false;
    };
    let before = before.trim_end();
    if let Some(head) = before
        .strip_suffix("as")
        .filter(|head| !head.ends_with(is_word))
    {
        let head = head.trim_end();
        if head.ends_with('*') {
            return is_script(file)
                && script_import(code, text, start, end)
                    == Some(Qualifier::Path(segment.to_owned()));
        }
        return head.rsplit(|character: char| !is_word(character)).next() == Some(segment);
    }
    if is_rust(file) {
        // A Rust value or local never shadows a module path.
        return true;
    }
    let after = after.trim_start();
    if after.starts_with('.') || after.starts_with("?.") {
        return true;
    }
    is_python(file) && python_import(code, start).is_some()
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
