//! Rust paths that name a renamed item: `use` trees and `a::b::name` expressions.
//!
//! The graph edges a call it resolved. It does not edge `crate::a::helper()` written in full, a
//! leaf inside a grouped `use super::{other, helper}`, or a `use` in a child module — and an
//! import line chosen because it merely *contains* the name is how a different module's
//! same-named import got rewritten. Every one of those names its item by a path, and a Rust path
//! resolves without the graph: from the file's place in its crate, the inline `mod` blocks around
//! the site, and `crate` / `self` / `super` / the library's own name. A path that resolves to the
//! module declaring the item proves the site. A path that does not resolve is left to the
//! repository net, never guessed.

use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use weavatrix_rust::{NodeKind, RepositoryState};

/// A Rust crate, named by its root (`<prefix>src/`, or a single-file target), and a module in it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModulePath {
    krate: String,
    segments: Vec<String>,
}

/// How a Rust site was proven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Proof {
    /// A `use` leaf whose path resolves to the declaring module; `binds` without `as`.
    Use { binds: bool },
    /// A qualified path expression that resolves to the declaring module.
    Path,
    /// A bare call in a module whose only binding of the name is the item or its `use`.
    Scope,
}

/// One proven site: the file, the name's byte offset, and how it was proven.
pub(super) type PathSite = (String, usize, Proof);

/// What one parsed file says about modules, imports and items.
#[derive(Default)]
struct Parsed {
    /// Inline `mod name { ... }` blocks: byte range and the module path below the file's own.
    modules: Vec<(usize, usize, Vec<String>)>,
    leaves: Vec<Leaf>,
    /// Items declared directly in a module: the name's byte offset, the name, and the inline
    /// module path it sits in.
    items: Vec<(usize, String, Vec<String>)>,
}

/// One leaf of a `use` tree.
struct Leaf {
    offset: usize,
    ident: String,
    /// The path segments written before the leaf (`crate`, `a`, ...).
    prefix: Vec<String>,
    /// The inline module path the `use` sits in, below the file's own module.
    inside: Vec<String>,
    /// `true` for `name`, `false` for `name as other`.
    binds: bool,
    /// The name the leaf brings into scope: `other` for `name as other`, else `name`.
    local: String,
}

/// `prefix` with its first segment replaced by the path of the `use` that brought it into scope
/// in module `inside` — `contract::f` after `use crate::contract;` is `crate::contract::f`.
fn expand(parsed: &Parsed, inside: &[String], prefix: &[String]) -> Vec<String> {
    let Some(first) = prefix.first() else {
        return Vec::new();
    };
    if matches!(first.as_str(), "crate" | "self" | "super") {
        return prefix.to_vec();
    }
    let mut imported = parsed
        .leaves
        .iter()
        .filter(|leaf| leaf.local == *first && leaf.inside == inside);
    match (imported.next(), imported.next()) {
        (Some(leaf), None) => leaf
            .prefix
            .iter()
            .cloned()
            .chain((leaf.ident != "self").then(|| leaf.ident.clone()))
            .chain(prefix.iter().skip(1).cloned())
            .collect(),
        _ => prefix.to_vec(),
    }
}

