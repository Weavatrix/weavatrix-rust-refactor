//! What moved Rust code needs from the module it leaves, and whether the destination has room.
//!
//! The moved code names three kinds of thing it does not declare: items its old module declares
//! (siblings), names the old module imported, and everything else (locals, prelude, macros by
//! path). Only top-level items read with `syn` count as siblings, so `const fn seed` is `seed`
//! and a `let` in another function is nothing; a parameter or `let` named like a sibling and
//! never called is a local, not a use of the sibling. A sibling the destination cannot see —
//! private to the old module, a `macro_rules!` whose scope is textual, a name an item macro
//! (`thread_local!`, or a `macro_rules!` of the file invoked as `make_static!(LIMIT, 5)`)
//! declares — refuses the move: importing it would not compile. A trait the moved code needs
//! only for its method calls or for `write!` is carried too (see [`super::rust_traits`]).
//! Private members and `crate::` paths are checked in [`super::rust_private`]. Every import the
//! destination gains is checked against what it already binds, because a second binding of one
//! name does not compile either; and a destination that glob-imports another item of the moved
//! name — directly, through an inline module or through a re-export — would have that name
//! silently re-pointed at the moved item.

use super::Request;
use super::rust::{Layout, Moving};
use super::rust_globs::{Globs, Supply};
use super::rust_items::{Kind, Leaf, RustFile};
use super::rust_modules::{self, Files, rust_path};
use super::rust_traits::{Calls, TraitUse, trait_use};
use super::text::{self, Before};
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What one Rust move reads from: the request, where it happens, the old file and what moves.
pub(super) struct Context<'c, 'r> {
    pub(super) request: &'c Request<'r>,
    pub(super) layout: &'c Layout,
    pub(super) source: &'c RustFile,
    pub(super) moving: &'c Moving,
    pub(super) globs: &'c Globs,
}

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
    /// The imported path, `crate::`-absolute for this crate (`std::fmt::Write`).
    path: String,
    /// A trait the moved code needs only for its methods: it never spells the name, so a
    /// destination that binds the name to something else can take it as `use path as _;`.
    trait_only: bool,
}

