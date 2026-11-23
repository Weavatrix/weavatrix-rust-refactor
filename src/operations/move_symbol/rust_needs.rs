//! What moved Rust code needs from the module it leaves, and whether the destination has room.
//!
//! The moved code names three kinds of thing it does not declare: items its old module declares
//! (siblings), names the old module imported, and everything else (locals, prelude, macros by
//! path). Only top-level items read with `syn` count as siblings, so `const fn seed` is `seed`
//! and a `let` in another function is nothing. A sibling the destination cannot see — private to
//! the old module, or a `macro_rules!` whose scope is textual — refuses the move: importing it
//! would not compile. Every import the destination gains is checked against what it already
//! binds, because a second binding of one name does not compile either.

use super::Request;
use super::rust::{Layout, Moving};
use super::rust_items::{Kind, Leaf, RustFile};
use super::rust_modules::{self, Files, rust_path};
use super::text;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What the destination binds at top level, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Bound {
    /// An item declared there.
    Item,
    /// A `use` of this absolute path (`None` when it names another crate).
    Import(Option<Vec<String>>, String),
}

/// The imports the destination gains.
#[derive(Debug, Default)]
pub(super) struct Needs {
    /// Whole `use` statements, one per line, without line endings.
    pub(super) lines: Vec<String>,
    pub(super) uncertain: Vec<Value>,
}

/// Refusal reasons and uncertainties gathered along the way.
#[derive(Default)]
struct Findings {
    blocked: Vec<Value>,
    uncertain: Vec<Value>,
}

struct Carry {
    binding: String,
    absolute: Option<Vec<String>>,
    line: String,
}

/// The `use` lines the destination needs, or the refusal that explains why it cannot have them.
pub(super) fn needs(
    request: &Request<'_>,
    layout: &Layout,
    files: &mut Files<'_>,
    source: &RustFile,
    moving: &Moving,
    destination: Option<&RustFile>,
) -> Result<Needs, Value> {
    let bound = destination
        .map(|file| bindings(file, &layout.to.path))
        .unwrap_or_default();
    collision(request, layout, &bound)?;
    let used = text::free_names(&moving.code)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let mut found = Findings::default();
    let mut carried = siblings(request, layout, source, moving, &used, &mut found);
    carried.extend(imports(
        request, layout, files, source, moving, &used, &mut found,
    ));
    let Findings { blocked, uncertain } = found;
    let mut needs = Needs {
        lines: Vec::new(),
        uncertain,
    };
    if !blocked.is_empty() {
        return Err(request.refuse(
            "BLOCKED",
            format!(
                "the moved code names {} thing(s) {} cannot reach from {}; make them visible \
                 there first (pub(crate) or a public path), or move them too",
                blocked.len(),
                request.to,
                request.from
            ),
            blocked,
        ));
    }
    let mut conflicts = Vec::new();
    for carry in carried {
        match bound.get(&carry.binding) {
            None => {}
            Some(Bound::Import(absolute, line))
                if (carry.absolute.is_some() && *absolute == carry.absolute)
                    || line.trim() == carry.line.trim() =>
            {
                continue;
            }
            Some(_) => {
                conflicts.push(json!({
                    "name": carry.binding,
                    "file": request.to,
                    "reason": "the destination already binds this name to something else",
                }));
                continue;
            }
        }
        if !needs.lines.contains(&carry.line) {
            needs.lines.push(carry.line);
        }
    }
    if !conflicts.is_empty() {
        return Err(request.refuse(
            "CONFLICT",
            format!(
                "{} already binds name(s) the moved code needs; importing them again would not \
                 compile",
                request.to
            ),
            conflicts,
        ));
    }
    Ok(needs)
}

/// The destination already declares or imports the moved name from somewhere else.
fn collision(
    request: &Request<'_>,
    layout: &Layout,
    bound: &BTreeMap<String, Bound>,
) -> Result<(), Value> {
    let mut target = layout.from.path.clone();
    target.push(request.name.to_owned());
    let clash = match bound.get(request.name) {
        None => return Ok(()),
        Some(Bound::Item) => "declares",
        Some(Bound::Import(Some(path), _)) if *path == target => return Ok(()),
        Some(Bound::Import(..)) => "imports another item named",
    };
    Err(request.refuse(
        "CONFLICT",
        format!(
            "{} already {clash} `{}`; a second definition would not compile (E0428/E0255). \
             Rename or remove one first.",
            request.to, request.name
        ),
        vec![json!({"file": request.to, "name": request.name})],
    ))
}