/// Path-proven sites of the item `name` declared at byte `declared` of the Rust file
/// `declaring`, in the `sources` given (path to text). `planned` holds the offsets already
/// proven by other evidence, by file.
///
/// Beyond paths, a module whose only binding of the name is the item itself, or an unaliased
/// `use` of it, resolves every bare `name(...)` call written in it to the item — unless any other
/// bare occurrence there could be a binding (`let name`, a parameter, a pattern, a value whose
/// role cannot be read from the text), in which case none of that module's bare uses is claimed.
///
/// Empty when the item is not a module-level item of a file with a known place in a crate — a
/// method, a function nested in a function, a file outside `src/` — because then no path names it.
pub(super) fn path_sites(
    state: &RepositoryState,
    declaring: &str,
    declared: usize,
    name: &str,
    sources: &BTreeMap<String, String>,
    planned: &BTreeMap<String, BTreeSet<usize>>,
) -> Vec<PathSite> {
    let files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .collect::<BTreeSet<_>>();
    let Some(base) = file_module(declaring, &files) else {
        return Vec::new();
    };
    let library = library_name(state, &base.krate);
    crate::lexical::on_fresh_thread(|| {
        let Some(declaring_source) = sources.get(declaring) else {
            return Vec::new();
        };
        let Some(parsed) = parse(declaring_source) else {
            return Vec::new();
        };
        proc_macro2::extra::invalidate_current_thread_spans();
        let Some(inside) = parsed
            .items
            .iter()
            .find(|(offset, ident, _)| *offset == declared && ident == name)
            .map(|(_, _, inside)| inside.clone())
        else {
            return Vec::new();
        };
        let mut target = base.clone();
        target.segments.extend(inside.iter().cloned());
        let library = library.as_deref().map(|name| (name, base.krate.as_str()));
        let mut found = Vec::new();
        for (path, source) in sources {
            if !std::path::Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
            {
                continue;
            }
            let Some(from) = file_module(path, &files) else {
                continue;
            };
            let parsed = parse(source);
            proc_macro2::extra::invalidate_current_thread_spans();
            let Some(parsed) = parsed else {
                continue;
            };
            let context = Context {
                from: &from,
                target: &target,
                library,
            };
            let code = crate::lexical::code_only(path, source);
            let mut sites = Vec::new();
            let (mut bound, resolved) =
                file_sites(path, source, &code, name, &parsed, &context, &mut sites);
            let own = (path == declaring).then_some(declared);
            if own.is_some() {
                bound.push(inside.clone());
            }
            let mut skip = planned.get(path).cloned().unwrap_or_default();
            skip.extend(sites.iter().map(|(_, offset, _)| *offset));
            let scope = Scope {
                path,
                source,
                code: &code,
                name,
                parsed: &parsed,
                own,
                resolved: &resolved,
            };
            scope_sites(&scope, &bound, &skip, &mut sites);
            found.extend(sites);
        }
        found
    })
    .unwrap_or_default()
}

/// One file, read for the bare calls its own bindings of the name resolve.
struct Scope<'a> {
    path: &'a str,
    source: &'a str,
    code: &'a str,
    name: &'a str,
    parsed: &'a Parsed,
    /// The item's own offset, when this is its declaring file.
    own: Option<usize>,
    /// The `use` leaves that resolved to the item.
    resolved: &'a BTreeSet<usize>,
}

/// Keywords after which a name is being declared or bound, never called.
const DECLARING: [&str; 16] = [
    "fn",
    "struct",
    "enum",
    "trait",
    "type",
    "const",
    "static",
    "mod",
    "let",
    "union",
    "macro_rules",
    "use",
    "as",
    "impl",
    "mut",
    "ref",
];

/// Bare calls in each module of `bound` whose only binding of the name is the item or its `use`.
fn scope_sites(
    scope: &Scope<'_>,
    bound: &[Vec<String>],
    skip: &BTreeSet<usize>,
    found: &mut Vec<PathSite>,
) {
    let all = crate::lexical::occurrences(scope.path, scope.source, scope.name);
    let mut seen = BTreeSet::new();
    for inside in bound {
        if !seen.insert(inside.clone()) {
            continue;
        }
        let rival_item = scope.parsed.items.iter().any(|(offset, ident, at)| {
            ident == scope.name && at == inside && Some(*offset) != scope.own
        });
        let rival_use = scope.parsed.leaves.iter().any(|leaf| {
            leaf.local == scope.name
                && leaf.inside == *inside
                && !scope.resolved.contains(&leaf.offset)
        });
        if rival_item || rival_use {
            continue;
        }
        let candidates = all
            .iter()
            .filter(|occurrence| {
                occurrence.context.is_code()
                    && !skip.contains(&occurrence.start)
                    && module_at(scope.parsed, occurrence.start) == inside.as_slice()
                    && !qualified(scope.code, occurrence.start)
            })
            .collect::<Vec<_>>();
        if candidates
            .iter()
            .all(|occurrence| bare_call(scope.code, occurrence.start, occurrence.end))
        {
            found.extend(
                candidates
                    .iter()
                    .map(|occurrence| (scope.path.to_owned(), occurrence.start, Proof::Scope)),
            );
        }
    }
}

fn qualified(code: &str, at: usize) -> bool {
    let head = code[..at].trim_end();
    head.ends_with('.') || head.ends_with("::")
}

/// `name(` or `name::<T>(`, not after a declaring keyword.
fn bare_call(code: &str, start: usize, end: usize) -> bool {
    let head = code[..start].trim_end();
    let word_start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    if DECLARING.contains(&&head[word_start..]) {
        return false;
    }
    let tail = code[end..].trim_start();
    tail.starts_with('(') || tail.starts_with("::<")
}