/// The `use` lines the destination needs, or the refusal that explains why it cannot have them.
pub(super) fn needs(
    context: &Context<'_, '_>,
    files: &mut Files<'_>,
    destination: Option<&RustFile>,
) -> Result<Needs, Value> {
    let Context {
        request,
        layout,
        source,
        moving,
        ..
    } = *context;
    let bound = destination
        .map(|file| bindings(file, &layout.to.path))
        .unwrap_or_default();
    let imported_paths = destination
        .map(|file| imported_paths(file, &layout.to.path))
        .unwrap_or_default();
    collision(request, layout, &bound)?;
    let mut found = Findings::default();
    if let Some(file) = destination {
        found
            .uncertain
            .extend(glob_collision(context, files, file, &bound)?);
    }
    let used = text::rust_free_names(&moving.code);
    let calls = Calls::of(&moving.code);
    item_macros(request, source, moving, &used, &mut found);
    let mut carried = siblings(context, &used, &calls, &mut found);
    carried.extend(imports(context, files, &used, &calls, &mut found));
    super::rust_private::check(context, files, &mut found.blocked, &mut found.uncertain);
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
    for mut carry in carried {
        if carry.trait_only && imported_paths.contains(&carry.path) {
            continue;
        }
        match bound.get(&carry.binding) {
            None => {}
            Some(Bound::Import(absolute, line))
                if (carry.absolute.is_some() && *absolute == carry.absolute)
                    || line.trim() == carry.line.trim() =>
            {
                continue;
            }
            Some(_) if carry.trait_only => carry.line = format!("use {} as _;", carry.path),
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

/// The destination glob-imports a module that supplies another item of the moved name — the
/// module itself, an inline module, a re-export or a further glob: the moved item, declared
/// there, would shadow it, and every bare use of the name in the destination would quietly
/// switch to the moved item. Returns the doubts left when what a glob supplies cannot be read.
fn glob_collision(
    context: &Context<'_, '_>,
    files: &mut Files<'_>,
    destination: &RustFile,
    bound: &BTreeMap<String, Bound>,
) -> Result<Vec<Value>, Value> {
    let Context {
        request,
        layout,
        globs,
        ..
    } = *context;
    let mut ours = layout.from.path.clone();
    ours.push(request.name.to_owned());
    let old = globs.closure(&layout.from.path);
    let mut clashes = Vec::new();
    let mut doubts = Vec::new();
    let targets = globs.targets_of(&layout.to.path);
    for target in &targets {
        if old.contains(target) || *target == layout.to.path {
            continue;
        }
        match globs.supply_to(files, layout, target, request.name, &ours) {
            Supply::Other => clashes.push(json!({
                "file": request.to,
                "glob": format!("{}::*", rust_path(target)),
                "name": request.name,
            })),
            Supply::Unknown(reason) => doubts.push(reason),
            Supply::Nothing => {}
        }
    }
    if !clashes.is_empty() {
        return Err(request.refuse(
            "CONFLICT",
            format!(
                "{} glob-imports another `{}`; declaring the moved item there would shadow it, \
                 and every bare `{}` in {} would silently mean the moved item instead",
                request.to, request.name, request.name, request.to
            ),
            clashes,
        ));
    }
    // A bare use the destination does not bind, and no glob of the old module feeds, resolves to
    // something else today: an item of another crate's glob, the prelude, or a local.
    let unbound = !bound.contains_key(request.name)
        && !targets.iter().any(|target| old.contains(target))
        && request
            .destination
            .is_some_and(|text| names_bare(request, text, destination));
    for (written, public) in globs.externals_of(&layout.to.path) {
        if public || unbound {
            doubts.push(format!(
                "{} glob-imports {written}::* from another crate, which may supply another \
                 `{}`",
                layout.to.rust_path(),
                request.name
            ));
        }
    }
    if unbound && doubts.is_empty() {
        doubts.push(format!(
            "{} names `{}` although nothing it declares or imports binds that name to the moved \
             item (the prelude, or a local the planner cannot read)",
            request.to, request.name
        ));
    }
    Ok(doubts
        .into_iter()
        .map(|reason| {
            json!({
                "file": request.to,
                "reason": format!(
                    "{reason}; declaring the moved `{}` there would shadow it",
                    request.name
                ),
            })
        })
        .collect())
}

/// Whether the destination names the moved name as an item at its own top level: not after
/// `.` or `::`, not as a macro, a field label or a local, not in a `use`, and not inside an
/// inline module that binds the name itself.
fn names_bare(request: &Request<'_>, text: &str, destination: &RustFile) -> bool {
    let name = request.name;
    let binds_inside = |scope: &str| {
        destination.uses.iter().any(|written| {
            written.scope.first().is_some_and(|first| first == scope)
                && written
                    .tree
                    .leaves()
                    .iter()
                    .any(|leaf| leaf.binding() == Some(name))
        }) || destination.nested.iter().any(|nested| {
            nested.scope.first().is_some_and(|first| first == scope)
                && nested.item.name.as_deref() == Some(name)
        })
    };
    let own = destination
        .items
        .iter()
        .filter(|item| item.kind == Kind::Mod && item.inline)
        .filter(|item| item.name.as_deref().is_some_and(binds_inside))
        .map(|item| (item.start, item.end))
        .collect::<Vec<_>>();
    let code = text::blank(&crate::lexical::code_only(request.to, text), &own);
    let statements = text::use_statements(&code);
    let locals = text::rust_locals(&code);
    let local = locals.contains(name) && !text::called(&code, name);
    !local
        && text::words(&code).into_iter().any(|(offset, word)| {
            let rest = code
                .get(offset + word.len()..)
                .unwrap_or_default()
                .trim_start();
            word == name
                && text::before(&code, offset) == Before::Other
                && !rest.starts_with('!')
                && (!rest.starts_with(':') || rest.starts_with("::"))
                && !statements
                    .iter()
                    .any(|(start, end)| offset >= *start && offset < *end)
        })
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

/// Every path the destination's top-level `use` items import, `crate::`-absolute for this
/// crate, whatever name (or `_`) each binds it under.
fn imported_paths(file: &RustFile, module: &[String]) -> BTreeSet<String> {
    let local = |name: &str| {
        file.items
            .iter()
            .any(|item| item.name.as_deref() == Some(name))
    };
    file.top_uses()
        .flat_map(|found| found.tree.leaves())
        .filter(|leaf| leaf.name != "*")
        .map(|leaf| {
            rust_modules::absolute(module, &full(&leaf), &local)
                .map_or_else(|| full(&leaf).join("::"), |path| rust_path(&path))
        })
        .collect()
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

/// Siblings the moved code names — or, for a trait, calls methods of: imported from the old
/// module, when the destination can see them.
fn siblings(
    context: &Context<'_, '_>,
    used: &BTreeSet<String>,
    calls: &Calls,
    found: &mut Findings,
) -> Vec<Carry> {
    let Context {
        request,
        layout,
        source,
        moving,
        ..
    } = *context;
    let blocked = &mut found.blocked;
    let mut carried = Vec::new();
    for item in &source.items {
        let Some(name) = item.name.as_deref() else {
            continue;
        };
        if matches!(item.kind, Kind::Use | Kind::Impl) || moving.contains(item) {
            continue;
        }
        if item.kind == Kind::Macro {
            if calls.macros.contains(name) {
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
        let spelled = used.contains(name);
        let methods = item.kind == Kind::Trait
            && item
                .trait_members
                .iter()
                .any(|member| calls.names.contains(member));
        if !spelled && !methods {
            continue;
        }
        let visible = item
            .vis
            .scope(&layout.from.path)
            .is_some_and(|scope| layout.to.path.starts_with(&scope));
        if !visible {
            let how = if spelled {
                "calls it"
            } else {
                "calls its methods"
            };
            blocked.push(json!({
                "name": name,
                "reason": format!(
                    "`{name}` is private to {}; the moved code {how}",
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
            path: rust_path(&absolute),
            absolute: Some(absolute),
            trait_only: !spelled,
        });
    }
    carried
}

/// Macros whose invocation spells every name it declares (`thread_local! { static X: .. }`), so
/// [`super::rust_items::Item::declares`] and the arguments cover them.
const TRANSPARENT_MACROS: [&str; 9] = [
    "thread_local",
    "lazy_static",
    "bitflags",
    "cfg_if",
    "const_assert",
    "const_assert_eq",
    "assert_impl_all",
    "assert_not_impl_any",
    "assert_obj_safe",
];

/// Macros of the standard library that expand to an expression or a statement, never to an
/// item a module could name.
const EXPRESSION_MACROS: [&str; 31] = [
    "vec",
    "format",
    "format_args",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "panic",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "unreachable",
    "todo",
    "unimplemented",
    "matches",
    "concat",
    "stringify",
    "env",
    "option_env",
    "file",
    "line",
    "column",
    "module_path",
    "cfg",
    "dbg",
    "compile_error",
];

/// A `macro_rules!` of the old file: what its transcribers declare by a literal name, and its
/// text (strings and comments blanked).
struct LocalMacro {
    declares: Vec<String>,
    code: String,
}

/// What invoking the local macro `name` at module level may declare: the names its
/// transcribers declare literally, the names their `use` items bind (`use crate::c::LIMIT;`),
/// and — through the macros they invoke in turn — what those declare. `None` when a transcriber
/// invokes a macro defined elsewhere, which may declare anything.
fn expansion(
    name: &str,
    defined: &BTreeMap<String, LocalMacro>,
    seen: &mut BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    if !seen.insert(name.to_owned()) {
        return Some(names);
    }
    let local = defined.get(name)?;
    names.extend(local.declares.iter().cloned());
    let code = &local.code;
    for (start, end) in text::use_statements(code) {
        let statement = code.get(start..end).unwrap_or_default();
        for (offset, word) in text::words(statement) {
            let rest = statement.get(offset + word.len()..).unwrap_or_default();
            if !rest.trim_start().starts_with("::")
                && !matches!(
                    word,
                    "use" | "pub" | "crate" | "self" | "super" | "as" | "in"
                )
                && !word.starts_with('$')
            {
                names.insert(word.to_owned());
            }
        }
    }
    for (offset, word) in text::words(code) {
        let rest = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        if !rest.starts_with('!')
            || rest.starts_with("!=")
            || word == "macro_rules"
            || rust_modules::is_keyword(word)
        {
            continue;
        }
        if defined.contains_key(word) {
            names.extend(expansion(word, defined, seen)?);
        } else if !EXPRESSION_MACROS.contains(&word) && !TRANSPARENT_MACROS.contains(&word) {
            return None;
        }
    }
    Some(names)
}

/// Names the moved code uses that an item macro invocation of the old file may declare: what a
/// `thread_local!` or `lazy_static!` body declares, every identifier an invocation passes
/// (`make_static!(LIMIT, 5)`), and what invoking a `macro_rules!` of the file declares (see
/// [`expansion`]). Importing such a name cannot be proven, so it refuses the move. An
/// invocation of a macro defined elsewhere (or of a local one that invokes such a macro) leaves
/// the plan `PARTIAL`, naming what the moved code uses that nothing the planner reads declares
/// or imports. Prelude names passed to a macro (`check_traits!(Point: Clone, Debug)`) are not
/// taken for declarations.
fn item_macros(
    request: &Request<'_>,
    source: &RustFile,
    moving: &Moving,
    used: &BTreeSet<String>,
    found: &mut Findings,
) {
    let resolved = resolved_names(source);
    let defined = source
        .items
        .iter()
        .filter(|item| item.kind == Kind::Macro)
        .filter_map(|item| {
            let written = request.source.get(item.start..item.end).unwrap_or_default();
            Some((
                item.name.clone()?,
                LocalMacro {
                    declares: item.declares.clone(),
                    code: crate::lexical::code_only(request.from, written),
                },
            ))
        })
        .collect::<BTreeMap<_, _>>();
    let mut refused = BTreeSet::new();
    let mut foreign = BTreeSet::new();
    let invocations = source
        .items
        .iter()
        .filter(|item| item.kind == Kind::Macro && item.name.is_none() && !moving.contains(item));
    for item in invocations {
        let Some((path, arguments)) = &item.macro_arguments else {
            continue;
        };
        let last = path.rsplit("::").next().unwrap_or(path);
        let mut candidates = item
            .declares
            .iter()
            .chain(arguments)
            .cloned()
            .collect::<BTreeSet<_>>();
        if defined.contains_key(last) {
            match expansion(last, &defined, &mut BTreeSet::new()) {
                Some(expanded) => candidates.extend(expanded),
                None => {
                    foreign.insert(format!("{path}!"));
                }
            }
        } else if !TRANSPARENT_MACROS.contains(&last) {
            foreign.insert(format!("{path}!"));
        }
        for name in candidates {
            if used.contains(&name)
                && name != request.name
                && !resolved.contains(&name)
                && !PRELUDE.contains(&name.as_str())
                && refused.insert(name.clone())
            {
                found.blocked.push(json!({
                    "name": name,
                    "reason": format!(
                        "`{name}` may be declared by the item macro invocation `{path}!` of {}; \
                         its path and visibility cannot be proven from {}",
                        request.from, request.to
                    ),
                }));
            }
        }
    }
    if foreign.is_empty() {
        return;
    }
    let unresolved = unresolved(&moving.code, used, &resolved, request.name)
        .into_iter()
        .filter(|name| !refused.contains(name))
        .collect::<Vec<_>>();
    if !unresolved.is_empty() {
        found.uncertain.push(json!({
            "file": request.from,
            "reason": format!(
                "{} invokes item macro(s) defined elsewhere ({}), which may declare {}: names \
                 the moved code uses that nothing the planner reads declares or imports",
                request.from,
                foreign.into_iter().collect::<Vec<_>>().join(", "),
                unresolved.join(", ")
            ),
        }));
    }
}

/// The names the old file's own items and top-level imports bind.
fn resolved_names(source: &RustFile) -> BTreeSet<String> {
    let mut names = source
        .items
        .iter()
        .filter(|item| !matches!(item.kind, Kind::Use | Kind::Impl | Kind::Macro))
        .filter_map(|item| item.name.clone())
        .collect::<BTreeSet<_>>();
    names.extend(
        source
            .top_uses()
            .flat_map(|found| found.tree.leaves())
            .filter_map(|leaf| leaf.binding().map(str::to_owned)),
    );
    names
}

/// What the moved code uses as an item that is neither `resolved`, a keyword, the prelude, a
/// primitive, a generic parameter (`T`), a lifetime, a macro, a field label nor an attribute.
fn unresolved(
    code: &str,
    used: &BTreeSet<String>,
    resolved: &BTreeSet<String>,
    own: &str,
) -> Vec<String> {
    let attributes = attribute_spans(code);
    let mut found = BTreeSet::new();
    for (offset, word) in text::words(code) {
        let rest = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        let lifetime = code.get(..offset).is_some_and(|head| head.ends_with('\''));
        let generic = word.len() == 1 && word.starts_with(|first: char| first.is_ascii_uppercase());
        if lifetime
            || generic
            || word == own
            || !used.contains(word)
            || resolved.contains(word)
            || text::before(code, offset) != Before::Other
            || rest.starts_with('!')
            || (rest.starts_with(':') && !rest.starts_with("::"))
            || rust_modules::is_keyword(word)
            || PRELUDE.contains(&word)
            || attributes
                .iter()
                .any(|(start, end)| offset >= *start && offset < *end)
        {
            continue;
        }
        found.insert(word.to_owned());
    }
    found.into_iter().collect()
}

/// Byte spans of the attributes (`#[..]`, `#![..]`) in `code`.
fn attribute_spans(code: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for (at, _) in code.match_indices('#') {
        let rest = code.get(at + 1..).unwrap_or_default();
        let open = if rest.starts_with('[') {
            at + 1
        } else if rest.starts_with("![") {
            at + 2
        } else {
            continue;
        };
        let mut depth = 0_i64;
        for (index, character) in code.get(open..).unwrap_or_default().char_indices() {
            match character {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        spans.push((at, open + index + 1));
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    spans
}

/// Names every module sees without an import: the prelude, primitive types and crate roots.
const PRELUDE: &[&str] = &[
    "Option",
    "Some",
    "None",
    "Result",
    "Ok",
    "Err",
    "Vec",
    "String",
    "Box",
    "ToString",
    "ToOwned",
    "Clone",
    "Copy",
    "Send",
    "Sync",
    "Sized",
    "Unpin",
    "Drop",
    "Fn",
    "FnMut",
    "FnOnce",
    "AsyncFn",
    "AsyncFnMut",
    "AsyncFnOnce",
    "drop",
    "AsRef",
    "AsMut",
    "Into",
    "From",
    "Default",
    "Iterator",
    "IntoIterator",
    "Extend",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "TryFrom",
    "TryInto",
    "FromIterator",
    "Debug",
    "Hash",
    "std",
    "core",
    "alloc",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f32",
    "f64",
    "bool",
    "char",
    "str",
];

/// Imports of the old module the moved code uses — by name, or as the trait its method calls
/// or its `write!` need — written as absolute paths.
fn imports(
    context: &Context<'_, '_>,
    files: &mut Files<'_>,
    used: &BTreeSet<String>,
    calls: &Calls,
    found: &mut Findings,
) -> Vec<Carry> {
    let Context {
        request,
        layout,
        source,
        moving,
        ..
    } = *context;
    let local = |name: &str| {
        source
            .items
            .iter()
            .any(|item| item.name.as_deref() == Some(name) && item.kind != Kind::Use)
    };
    let old_code = crate::lexical::code_only(request.from, request.source);
    let mut carried = Vec::new();
    let mut trait_candidates = Vec::new();
    let mut possible = Vec::new();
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
                    path: format!("{path}::*"),
                    trait_only: false,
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
            let path = absolute
                .as_deref()
                .map_or_else(|| full(&leaf).join("::"), rust_path);
            let spelled = leaf.binding().filter(|binding| used.contains(*binding));
            let trait_only = spelled.is_none()
                && match trait_use(layout, files, &leaf, absolute.as_deref(), calls, &old_code) {
                    TraitUse::Needed => true,
                    TraitUse::Possible => {
                        possible.push(path.clone());
                        true
                    }
                    TraitUse::Unknown if calls.may_need_traits() => {
                        trait_candidates.push(path.clone());
                        false
                    }
                    _ => false,
                };
            if spelled.is_none() && !trait_only {
                continue;
            }
            if let Some(target) = &absolute {
                check_reach(request, layout, files, target, found);
            }
            carried.push(Carry {
                binding: leaf.binding().unwrap_or("_").to_owned(),
                line: use_line("", &leaf, absolute.as_deref()),
                absolute,
                path,
                trait_only,
            });
        }
    }
    trait_doubts(request, &trait_candidates, &possible, found);
    carried
}

/// The doubts about traits the moved code may need: `unlisted` may be traits whose methods
/// cannot be listed (not carried), `shared` provide methods only under names inherent or
/// prelude methods share (carried, perhaps unused).
fn trait_doubts(
    request: &Request<'_>,
    unlisted: &[String],
    shared: &[String],
    found: &mut Findings,
) {
    if !unlisted.is_empty() {
        found.uncertain.push(json!({
            "file": request.to,
            "reason": format!(
                "the moved code calls methods, and {} imports names it does not spell that may \
                 be traits those calls need and whose methods cannot be listed: {}",
                request.from,
                unlisted.join(", ")
            ),
        }));
    }
    if !shared.is_empty() {
        found.uncertain.push(json!({
            "file": request.to,
            "reason": format!(
                "the moved code calls methods that {} provide(s) only under names an inherent or \
                 prelude method also has (such as `take` or `lines`); the import was carried and \
                 may be unused there",
                shared.join(", ")
            ),
        }));
    }
}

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