fn bindings(file: &RustFile, module: &[String]) -> BTreeMap<String, Bound> {
    let mut bound = BTreeMap::new();
    let local = |name: &str| {
        file.items
            .iter()
            .any(|item| item.name.as_deref() == Some(name))
    };
    for item in &file.items {
        if let Some(name) = &item.name
            && !matches!(item.kind, Kind::Use | Kind::Impl)
        {
            bound.insert(name.clone(), Bound::Item);
        }
    }
    for found in file.top_uses() {
        for leaf in found.tree.leaves() {
            let Some(binding) = leaf.binding() else {
                continue;
            };
            let absolute = rust_modules::absolute(module, &full(&leaf), &local);
            bound
                .entry(binding.to_owned())
                .or_insert_with(|| Bound::Import(absolute, use_line("", &leaf, None)));
        }
    }
    bound
}

/// The leaf's whole path, the leaf name included (`self` excluded).
fn full(leaf: &Leaf) -> Vec<String> {
    leaf.path_with_name()
}

/// `use path::name as alias;` for a leaf, with `absolute` (from `crate`) in place of its path.
fn use_line(prefix: &str, leaf: &Leaf, absolute: Option<&[String]>) -> String {
    let path = absolute.map_or_else(|| full(leaf).join("::"), rust_path);
    let alias = leaf
        .alias
        .as_ref()
        .map_or_else(String::new, |alias| format!(" as {alias}"));
    format!("{prefix}use {path}{alias};")
}

/// Siblings the moved code names: imported from the old module, when the destination can see
/// them.
fn siblings(
    request: &Request<'_>,
    layout: &Layout,
    source: &RustFile,
    moving: &Moving,
    used: &BTreeSet<String>,
    found: &mut Findings,
) -> Vec<Carry> {
    let blocked = &mut found.blocked;
    let mut carried = Vec::new();
    let macros = macro_calls(&moving.code);
    for item in &source.items {
        let Some(name) = item.name.as_deref() else {
            continue;
        };
        if matches!(item.kind, Kind::Use | Kind::Impl) || moving.contains(item) {
            continue;
        }
        if item.kind == Kind::Macro {
            if macros.contains(name) {
                blocked.push(json!({
                    "name": name,
                    "reason": format!(
                        "`{name}!` is a macro_rules! macro of {}; its scope is textual, so the \
                         moved code would not see it",
                        request.from
                    ),
                }));
            }
            continue;
        }
        if !used.contains(name) {
            continue;
        }
        let visible = item
            .vis
            .scope(&layout.from.path)
            .is_some_and(|scope| layout.to.path.starts_with(&scope));
        if !visible {
            blocked.push(json!({
                "name": name,
                "reason": format!(
                    "`{name}` is private to {}; the moved code calls it",
                    layout.from.rust_path()
                ),
            }));
            continue;
        }
        if !layout.from.reachable_from(&layout.to.path) {
            blocked.push(json!({
                "name": name,
                "reason": format!(
                    "{} cannot be named from {}",
                    layout.from.rust_path(),
                    layout.to.rust_path()
                ),
            }));
            continue;
        }
        let mut absolute = layout.from.path.clone();
        absolute.push(name.to_owned());
        carried.push(Carry {
            binding: name.to_owned(),
            line: format!("use {};", rust_path(&absolute)),
            absolute: Some(absolute),
        });
    }
    carried
}

fn macro_calls(code: &str) -> BTreeSet<String> {
    text::words(code)
        .into_iter()
        .filter(|(offset, word)| {
            code.get(offset + word.len()..)
                .is_some_and(|rest| rest.starts_with('!') && !rest.starts_with("!="))
        })
        .map(|(_, word)| word.to_owned())
        .collect()
}