/// Where a file sits and what it is looking for.
struct Context<'a> {
    from: &'a ModulePath,
    target: &'a ModulePath,
    /// The library's external name and its crate root, for paths written from another target.
    library: Option<(&'a str, &'a str)>,
}

/// The `use` leaves and path expressions in one file that resolve to the item. Returns the
/// inline modules an unaliased leaf binds the name in, and the offsets of resolved leaves.
fn file_sites(
    path: &str,
    source: &str,
    code: &str,
    name: &str,
    parsed: &Parsed,
    context: &Context<'_>,
    found: &mut Vec<PathSite>,
) -> (Vec<Vec<String>>, BTreeSet<usize>) {
    let mut leaf_offsets = BTreeSet::new();
    let mut bound = Vec::new();
    let mut resolved = BTreeSet::new();
    for leaf in parsed.leaves.iter().filter(|leaf| leaf.ident == name) {
        leaf_offsets.insert(leaf.offset);
        let mut from = context.from.clone();
        from.segments.extend(leaf.inside.iter().cloned());
        let prefix = expand(parsed, &leaf.inside, &leaf.prefix);
        if resolve(&from, &prefix, context.library).as_ref() == Some(context.target) {
            found.push((
                path.to_owned(),
                leaf.offset,
                Proof::Use { binds: leaf.binds },
            ));
            resolved.insert(leaf.offset);
            if leaf.binds {
                bound.push(leaf.inside.clone());
            }
        }
    }
    for occurrence in crate::lexical::occurrences(path, source, name) {
        if !occurrence.context.is_code() || leaf_offsets.contains(&occurrence.start) {
            continue;
        }
        let Some(prefix) = path_before(code, occurrence.start).filter(|path| !path.is_empty())
        else {
            continue;
        };
        let inside = module_at(parsed, occurrence.start);
        let mut from = context.from.clone();
        from.segments.extend(inside.iter().cloned());
        let prefix = expand(parsed, inside, &prefix);
        if resolve(&from, &prefix, context.library).as_ref() == Some(context.target) {
            found.push((path.to_owned(), occurrence.start, Proof::Path));
        }
    }
    (bound, resolved)
}

/// The inline module path around `offset`, innermost wins.
fn module_at(parsed: &Parsed, offset: usize) -> &[String] {
    parsed
        .modules
        .iter()
        .filter(|(start, end, _)| *start <= offset && offset < *end)
        .max_by_key(|(_, _, path)| path.len())
        .map_or(&[], |(_, _, path)| path.as_slice())
}

/// A file's crate and module, or `None` when its place in a crate is not known from its path.
///
/// `<prefix>src/lib.rs` is the library root and every other file under `<prefix>src/` a module
/// of it (`a.rs` and `a/mod.rs` are `a`). `src/main.rs` beside a `lib.rs`, a `src/bin/` target, and a
/// single file directly in `tests/`, `examples/` or `benches/` are crates of their own.
fn file_module(path: &str, files: &BTreeSet<String>) -> Option<ModulePath> {
    let path = path.replace('\\', "/");
    let stem = path.strip_suffix(".rs")?;
    let own = || {
        Some(ModulePath {
            krate: path.clone(),
            segments: Vec::new(),
        })
    };
    // A `src/` directory decides: `src/tests/a.rs` is a module, and so is
    // `tests/fixture/src/a.rs`, of the fixture's own crate. Only a path with no `src/` can be a
    // single-file test, example or bench target.
    let marker = |name: &str| {
        if stem.starts_with(name) {
            Some(0)
        } else {
            stem.rfind(&format!("/{name}")).map(|at| at + 1)
        }
    };
    let Some(at) = marker("src/") else {
        let rest_at = ["tests/", "examples/", "benches/"]
            .into_iter()
            .filter_map(|name| marker(name).map(|at| at + name.len()))
            .max()?;
        return if stem[rest_at..].contains('/') {
            None
        } else {
            own()
        };
    };
    let (prefix, rest) = (&stem[..at], &stem[at + 4..]);
    let root = format!("{prefix}src/");
    if let Some(binary) = rest.strip_prefix("bin/") {
        return if binary.contains('/') && !binary.ends_with("/main") {
            None
        } else {
            own()
        };
    }
    if rest == "main" && files.contains(&format!("{root}lib.rs")) {
        return own();
    }
    let mut segments = rest.split('/').map(str::to_owned).collect::<Vec<_>>();
    if matches!(rest, "lib" | "main") {
        segments.clear();
    } else if segments.last().is_some_and(|last| last == "mod") {
        segments.pop();
    }
    Some(ModulePath {
        krate: root,
        segments,
    })
}

