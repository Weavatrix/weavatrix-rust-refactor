//! What placing the helper in one file and calling it from another depends on.
//!
//! A file is compiled under its own `#![cfg(...)]` and under the `#[cfg(...)]` on every
//! `mod name;` that leads to it from the crate root: with `#[cfg(test)] pub mod a;`, a helper in
//! `a.rs` does not exist in the normal build, and a wrapper in an ungated `b.rs` that calls
//! `crate::a::area_of` stops compiling (E0433). A private `mod a;` inside `x` hides the helper
//! from a wrapper outside `x` (E0603). And a wrapper no longer calls what the body called: a
//! trait imported only for that call is left unused, which `-D warnings` refuses.

use super::Modules;
use crate::evidence::read_source;
use crate::operations::edits::module_path;
use std::collections::BTreeMap;

/// How many `mod` declarations are followed up from a file before the chain is given up on.
const MAX_DEPTH: usize = 32;

/// The `cfg` conditions every item of `file` is compiled under, sorted.
pub(super) fn module_cfgs(
    modules: &mut Modules<'_>,
    file: &str,
) -> Result<Vec<String>, &'static str> {
    let mut cfgs = Vec::new();
    let mut current = file.replace('\\', "/");
    for _ in 0..MAX_DEPTH {
        modules.load(&current);
        let module = modules
            .module(&current)
            .ok_or("a file on the module path does not parse")?;
        cfgs.extend(module.inner_cfgs().iter().cloned());
        if module_path(&current).as_deref() == Some("crate") {
            cfgs.sort();
            cfgs.dedup();
            return Ok(cfgs);
        }
        let (parent, declared) = parent_module(modules, &current).ok_or(
            "the mod declaration of a file is not found, so the cfg it is compiled under cannot \
             be told",
        )?;
        cfgs.extend(declared);
        current = parent;
    }
    Err("the module path is too deep to follow")
}

/// The file that declares `file` with `mod name;`, and the `cfg` attributes on that declaration.
fn parent_module(modules: &mut Modules<'_>, file: &str) -> Option<(String, Vec<String>)> {
    let (parent, name) = declaring_file(modules, file)?;
    let cfgs = modules.module(&parent)?.child_cfgs(&name)?.to_vec();
    Some((parent, cfgs))
}

/// The file that declares `file` with `mod name;`, and that `name`.
fn declaring_file(modules: &mut Modules<'_>, file: &str) -> Option<(String, String)> {
    let path = file.strip_suffix(".rs")?;
    let path = path.strip_suffix("/mod").unwrap_or(path);
    let (directory, name) = path.rsplit_once('/')?;
    let mut candidates = vec![format!("{directory}.rs"), format!("{directory}/mod.rs")];
    if module_path(&format!("{directory}/lib.rs")).as_deref() == Some("crate") {
        candidates.push(format!("{directory}/lib.rs"));
        candidates.push(format!("{directory}/main.rs"));
    }
    for candidate in candidates {
        modules.load(&candidate);
        if modules
            .module(&candidate)
            .is_some_and(|module| module.child_cfgs(name).is_some())
        {
            return Some((candidate, name.to_owned()));
        }
    }
    None
}

/// Refuses when a wrapper could not call into the helper's module.
///
/// A `mod a;` that is private (or `pub(super)`, `pub(in ...)`) is visible only inside the module
/// that declares it: a helper in `crate::x::a` with a private `a` cannot be called from
/// `crate::y::b` (E0603).
pub(super) fn helper_reachable<'w>(
    modules: &mut Modules<'_>,
    helper_file: &str,
    wrappers: impl Iterator<Item = &'w String>,
) -> Result<(), &'static str> {
    const PRIVATE: &str = "the helper's module is private to a module a wrapper is outside of, so \
                           the wrapper could not call it";
    let mut gates = Vec::new();
    let mut current = helper_file.replace('\\', "/");
    let mut depth = 0;
    while module_path(&current).as_deref() != Some("crate") {
        depth += 1;
        let (parent, name) = declaring_file(modules, &current)
            .filter(|_| depth <= MAX_DEPTH)
            .ok_or("the mod declaration of the helper's file is not found")?;
        if !modules
            .module(&parent)
            .is_some_and(|module| module.child_is_open(&name))
        {
            gates.push(module_path(&parent).ok_or(PRIVATE)?);
        }
        current = parent;
    }
    for wrapper in wrappers {
        let path = module_path(wrapper).ok_or(PRIVATE)?;
        let inside = |gate: &String| path == *gate || path.starts_with(&format!("{gate}::"));
        if !gates.iter().all(inside) {
            return Err(PRIVATE);
        }
    }
    Ok(())
}

/// Refuses when a wrapper's file may be left with an import nothing uses.
///
/// `wrappers` maps each file that only receives wrappers to the byte ranges of the bodies the
/// wrappers replace. An import whose name the file, once those bodies are gone, writes nowhere
/// outside `use` items is used implicitly (the way a trait is by a method call) or not at all,
/// and a glob or `as _` import cannot be counted. When the shared body calls a method, the
/// wrapper no longer makes that call, so such an import may lose its last use.
pub(super) fn imports_stay_used(
    modules: &mut Modules<'_>,
    wrappers: &BTreeMap<String, Vec<(usize, usize)>>,
) -> Result<(), &'static str> {
    const UNUSED: &str = "the body calls a method, and a wrapper's file imports a name it never \
                          writes (a trait that call may need); the wrapper would leave it unused";
    for (file, bodies) in wrappers {
        let source = read_source(modules.state.root(), file)
            .ok_or("a wrapper's file is missing, too large, or not valid UTF-8")?;
        modules.load(file);
        let module = modules
            .module(file)
            .ok_or("a wrapper's file does not parse")?;
        if module.has_opaque_imports() {
            return Err(UNUSED);
        }
        let replaced =
            |start: usize, end: usize| bodies.iter().any(|(from, to)| start >= *from && end <= *to);
        for name in module.import_names() {
            let implicit = crate::lexical::occurrences(file, &source, name)
                .iter()
                .filter(|found| found.context.is_code() && !replaced(found.start, found.end))
                .all(|found| {
                    usize::try_from(found.line).is_ok_and(|line| module.in_use_item(line))
                });
            if implicit {
                return Err(UNUSED);
            }
        }
    }
    Ok(())
}