/// Imports of the old module the moved code uses, written as absolute paths.
fn imports(
    request: &Request<'_>,
    layout: &Layout,
    files: &mut Files<'_>,
    source: &RustFile,
    moving: &Moving,
    used: &BTreeSet<String>,
    found: &mut Findings,
) -> Vec<Carry> {
    let local = |name: &str| {
        source
            .items
            .iter()
            .any(|item| item.name.as_deref() == Some(name) && item.kind != Kind::Use)
    };
    let methods = text::calls_methods(&moving.code);
    let mut carried = Vec::new();
    let mut trait_candidates = Vec::new();
    for import in source.top_uses() {
        if moving
            .cuts
            .iter()
            .any(|(start, end)| import.start >= *start && import.end <= *end)
        {
            continue;
        }
        for leaf in import.tree.leaves() {
            let absolute = rust_modules::absolute(&layout.from.path, &full(&leaf), &local);
            if leaf.name == "*" {
                let path = absolute
                    .as_deref()
                    .map_or_else(|| leaf.path.join("::"), rust_path);
                carried.push(Carry {
                    binding: format!("{path}::*"),
                    absolute: None,
                    line: format!("use {path}::*;"),
                });
                found.uncertain.push(json!({
                    "file": request.from,
                    "reason": format!(
                        "the old module glob-imports {path}::*; the import was carried, and the \
                         names it supplies to the moved code were not checked"
                    ),
                }));
                continue;
            }
            let Some(binding) = leaf.binding() else {
                trait_candidates.push(full(&leaf).join("::"));
                continue;
            };
            if !used.contains(binding) {
                if methods && trait_like(layout, files, &leaf, absolute.as_deref()) {
                    trait_candidates.push(full(&leaf).join("::"));
                }
                continue;
            }
            if let Some(path) = &absolute {
                check_reach(request, layout, files, path, found);
            }
            carried.push(Carry {
                binding: binding.to_owned(),
                line: use_line("", &leaf, absolute.as_deref()),
                absolute,
            });
        }
    }
    if methods && !trait_candidates.is_empty() {
        found.uncertain.push(json!({
            "file": request.to,
            "reason": format!(
                "the moved code calls methods, and {} imports names it does not spell that may \
                 be traits those calls need: {}",
                request.from,
                trait_candidates.join(", ")
            ),
        }));
    }
    carried
}

/// Whether an import the moved code does not spell may still serve its method calls: a trait.
///
/// An item of this crate is looked up and its kind read. Another crate's name counts when it
/// reads as a trait: an `Ext` extension trait or one of the traits imported for their methods.
pub(super) fn trait_like(
    layout: &Layout,
    files: &mut Files<'_>,
    leaf: &Leaf,
    absolute: Option<&[String]>,
) -> bool {
    if let Some((name, module)) = absolute.and_then(<[String]>::split_last) {
        return rust_modules::item_in(files, &layout.prefix, &layout.root, module, name)
            .is_some_and(|item| item.kind == Kind::Trait);
    }
    let name = leaf.name.as_str();
    name.ends_with("Ext") || METHOD_TRAITS.contains(&name)
}

/// Traits of the standard library and common crates that are imported for their methods.
const METHOD_TRAITS: [&str; 24] = [
    "Write",
    "Read",
    "BufRead",
    "Seek",
    "FromStr",
    "Hash",
    "Hasher",
    "Borrow",
    "BorrowMut",
    "Any",
    "FromIterator",
    "Extend",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Spanned",
    "ToTokens",
    "Parse",
    "Itertools",
    "Context",
    "Rng",
    "Buf",
    "BufMut",
    "ParallelIterator",
    "IntoParallelIterator",
];

/// Refuses an import of an item private to an ancestor of the old module that the destination
/// is not inside, and notes one whose visibility cannot be read.
fn check_reach(
    request: &Request<'_>,
    layout: &Layout,
    files: &mut Files<'_>,
    path: &[String],
    found: &mut Findings,
) {
    let Some((name, module)) = path.split_last() else {
        return;
    };
    if let Ok(declared) = rust_modules::module(files, &layout.prefix, &layout.root, module)
        && !declared.reachable_from(&layout.to.path)
    {
        found.blocked.push(json!({
            "name": rust_path(path),
            "reason": format!("{} cannot be named from {}", rust_path(module), layout.to.rust_path()),
        }));
        return;
    }
    if !layout.from.path.starts_with(module) || layout.to.path.starts_with(module) {
        return;
    }
    match rust_modules::item_in(files, &layout.prefix, &layout.root, module, name) {
        Some(item) => {
            let visible = item
                .vis
                .scope(module)
                .is_some_and(|scope| layout.to.path.starts_with(&scope));
            if !visible {
                found.blocked.push(json!({
                    "name": rust_path(path),
                    "reason": format!(
                        "`{name}` is private to {}; {} is not inside it",
                        rust_path(module),
                        layout.to.rust_path()
                    ),
                }));
            }
        }
        None => found.uncertain.push(json!({
            "file": request.from,
            "reason": format!(
                "cannot prove {} is visible from {}",
                rust_path(path),
                layout.to.rust_path()
            ),
        })),
    }
}