/// The library's name as other targets write it (`my-lib` is `my_lib`), from its manifest.
fn library_name(state: &RepositoryState, krate: &str) -> Option<String> {
    let prefix = krate.strip_suffix("src/")?;
    let manifest = crate::evidence::read_source(state.root(), &format!("{prefix}Cargo.toml"))?;
    let mut section = "";
    let mut package = None;
    let mut library = None;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some(value) = line
            .strip_prefix("name")
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix('='))
            .map(|rest| rest.trim().trim_matches('"').to_owned())
        else {
            continue;
        };
        match section {
            "[package]" => package = Some(value),
            "[lib]" => library = Some(value),
            _ => {}
        }
    }
    library.or(package).map(|name| name.replace('-', "_"))
}

/// The module a `prefix` path names when written in module `from`, or `None` when it does not
/// resolve inside this repository.
fn resolve(
    from: &ModulePath,
    prefix: &[String],
    library: Option<(&str, &str)>,
) -> Option<ModulePath> {
    let (first, rest) = prefix.split_first()?;
    let (krate, mut segments, rest) = match first.as_str() {
        "crate" => (from.krate.clone(), Vec::new(), rest),
        "self" | "super" => (from.krate.clone(), from.segments.clone(), prefix),
        "" => return None,
        name => match library {
            Some((library, krate)) if library == name && krate != from.krate => {
                (krate.to_owned(), Vec::new(), rest)
            }
            _ => (from.krate.clone(), from.segments.clone(), prefix),
        },
    };
    for segment in rest {
        match segment.as_str() {
            "self" => {}
            "super" => {
                segments.pop()?;
            }
            "crate" => return None,
            other => segments.push(other.to_owned()),
        }
    }
    Some(ModulePath { krate, segments })
}

/// The `a::b::` path written right before `at` in blanked-code text, outermost first: `Some`
/// and empty when nothing qualifies the name, `None` when the qualifier is not a plain module
/// path (`<T as Trait>::`, `Vec::<u8>::`, a leading `::`).
fn path_before(code: &str, at: usize) -> Option<Vec<String>> {
    let bytes = code.as_bytes();
    let mut end = at;
    let mut segments = Vec::new();
    loop {
        let mut cursor = end;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor < 2 || &bytes[cursor - 2..cursor] != b"::" {
            break;
        }
        cursor -= 2;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        let stop = cursor;
        while cursor > 0 && (bytes[cursor - 1].is_ascii_alphanumeric() || bytes[cursor - 1] == b'_')
        {
            cursor -= 1;
        }
        if cursor == stop {
            return None;
        }
        segments.push(code.get(cursor..stop)?.to_owned());
        end = cursor;
    }
    segments.reverse();
    Some(segments)
}

/// Parses a file for its modules, `use` leaves and items, or `None` when its spans would not
/// line up with the text (a byte-order mark, a shebang) or it does not parse.
fn parse(source: &str) -> Option<Parsed> {
    if source.starts_with('\u{feff}') || (source.starts_with("#!") && !source.starts_with("#![")) {
        return None;
    }
    let file = syn::parse_file(source).ok()?;
    let mut parsed = Parsed::default();
    collect(&file.items, &[], &mut parsed);
    Some(parsed)
}

fn collect(items: &[syn::Item], inside: &[String], parsed: &mut Parsed) {
    for item in items {
        match item {
            syn::Item::Use(item) if item.leading_colon.is_none() => {
                let mut prefix = Vec::new();
                leaves(&item.tree, &mut prefix, inside, parsed);
            }
            syn::Item::Mod(module) => {
                let mut nested = inside.to_vec();
                nested.push(module.ident.to_string());
                parsed.items.push((
                    module.ident.span().byte_range().start,
                    module.ident.to_string(),
                    inside.to_vec(),
                ));
                if let Some((_, content)) = &module.content {
                    let range = module.span().byte_range();
                    parsed
                        .modules
                        .push((range.start, range.end, nested.clone()));
                    collect(content, &nested, parsed);
                }
            }
            other => {
                if let Some(ident) = item_ident(other) {
                    parsed.items.push((
                        ident.span().byte_range().start,
                        ident.to_string(),
                        inside.to_vec(),
                    ));
                }
            }
        }
    }
}

fn item_ident(item: &syn::Item) -> Option<&syn::Ident> {
    match item {
        syn::Item::Fn(item) => Some(&item.sig.ident),
        syn::Item::Struct(item) => Some(&item.ident),
        syn::Item::Enum(item) => Some(&item.ident),
        syn::Item::Const(item) => Some(&item.ident),
        syn::Item::Static(item) => Some(&item.ident),
        syn::Item::Trait(item) => Some(&item.ident),
        syn::Item::TraitAlias(item) => Some(&item.ident),
        syn::Item::Type(item) => Some(&item.ident),
        syn::Item::Union(item) => Some(&item.ident),
        syn::Item::Macro(item) => item.ident.as_ref(),
        _ => None,
    }
}

fn leaves(tree: &syn::UseTree, prefix: &mut Vec<String>, inside: &[String], parsed: &mut Parsed) {
    let mut push = |ident: &syn::Ident, alias: Option<&syn::Ident>, prefix: &[String]| {
        parsed.leaves.push(Leaf {
            offset: ident.span().byte_range().start,
            ident: ident.to_string(),
            prefix: prefix.to_vec(),
            inside: inside.to_vec(),
            binds: alias.is_none(),
            // `use a::b::{self}` brings `b` into scope.
            local: match alias {
                Some(alias) => alias.to_string(),
                None if ident == "self" => prefix.last().cloned().unwrap_or_default(),
                None => ident.to_string(),
            },
        });
    };
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            leaves(&path.tree, prefix, inside, parsed);
            prefix.pop();
        }
        syn::UseTree::Name(name) => push(&name.ident, None, prefix),
        syn::UseTree::Rename(rename) => push(&rename.ident, Some(&rename.rename), prefix),
        syn::UseTree::Group(group) => {
            for item in &group.items {
                leaves(item, prefix, inside, parsed);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{ModulePath, file_module, path_before, resolve};
    use std::collections::BTreeSet;

    fn module(krate: &str, segments: &[&str]) -> ModulePath {
        ModulePath {
            krate: krate.to_owned(),
            segments: segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect(),
        }
    }

    fn strings(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn files_map_to_their_crate_and_module() {
        let files = ["src/lib.rs".to_owned()]
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(file_module("src/lib.rs", &files), Some(module("src/", &[])));
        assert_eq!(
            file_module("src/a.rs", &files),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            file_module("src/a/mod.rs", &files),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            file_module("crates/x/src/a/b.rs", &files),
            Some(module("crates/x/src/", &["a", "b"]))
        );
        assert_eq!(
            file_module("src/main.rs", &files),
            Some(module("src/main.rs", &[]))
        );
        assert_eq!(
            file_module("tests/it.rs", &files),
            Some(module("tests/it.rs", &[]))
        );
        assert_eq!(file_module("tests/common/mod.rs", &files), None);
        assert_eq!(
            file_module("src/tests/a.rs", &files),
            Some(module("src/", &["tests", "a"]))
        );
        assert_eq!(
            file_module("tests/fixture/src/a.rs", &files),
            Some(module("tests/fixture/src/", &["a"]))
        );
        assert_eq!(file_module("build/a.py", &files), None);
    }

    #[test]
    fn paths_resolve_from_their_module() {
        let from = module("src/", &["a", "tests"]);
        assert_eq!(
            resolve(&from, &strings(&["super"]), None),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            resolve(&from, &strings(&["crate", "b"]), None),
            Some(module("src/", &["b"]))
        );
        assert_eq!(
            resolve(&from, &strings(&["inner"]), None),
            Some(module("src/", &["a", "tests", "inner"]))
        );
        let test = module("tests/it.rs", &[]);
        assert_eq!(
            resolve(
                &test,
                &strings(&["fixture", "a"]),
                Some(("fixture", "src/"))
            ),
            Some(module("src/", &["a"]))
        );
        assert_eq!(
            resolve(&module("src/", &[]), &strings(&["super"]), None),
            None
        );
    }

    #[test]
    fn the_qualifier_before_a_name_is_read_back_to_front() {
        let code = "x + crate::a::helper() + helper() + <T as Tr>::helper()";
        let at = code.find("helper").expect("first");
        assert_eq!(path_before(code, at), Some(strings(&["crate", "a"])));
        let bare = code[at + 1..].find("helper").expect("second") + at + 1;
        assert_eq!(path_before(code, bare), Some(Vec::new()));
        let qualified = code.rfind("helper").expect("third");
        assert_eq!(path_before(code, qualified), None);
    }
}
