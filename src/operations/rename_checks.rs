//! What a rename has to prove beyond its own sites.
//!
//! * **The new name is free.** Checked scope by scope, not file by file: a declaration with that
//!   name beside the symbol (E0428, a duplicate `def`); an item or import of it in any module —
//!   inline `mod` blocks included — that the rename binds it in (E0255); a binding around a
//!   renamed reference, in any enclosing function, block or module, or an item shadowing the glob
//!   the reference resolves through (the renamed call is captured, `CAPTURE`); and an existing
//!   use of the new name that resolves to the prelude, a builtin or a global in a module the
//!   rename binds it in (it would silently call the renamed symbol, `SHADOWS`). Each is a
//!   `CONFLICT` naming the site; Rust scopes are read by [`super::rename_paths`], Python and
//!   JavaScript ones by [`super::rename_scripts`]. A field, key, keyword argument or member of
//!   that name binds nothing and is not in the way. In a batch, a name that another rename moves
//!   away is not in the way, and two renames may share a new name when nothing puts them in one
//!   scope.
//! * **Nothing else uses the old name.** Every indexed file is read for the old name. An
//!   occurrence in code that neither a planned site, another symbol's declaration, a graph edge
//!   to another symbol, nor a scope proving it names something else (a local, a field, another
//!   module's item, a `use` of another module's item of that name) explains is an uncertain
//!   reference, and the plan stays `PARTIAL`. So is a Rust doc test that names it, a path in a
//!   Rust attribute string a derive expands (`#[serde(default = "crate::a::name")]`), and a
//!   declaration in the declaring module's own `.pyi` stub. String and comment text spelling the
//!   name is reported apart, as text: it keeps nothing `PARTIAL`. So is code in a file of another
//!   language, unless the symbol can be called across languages (a C, Solidity or SQL symbol, a
//!   file with an FFI or binding marker). A method whose call sites stay unproven, and a script
//!   symbol a shorthand property would leave dangling, are refused rather than planned.
//! * **Imports are the declaring module's.** An `import` or re-export line is a site only when
//!   it imports from the declaring file or a module proven to re-export it — a graph import edge
//!   on that statement, or a Python module path that names the file — never because the line
//!   merely contains the name. A renamed call is kept only in a file whose own binding of the
//!   name is renamed with it.

use super::name_net::{Completeness, Explained, NameNet};
use super::rename_symbol::{Rename, Role, Scope};
use crate::evidence::read_source;
use crate::lexical::{Occurrence, RepoOccurrence, occurrences, repository_occurrences};
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_graph::{Graph, Node};
use weavatrix_parse::{DeclarationKind, Facts};
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// How many uncertain references an answer lists before it only counts them.
const MOST_UNCERTAIN: usize = 100;

/// How many candidate ids an ambiguity refusal carries.
const MOST_CANDIDATES: usize = 8;

/// A bare name that more than one symbol carries — a module and a method, say — is refused.
///
/// The resolver never matches a module by label, so `edits` resolved to the method even though
/// a reader of the request could mean the module. A rename picks nothing on a reader's behalf.
pub(super) fn ambiguous(graph: &Graph, query: &str, chosen: &Node) -> Option<Value> {
    if chosen.id.as_str() == query
        || query.is_empty()
        || !query
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_')
    {
        return None;
    }
    let named = graph
        .nodes()
        .iter()
        .filter(|node| {
            !matches!(node.kind, NodeKind::File | NodeKind::Repository)
                && node.label.trim_end_matches("()") == query
        })
        .map(|node| node.id.as_str().to_owned())
        .collect::<Vec<_>>();
    (named.len() > 1).then(|| {
        json!({
            "status": "NOT_FOUND",
            "ambiguous": true,
            "reason": "the name matches more than one symbol (a module and a method, say); \
                       pass one of the candidate ids",
            "symbol": query,
            "candidates": named.iter().take(MOST_CANDIDATES).cloned().collect::<Vec<_>>(),
            "candidateCount": named.len(),
            "truncated": named.len() > MOST_CANDIDATES,
        })
    })
}

/// The refusal for a symbol that resolved to nothing.
///
/// The contract has no ambiguity status, so a name several symbols carry is a `NOT_FOUND` marked
/// `ambiguous`. An id whose position names no node — a column convention another language's
/// parser does not share, a line that moved — offers the same-named declarations of the file it
/// names instead of an empty list.
pub(super) fn unresolved(graph: &Graph, query: &str) -> Value {
    let mut refusal = super::not_found(graph, query);
    let count = refusal
        .get("candidateCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let near = if count == 0 {
        near_ids(graph, query)
    } else {
        Vec::new()
    };
    if let Some(object) = refusal.as_object_mut() {
        if count > 1 {
            object.insert("ambiguous".to_owned(), json!(true));
        }
        if !near.is_empty() {
            object.insert(
                "reason".to_owned(),
                json!(
                    "no symbol has exactly that id; the file it names declares the same name \
                     at these ids — pass one of them"
                ),
            );
            object.insert("candidateCount".to_owned(), json!(near.len()));
            object.insert("truncated".to_owned(), json!(near.len() > MOST_CANDIDATES));
            object.insert(
                "candidates".to_owned(),
                json!(near.into_iter().take(MOST_CANDIDATES).collect::<Vec<_>>()),
            );
        }
    }
    refusal
}

/// For `symbol:<file>#<kind>:<name>@<position>` or `<file>#<name>@<line>`: the ids of the nodes
/// declared in `<file>` with that name, whatever their position.
fn near_ids(graph: &Graph, query: &str) -> Vec<String> {
    let body = query.strip_prefix("symbol:").unwrap_or(query);
    let Some((file, rest)) = body.split_once('#') else {
        return Vec::new();
    };
    let named = rest.split_once('@').map_or(rest, |(named, _)| named);
    let name = named.rsplit_once(':').map_or(named, |(_, name)| name);
    let file = file.replace('\\', "/");
    if file.is_empty() || name.is_empty() {
        return Vec::new();
    }
    graph
        .nodes()
        .iter()
        .filter(|node| {
            !matches!(node.kind, NodeKind::File | NodeKind::Repository)
                && node.label.trim_end_matches("()") == name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| span.file.replace('\\', "/") == file)
        })
        .map(|node| node.id.as_str().to_owned())
        .collect()
}

/// The declaration's enclosing declaration, and whether that makes it a module-level item.
pub(super) fn owner_of(path: &str, source: &str, name: &str, line: u32) -> (Option<String>, bool) {
    let Some(facts) = weavatrix_parse::extract_path(path, source) else {
        return (None, true);
    };
    let owner = facts
        .declarations
        .iter()
        .find(|declaration| declaration.name == name && declaration.span.line == line)
        .or_else(|| {
            facts
                .declarations
                .iter()
                .find(|declaration| declaration.name == name)
        })
        .and_then(|declaration| declaration.owner.clone());
    let module_level = owner.as_ref().is_none_or(|owner| {
        facts.declarations.iter().any(|declaration| {
            declaration.name == *owner && declaration.kind == DeclarationKind::Module
        })
    });
    (owner, module_level)
}

const RUST_KEYWORDS: [&str; 52] = [
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where",
    "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try", "gen",
];

const PYTHON_KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

const SCRIPT_KEYWORDS: [&str; 46] = [
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "new",
    "null",
    "return",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "let",
    "static",
    "enum",
    "await",
    "implements",
    "package",
    "protected",
    "interface",
    "private",
    "public",
];

/// Whether `name` is a keyword in the language of `path`, so renaming to it cannot parse.
pub(super) fn reserved(path: &str, name: &str) -> bool {
    if has_extension(path, &["rs"]) {
        RUST_KEYWORDS.contains(&name)
    } else if is_python(path) {
        PYTHON_KEYWORDS.contains(&name)
    } else if is_script(path) {
        SCRIPT_KEYWORDS.contains(&name)
    } else {
        false
    }
}

fn has_extension(path: &str, wanted: &[&str]) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            wanted
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

fn is_script(path: &str) -> bool {
    has_extension(
        path,
        &[
            "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "py", "pyi",
        ],
    )
}

fn is_python(path: &str) -> bool {
    has_extension(path, &["py", "pyi"])
}

/// A file whose script blocks may bind names by `import`, like a script file, but whose imports
/// this crate does not rename: a Vue or Svelte component, an Astro page, an HTML page with a
/// module script. A call in it that such an import binds is renamed only with its import, and
/// its import never is.
fn is_component(path: &str) -> bool {
    has_extension(path, &["vue", "svelte", "astro", "html", "htm"])
}

/// Whether a component's script imports `name`; `true` when its script cannot be parsed, since
/// then nothing shows the call is bound some other way.
fn component_imports(path: &str, source: &str, name: &str) -> bool {
    weavatrix_parse::extract_path(path, source).is_none_or(|facts| {
        super::rename_scripts::imports(path, source, &facts)
            .iter()
            .any(|import| import.bindings.iter().any(|(_, local)| local == name))
    })
}

/// What the import statements of script files prove.
#[derive(Default)]
pub(super) struct ImportSites {
    /// (file, byte offset, binds-in-file-scope) of each proven name.
    pub sites: Vec<(String, usize, bool)>,
    /// Python files that `from <module> import *` the symbol.
    pub stars: Vec<String>,
    /// The declaring file and every file proven to re-export the symbol under its own name.
    pub targets: BTreeSet<String>,
    /// JavaScript and TypeScript `import * as ns` statements of a target: the importing file
    /// and the namespace's local name, whose `ns.name` members are the symbol.
    pub namespaces: Vec<(String, String)>,
    /// `import * as ns` statements of a module that declares its own `name` beside an
    /// `export * from` a target: its `ns.name` members are that module's own symbol, whatever
    /// edge the graph drew.
    pub shadowed: Vec<(String, String)>,
}

/// One script file read for its import statements.
struct ScriptSource<'a> {
    path: &'a str,
    source: &'a str,
    imports: Vec<super::rename_scripts::Import>,
}

/// `import` and re-export sites of `name` in JavaScript, TypeScript and Python files that import
/// it from `declaring` — directly, or through a module that re-exports it.
///
/// A statement qualifies when the graph edges it to a target file (its import edge starts on the
/// statement's line), or — Python, whose nested project roots the graph often cannot link —
/// when its module path names exactly that file and no other. Within the statement, the name
/// before `as` is renamed and an alias after `as` is not. A statement that re-exports the name
/// (`export { name } from`, or a Python module that imports it unaliased) makes its own file a
/// target, so `from pkg import name` through `pkg/__init__.py` is proven too. A JavaScript default
/// import whose local name is the symbol's, from the module whose default export it is, is
/// renamed with its uses so the file stays consistent.
pub(super) fn import_sites(
    state: &RepositoryState,
    declaring: &str,
    name: &str,
    sources: &BTreeMap<String, String>,
) -> ImportSites {
    let (edges, python_files) = import_edges(state);
    let scripts = sources
        .iter()
        .filter(|(path, _)| is_script(path))
        .filter_map(|(path, source)| {
            let facts = weavatrix_parse::extract_path(path, source)?;
            Some(ScriptSource {
                path,
                source,
                imports: super::rename_scripts::imports(path, source, &facts),
            })
        })
        .collect::<Vec<_>>();
    let default_export = sources
        .get(declaring)
        .is_some_and(|source| super::rename_scripts::default_export(declaring, source, name));
    let mut found = ImportSites {
        targets: BTreeSet::from([declaring.to_owned()]),
        ..ImportSites::default()
    };
    let mut done: BTreeSet<(String, usize)> = BTreeSet::new();
    loop {
        let mut grew = false;
        for script in &scripts {
            let python = is_python(script.path);
            for import in &script.imports {
                if done.contains(&(script.path.to_owned(), import.start)) {
                    continue;
                }
                let line = (script.path.to_owned(), import.line);
                let edged_to = |target: &String| {
                    edges.get(target).is_some_and(|lines| lines.contains(&line))
                        || (python
                            && python_names(&import.specifier, script.path, target, &python_files))
                };
                if !found.targets.iter().any(edged_to) {
                    continue;
                }
                if !python && shadows(script.path, &import.specifier, name, sources, &found) {
                    // ESM resolves the module's own export before anything `export *` forwards.
                    done.insert((script.path.to_owned(), import.start));
                    if let Some((_, local)) = import
                        .bindings
                        .iter()
                        .find(|(imported, local)| imported == "*" && !local.is_empty())
                    {
                        found.shadowed.push((script.path.to_owned(), local.clone()));
                    }
                    continue;
                }
                if import.star {
                    done.insert((script.path.to_owned(), import.start));
                    if python {
                        found.stars.push(script.path.to_owned());
                        grew |= found.targets.insert(script.path.to_owned());
                    }
                    continue;
                }
                if !python
                    && let Some((_, local)) = import
                        .bindings
                        .iter()
                        .find(|(imported, local)| imported == "*" && !local.is_empty())
                {
                    let namespace = (script.path.to_owned(), local.clone());
                    if !found.namespaces.contains(&namespace) {
                        found.namespaces.push(namespace);
                    }
                }
                let named = import.bindings.iter().any(|(imported, _)| imported == name);
                let default = !python
                    && default_export
                    && edged_to(&declaring.to_owned())
                    && import
                        .bindings
                        .iter()
                        .any(|(imported, local)| imported == "default" && local == name);
                if !named && !default {
                    continue;
                }
                done.insert((script.path.to_owned(), import.start));
                grew |= record_import(script, import, name, &mut found);
            }
        }
        if !grew {
            return found;
        }
    }
}

/// Whether the JavaScript or TypeScript module a relative `specifier` written in `from` resolves
/// to is not a proven target and declares its own module-level `name`: an import of `name` from
/// it is that declaration, even when the module also `export *`s a target.
fn shadows(
    from: &str,
    specifier: &str,
    name: &str,
    sources: &BTreeMap<String, String>,
    found: &ImportSites,
) -> bool {
    let Some(target) = resolve_script(from, specifier, sources) else {
        return false;
    };
    if found.targets.contains(&target) {
        return false;
    }
    let Some(source) = sources.get(&target) else {
        return false;
    };
    weavatrix_parse::extract_path(&target, source).is_some_and(|facts| {
        facts
            .declarations
            .iter()
            .any(|declaration| declaration.name == name && declaration.owner.is_none())
    })
}

/// The extensions a relative script import may leave out.
const EXTENSIONS: [&str; 8] = [".ts", ".tsx", ".mts", ".cts", ".js", ".mjs", ".cjs", ".jsx"];

/// The file among `sources` a relative script `specifier` written in `from` names, trying the
/// extensions and `index` files a bundler or Node would.
fn resolve_script(
    from: &str,
    specifier: &str,
    sources: &BTreeMap<String, String>,
) -> Option<String> {
    if !specifier.starts_with('.') {
        return None;
    }
    let mut parts = from.split('/').collect::<Vec<_>>();
    parts.pop();
    for segment in specifier.split('/') {
        match segment {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    let base = parts.join("/");
    let stem = [".js", ".mjs", ".cjs", ".jsx"]
        .iter()
        .find_map(|extension| base.strip_suffix(extension))
        .unwrap_or(&base)
        .to_owned();
    std::iter::once(base.clone())
        .chain(
            EXTENSIONS
                .iter()
                .map(|extension| format!("{stem}{extension}")),
        )
        .chain(
            EXTENSIONS
                .iter()
                .map(|extension| format!("{base}/index{extension}")),
        )
        .find(|candidate| sources.contains_key(candidate))
}

/// Import statements by the file they import, as (importing file, statement line).
type ImportEdges = BTreeMap<String, BTreeSet<(String, u32)>>;

/// Import and re-export edges by the file they lead to, and every indexed Python file.
fn import_edges(state: &RepositoryState) -> (ImportEdges, Vec<String>) {
    let graph = state.graph();
    let file_ids = graph
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| (node.id.as_str().to_owned(), node.label.replace('\\', "/")))
        .collect::<BTreeMap<_, _>>();
    let mut edges = ImportEdges::new();
    for edge in graph.edges() {
        if !matches!(edge.kind, EdgeKind::Imports | EdgeKind::ReExports) {
            continue;
        }
        let target = edge.target.as_str();
        let label = file_ids
            .get(target)
            .cloned()
            .unwrap_or_else(|| target.strip_prefix("file:").unwrap_or(target).to_owned());
        if let Some(span) = edge.provenance.span.as_ref() {
            edges
                .entry(label)
                .or_default()
                .insert((span.file.replace('\\', "/"), span.start.line));
        }
    }
    let python_files = file_ids
        .values()
        .filter(|label| is_python(label))
        .cloned()
        .collect::<Vec<_>>();
    (edges, python_files)
}

/// Records the occurrences of `name` in one proven import statement. Returns whether the
/// statement re-exports the name, making its file a new target.
fn record_import(
    script: &ScriptSource<'_>,
    import: &super::rename_scripts::Import,
    name: &str,
    found: &mut ImportSites,
) -> bool {
    let python = is_python(script.path);
    let mut grew = false;
    for occurrence in occurrences(script.path, script.source, name) {
        if !occurrence.context.is_code()
            || occurrence.start < import.start
            || occurrence.end > import.end
            || word_before(script.source, occurrence.start) == "as"
        {
            continue;
        }
        let aliased = word_after(script.source, occurrence.end) == "as";
        let binds = !import.reexport && !aliased;
        found
            .sites
            .push((script.path.to_owned(), occurrence.start, binds));
        if !aliased && (import.reexport || (python && binds)) {
            grew |= found.targets.insert(script.path.to_owned());
        }
    }
    grew
}

/// The `namespace.name` members in a script file whose `import * as namespace` is proven to
/// import the symbol's module. Nothing is claimed when the namespace's name is used in the file
/// other than as `namespace.x` (a parameter, a local, a reassignment), since that binding could
/// shadow the import where the member is read.
pub(super) fn namespace_members(
    path: &str,
    source: &str,
    namespace: &str,
    name: &str,
) -> Vec<usize> {
    let code = crate::lexical::code_only(path, source);
    let only_a_namespace = occurrences(path, source, namespace)
        .iter()
        .filter(|occurrence| occurrence.context.is_code())
        .all(|occurrence| {
            let tail = code[occurrence.end..].trim_start();
            let head = code[..occurrence.start].trim_end();
            // `ns.x`, another object's member `y.ns`, or the import's own `as ns`.
            (tail.starts_with('.') && !tail.starts_with(".."))
                || (head.ends_with('.') && !head.ends_with(".."))
                || word_before(&code, occurrence.start) == "as"
        });
    if !only_a_namespace {
        return Vec::new();
    }
    occurrences(path, source, name)
        .into_iter()
        .filter(|occurrence| occurrence.context.is_code())
        .filter(|occurrence| {
            let Some(before) = code[..occurrence.start].trim_end().strip_suffix('.') else {
                return false;
            };
            let before = before.trim_end();
            let word = word_before(before, before.len());
            word == namespace
                && !before[..before.len() - word.len()]
                    .trim_end()
                    .ends_with('.')
        })
        .map(|occurrence| occurrence.start)
        .collect()
}

/// Unqualified references in script files whose own binding of the name is not renamed with
/// them: a `require` destructuring, an import the graph resolved through but nothing here proves.
/// Renaming the call alone would leave it naming nothing, so it is left to the repository net.
/// A component (`.vue`, `.svelte`, `.astro`, `.html`) whose script imports the name binds it
/// the same way, and its imports are never renamed here, so none of its calls is renamed
/// either. One that does not import it (a classic `<script>`'s global) keeps its edges.
pub(super) fn unbound_references(
    declaring: &str,
    name: &str,
    bound: &BTreeSet<super::rename_paths::ModuleKey>,
    sources: &BTreeMap<String, String>,
    planned: &BTreeMap<String, BTreeMap<usize, Role>>,
) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    for (path, sites) in planned {
        if !(is_script(path) || is_component(path))
            || path == declaring
            || bound.contains(&(path.clone(), Vec::new()))
        {
            continue;
        }
        let Some(source) = sources.get(path) else {
            continue;
        };
        if is_component(path) && !component_imports(path, source, name) {
            continue;
        }
        found.extend(
            sites
                .iter()
                .filter(|(offset, role)| **role == Role::Reference && !qualified(source, **offset))
                .map(|(offset, _)| (path.clone(), *offset)),
        );
    }
    found
}

/// Bare calls of `name` in JavaScript, TypeScript and Python files whose only binding of the
/// name is the renamed symbol: its own declaration, or an import proven to be of it.
///
/// Both languages resolve a bare name lexically, so in a file that binds `name` once, a call
/// `name(...)` anywhere in it is the symbol — unless some function rebinds it. A rebinding is a
/// parameter, an assignment, a loop variable, a nested `def`: never a plain call. So the file's
/// bare uses are claimed only when every one of them is a call; a single other bare use and
/// none is, because that one could be the binding that shadows the rest.
///
/// References a graph edge already claimed are returned too when every one of them is a call:
/// the scope proves them as well, so they are parsed sites rather than an edge's name match.
pub(super) fn scope_sites(
    declaring: &str,
    name: &str,
    declaring_binds: bool,
    sources: &BTreeMap<String, String>,
    planned: &BTreeMap<String, BTreeMap<usize, Role>>,
) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    for (path, source) in sources {
        if !is_script(path) {
            continue;
        }
        let sites = planned.get(path);
        let with_role = |wanted: Role| {
            sites.map_or_else(Vec::new, |sites| {
                sites
                    .iter()
                    .filter(|(_, role)| **role == wanted)
                    .map(|(offset, _)| *offset)
                    .collect::<Vec<_>>()
            })
        };
        let own = with_role(Role::Declaration);
        let imported = with_role(Role::Import { binds: true });
        if (path != declaring || !declaring_binds || own.is_empty()) && imported.is_empty() {
            continue;
        }
        let Some(facts) = weavatrix_parse::extract_path(path, source) else {
            continue;
        };
        let inside = |offsets: &[usize], start: usize, end: usize| {
            offsets.iter().any(|offset| (start..end).contains(offset))
        };
        let rival_declaration = facts.declarations.iter().any(|declaration| {
            declaration.name == name && !inside(&own, declaration.span.start, declaration.span.end)
        });
        let rival_import = super::rename_scripts::imports(path, source, &facts)
            .iter()
            .any(|import| {
                import.bindings.iter().any(|(_, local)| local == name)
                    && !inside(&imported, import.start, import.end)
            });
        if rival_declaration || rival_import {
            continue;
        }
        let code = crate::lexical::code_only(path, source);
        let python = is_python(path);
        let bare = occurrences(path, source, name)
            .into_iter()
            .filter(|occurrence| {
                occurrence.context.is_code() && !qualified(source, occurrence.start)
            })
            .collect::<Vec<_>>();
        let (claimed, candidates): (Vec<_>, Vec<_>) = bare.iter().partition(|occurrence| {
            sites.is_some_and(|sites| sites.contains_key(&occurrence.start))
        });
        let calls = |list: &[&crate::lexical::Occurrence]| {
            list.iter()
                .all(|occurrence| script_call(&code, occurrence.start, occurrence.end, python))
        };
        if !calls(&candidates) {
            continue;
        }
        found.extend(
            candidates
                .iter()
                .map(|occurrence| (path.clone(), occurrence.start)),
        );
        // The references an edge already claimed are proven by the same scope when every one of
        // them is a call too: returned as well, so their proof is the scope's, not an edge's
        // name match. The binding sites themselves (the declaration, the import) are not uses.
        let references = claimed
            .into_iter()
            .filter(|occurrence| {
                sites.and_then(|sites| sites.get(&occurrence.start)) == Some(&Role::Reference)
            })
            .collect::<Vec<_>>();
        if calls(&references) {
            found.extend(
                references
                    .iter()
                    .map(|occurrence| (path.clone(), occurrence.start)),
            );
        }
    }
    found
}

/// Keywords after which a script name is declared or bound, never called.
const SCRIPT_DECLARING: [&str; 10] = [
    "def", "class", "function", "let", "const", "var", "as", "import", "lambda", "async",
];

/// `name(...)` as a call: not after a declaring keyword, and — in JavaScript and TypeScript —
/// not followed by a body or a type, which makes it a method definition or a signature.
fn script_call(code: &str, start: usize, end: usize, python: bool) -> bool {
    if SCRIPT_DECLARING.contains(&word_before(code, start)) {
        return false;
    }
    let tail = &code[end..];
    let trimmed = tail.trim_start();
    if !trimmed.starts_with('(') {
        return false;
    }
    if python {
        return true;
    }
    let open = end + (tail.len() - trimmed.len());
    let mut depth = 0_usize;
    for (index, byte) in code.bytes().enumerate().skip(open) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let after = code[index + 1..].trim_start();
                    return !(after.starts_with('{') || after.starts_with(':'));
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether a Python import `specifier`, written in `from`, names the module file `declaring`.
fn python_names(specifier: &str, from: &str, declaring: &str, files: &[String]) -> bool {
    let module_of = |file: &str| -> String {
        let stem = file
            .strip_suffix(".py")
            .or_else(|| file.strip_suffix(".pyi"))
            .unwrap_or(file);
        stem.strip_suffix("/__init__").unwrap_or(stem).to_owned()
    };
    let declared = module_of(declaring);
    let dots = specifier
        .chars()
        .take_while(|character| *character == '.')
        .count();
    let rest = specifier[dots..].replace('.', "/");
    if dots > 0 {
        let mut base = from.rsplit_once('/').map_or("", |(directory, _)| directory);
        for _ in 1..dots {
            base = base.rsplit_once('/').map_or("", |(directory, _)| directory);
        }
        let wanted = [base, rest.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        return !rest.is_empty() && wanted == declared;
    }
    if rest.is_empty() {
        return false;
    }
    let suffix = format!("/{rest}");
    let mut matching = files
        .iter()
        .map(|file| module_of(file))
        .filter(|module| *module == rest || module.ends_with(&suffix));
    matching.next().is_some_and(|module| module == declared) && matching.next().is_none()
}

fn word_before(source: &str, at: usize) -> &str {
    let head = source[..at].trim_end();
    let start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    &head[start..]
}

fn word_after(source: &str, at: usize) -> &str {
    let tail = source[at..].trim_start();
    let end = tail
        .find(|character: char| !(character.is_alphanumeric() || character == '_'))
        .unwrap_or(tail.len());
    &tail[..end]
}

/// Whether the occurrence at `start` is qualified — `x.name`, `a::name` — so no local binding
/// of the same name can capture it. A range `0..name` or a spread `...name` is a bare use.
pub(super) fn qualified(source: &str, start: usize) -> bool {
    let head = source[..start].trim_end();
    (head.ends_with('.') && !head.ends_with("..")) || head.ends_with("::")
}

/// Whether the `length` bytes at `start` are a path segment — `name::x`, a module or a type —
/// which a function or method name never is (a turbofish `name::<T>` aside).
pub(super) fn path_segment(source: &str, start: usize, length: usize) -> bool {
    let tail = source.get(start + length..).map_or("", str::trim_start);
    tail.starts_with("::") && !tail.starts_with("::<")
}

// ---------------------------------------------------------------------------------------------
// Receivers
// ---------------------------------------------------------------------------------------------

/// Who the receiver of a member occurrence (`receiver.name`) is, relative to the type that owns
/// the renamed symbol.
///
/// No graph edge proves a member: the Rust resolver binds `self.name()` to the one method of
/// that name in the file whatever `impl` the call sits in, and the Python resolver looks a
/// member's last segment up by name. Only the syntax around the call can say more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Receiver {
    /// `self.name`, `this.name` or `cls.name` inside a method of the owning type.
    Owner,
    /// `self.name` (`this`, `cls`) anywhere else: an instance of another type, or none.
    OtherSelf,
    /// Any other receiver, whose type nothing here proves.
    Unproven,
}

/// The methods of the type owning one symbol, and the functions of each file read so far.
pub(super) struct Members<'a> {
    state: &'a RepositoryState,
    methods: BTreeSet<String>,
    functions: BTreeMap<String, Vec<(usize, usize, String)>>,
}

impl<'a> Members<'a> {
    /// The methods (by graph id) of the type that owns `id`: the type its `Method` or
    /// `Contains` edge comes from. Empty for a module-level symbol.
    pub(super) fn of(state: &'a RepositoryState, id: &str) -> Self {
        let graph = state.graph();
        let owners = graph
            .edges()
            .iter()
            .filter(|edge| {
                matches!(edge.kind, EdgeKind::Method | EdgeKind::Contains)
                    && edge.target.as_str() == id
            })
            .filter(|edge| {
                graph
                    .node_index(edge.source.as_str())
                    .and_then(|index| graph.node_at(index))
                    .is_some_and(|node| {
                        !matches!(
                            node.kind,
                            NodeKind::File
                                | NodeKind::Module
                                | NodeKind::Package
                                | NodeKind::Repository
                        )
                    })
            })
            .map(|edge| edge.source.as_str().to_owned())
            .collect::<BTreeSet<_>>();
        let methods = graph
            .edges()
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Method && owners.contains(edge.source.as_str()))
            .map(|edge| edge.target.as_str().to_owned())
            .collect();
        Self {
            state,
            methods,
            functions: BTreeMap::new(),
        }
    }

    /// The receiver of the occurrence at `offset`, or `None` when it is not written as a member
    /// (`x.name`, `x?.name`): a bare name or a `::` path.
    pub(super) fn receiver(&mut self, path: &str, source: &str, offset: usize) -> Option<Receiver> {
        let head = source[..offset.min(source.len())].trim_end();
        let head = head
            .strip_suffix("?.")
            .or_else(|| head.strip_suffix('.').filter(|rest| !rest.ends_with('.')))?
            .trim_end();
        let word_start = head
            .char_indices()
            .rev()
            .take_while(|(_, character)| {
                character.is_alphanumeric() || matches!(character, '_' | '$')
            })
            .last()
            .map_or(head.len(), |(index, _)| index);
        let word = &head[word_start..];
        let before = head[..word_start].trim_end();
        if before.ends_with('.')
            || before.ends_with(':')
            || !matches!(word, "self" | "this" | "cls")
        {
            return Some(Receiver::Unproven);
        }
        let inside = self
            .innermost(path, source, offset)
            .is_some_and(|id| self.methods.contains(&id));
        Some(if inside {
            Receiver::Owner
        } else {
            Receiver::OtherSelf
        })
    }

    /// The innermost function or method (by graph id) whose proven range holds `offset`.
    fn innermost(&mut self, path: &str, source: &str, offset: usize) -> Option<String> {
        let state = self.state;
        let functions = self.functions.entry(path.to_owned()).or_insert_with(|| {
            state
                .graph()
                .nodes()
                .iter()
                .filter(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
                .filter_map(|node| {
                    let span = node.span.as_ref()?;
                    if span.file.replace('\\', "/") != path {
                        return None;
                    }
                    let range = crate::declaration::locate(
                        source,
                        path,
                        super::name_net::bare_name(&node.label),
                        span.start.line,
                    )
                    .filter(|range| range.end_proven)?;
                    Some((range.start, range.end, node.id.as_str().to_owned()))
                })
                .collect()
        });
        functions
            .iter()
            .filter(|(start, end, _)| *start <= offset && offset < *end)
            .min_by_key(|(start, end, _)| end - start)
            .map(|(_, _, id)| id.clone())
    }
}

// ---------------------------------------------------------------------------------------------
// Conflicts
// ---------------------------------------------------------------------------------------------

/// Sources and structural facts, read once per file.
#[derive(Default)]
struct Files(BTreeMap<String, Option<(String, Facts)>>);

impl Files {
    fn get(&mut self, state: &RepositoryState, path: &str) -> Option<&(String, Facts)> {
        self.0
            .entry(path.to_owned())
            .or_insert_with(|| {
                let source = read_source(state.root(), path)?;
                let facts = weavatrix_parse::extract_path(path, &source).unwrap_or_default();
                Some((source, facts))
            })
            .as_ref()
    }
}

/// Occurrences another rename in the batch moves away from `name`: they will not be in the way.
fn moved_away(renames: &[Rename], name: &str) -> BTreeSet<(String, usize)> {
    renames
        .iter()
        .filter(|rename| rename.old_name == name)
        .flat_map(|rename| {
            rename.planned.iter().flat_map(|(file, sites)| {
                sites.iter().map(move |(offset, _)| (file.clone(), *offset))
            })
        })
        .collect()
}

/// Files where the old name is bound, in the file's own scope, to the renamed symbol: by its
/// declaration, an unaliased import, or a glob or star import that reaches it.
fn binding_files(rename: &Rename, scope: &Scope) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    if scope.module_level && !scope.method {
        files.insert(scope.declaring.clone());
    }
    for (file, sites) in &rename.planned {
        if sites
            .iter()
            .any(|(_, role)| *role == Role::Import { binds: true })
        {
            files.insert(file.clone());
        }
    }
    files.extend(
        scope
            .explicit
            .iter()
            .chain(&scope.globbed)
            .map(|(file, _)| file.clone()),
    );
    files
}

fn is_rust(path: &str) -> bool {
    has_extension(path, &["rs"])
}

/// Unqualified references a rename plans, by file.
fn references(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
) -> BTreeMap<String, Vec<usize>> {
    let mut found = BTreeMap::new();
    for (file, sites) in &rename.planned {
        let Some((source, _)) = files.get(state, file) else {
            continue;
        };
        let offsets = sites
            .iter()
            .filter(|(offset, role)| *role == Role::Reference && !qualified(source, *offset))
            .map(|(offset, _)| *offset)
            .collect::<Vec<_>>();
        if !offsets.is_empty() {
            found.insert(file.clone(), offsets);
        }
    }
    found
}

/// Turns a clash found by the Rust or script scope checks into a conflict entry.
fn clash_entry(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
    clash: &super::rename_paths::Clash,
) -> Value {
    let line = files
        .get(state, &clash.file)
        .map_or(0, |(source, _)| line_of(source, clash.offset));
    conflict(
        clash.kind,
        &clash.file,
        u32::try_from(line).unwrap_or(u32::MAX),
        rename,
        &clash.reason,
    )
}

/// The Rust scopes around every renamed reference and every module the rename binds the new
/// name in (see [`super::rename_paths::clashes`]).
fn rust_conflicts(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
    scope: &Scope,
    away: &BTreeSet<(String, usize)>,
    found: &mut Vec<Value>,
) {
    let references = references(state, files, rename);
    let mut sources = BTreeMap::new();
    for path in references
        .keys()
        .chain(scope.explicit.iter().map(|(file, _)| file))
        .chain(scope.globbed.iter().map(|(file, _)| file))
    {
        if let Some((source, _)) = files.get(state, path) {
            sources.insert(path.clone(), source.clone());
        }
    }
    let request = super::rename_paths::NewName {
        old: &rename.old_name,
        new: &rename.new_name,
        namespaces: scope.namespaces,
        references: &references,
        explicit: &scope.explicit,
        globbed: &scope.globbed,
        away,
    };
    for clash in super::rename_paths::clashes(state, &request, &sources) {
        found.push(clash_entry(state, files, rename, &clash));
    }
}

/// The function and module scopes of every script file the rename touches or binds the new name
/// in (see [`super::rename_scripts::clashes`]).
fn script_conflicts(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
    bound: &BTreeSet<String>,
    away: &BTreeSet<(String, usize)>,
    found: &mut Vec<Value>,
) {
    let references = references(state, files, rename);
    let paths = references
        .keys()
        .chain(bound)
        .filter(|path| is_script(path))
        .cloned()
        .collect::<BTreeSet<_>>();
    for path in paths {
        let Some((source, facts)) = files.get(state, &path) else {
            continue;
        };
        let moved = away
            .iter()
            .filter(|(file, _)| *file == path)
            .map(|(_, offset)| *offset)
            .collect::<BTreeSet<_>>();
        let file = super::rename_scripts::ScriptFile {
            path: &path,
            source,
            facts,
            old: &rename.old_name,
            new: &rename.new_name,
            references: references.get(&path).map_or(&[], Vec::as_slice),
            binds: bound.contains(&path),
            away: &moved,
        };
        let clashes = super::rename_scripts::clashes(&file);
        for clash in &clashes {
            found.push(clash_entry(state, files, rename, clash));
        }
    }
}

fn conflict(kind: &str, file: &str, line: u32, rename: &Rename, reason: &str) -> Value {
    json!({
        "kind": kind,
        "file": file,
        "line": line,
        "symbol": rename.old_name,
        "newName": rename.new_name,
        "reason": reason,
    })
}

/// Every place the new names collide with the tree or with each other. Empty when they do not.
pub(super) fn conflicts(state: &RepositoryState, renames: &[Rename]) -> Vec<Value> {
    let mut files = Files::default();
    let mut found = Vec::new();
    for rename in renames {
        let Some(scope) = rename.scope.as_ref() else {
            continue;
        };
        let away = moved_away(renames, &rename.new_name);
        same_scope(state, &mut files, rename, scope, &away, &mut found);
        if scope.method {
            sibling_methods(state, rename, scope, renames, &mut found);
            inherited_methods(state, rename, scope, &away, &mut found);
            continue;
        }
        if is_rust(&scope.declaring) {
            rust_conflicts(state, &mut files, rename, scope, &away, &mut found);
            continue;
        }
        let mut bound = binding_files(rename, scope);
        let open = module_level_references(state, &mut files, rename);
        bound.extend(open);
        for file in &bound {
            file_scope(state, &mut files, rename, scope, file, &away, &mut found);
        }
        script_conflicts(state, &mut files, rename, &bound, &away, &mut found);
    }
    found.extend(batch_collisions(renames));
    let mut seen = BTreeSet::new();
    found.retain(|entry| {
        let key = ["kind", "file", "line", "symbol", "from"]
            .map(|field| format!("{:?}", entry.get(field)));
        seen.insert(key)
    });
    found
}

/// Another declaration of the new name beside the symbol: the same module, type or function.
fn same_scope(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
    scope: &Scope,
    away: &BTreeSet<(String, usize)>,
    found: &mut Vec<Value>,
) {
    let rust = has_extension(&scope.declaring, &["rs"]);
    let Some((_, facts)) = files.get(state, &scope.declaring) else {
        return;
    };
    for declaration in &facts.declarations {
        if declaration.name != rename.new_name
            || declaration.owner != scope.owner
            || (rust && declaration.kind == DeclarationKind::Field)
            || covers_any(
                away,
                &scope.declaring,
                declaration.span.start,
                declaration.span.end,
            )
        {
            continue;
        }
        found.push(conflict(
            "NAME_TAKEN",
            &scope.declaring,
            declaration.span.line,
            rename,
            &format!(
                "`{}` is already declared in the same scope as `{}`",
                rename.new_name, rename.old_name
            ),
        ));
    }
}

fn covers_any(away: &BTreeSet<(String, usize)>, file: &str, start: usize, end: usize) -> bool {
    away.iter()
        .any(|(path, offset)| path == file && (start..end).contains(offset))
}

/// A method of the same type already carrying the new name, wherever its `impl` is.
fn sibling_methods(
    state: &RepositoryState,
    rename: &Rename,
    scope: &Scope,
    renames: &[Rename],
    found: &mut Vec<Value>,
) {
    let graph = state.graph();
    let moving = renames
        .iter()
        .filter(|other| other.old_name == rename.new_name)
        .filter_map(|other| other.scope.as_ref().map(|scope| scope.id.as_str()))
        .collect::<BTreeSet<_>>();
    let owners = graph
        .edges()
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Method && edge.target.as_str() == scope.id)
        .map(|edge| edge.source.as_str())
        .collect::<BTreeSet<_>>();
    for edge in graph.edges() {
        if edge.kind != EdgeKind::Method || !owners.contains(edge.source.as_str()) {
            continue;
        }
        let Some(sibling) = graph
            .node_index(edge.target.as_str())
            .and_then(|index| graph.node_at(index))
        else {
            continue;
        };
        if sibling.label.trim_end_matches("()") != rename.new_name
            || moving.contains(sibling.id.as_str())
        {
            continue;
        }
        let (file, line) = sibling.span.as_ref().map_or((String::new(), 0), |span| {
            (span.file.clone(), span.start.line)
        });
        found.push(conflict(
            "NAME_TAKEN",
            &file,
            line,
            rename,
            &format!("the type already has a method `{}`", rename.new_name),
        ));
    }
}

/// The new name reaching the method's receiver another way: a subclass, a base class or an
/// implemented trait carrying it, or a name the runtime calls implicitly (see
/// [`super::rename_calls::inherited`]).
fn inherited_methods(
    state: &RepositoryState,
    rename: &Rename,
    scope: &Scope,
    away: &BTreeSet<(String, usize)>,
    found: &mut Vec<Value>,
) {
    let Some(declared) = rename.planned.get(&scope.declaring).and_then(|sites| {
        sites
            .iter()
            .find(|(_, role)| *role == Role::Declaration)
            .map(|(offset, _)| *offset)
    }) else {
        return;
    };
    let renamed = super::rename_calls::Renamed {
        declaring: &scope.declaring,
        declared,
        old: &rename.old_name,
        new: &rename.new_name,
        owner: scope.owner.as_deref(),
        away,
    };
    for (kind, file, line, reason) in super::rename_calls::inherited(state, &renamed) {
        let line = if line == 0 && file == scope.declaring {
            scope.line
        } else {
            line
        };
        found.push(conflict(kind, &file, line, rename, &reason));
    }
}

/// Files with a planned reference outside any function: the name is resolved in file scope.
fn module_level_references(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
) -> BTreeSet<String> {
    let mut open = BTreeSet::new();
    for (file, sites) in &rename.planned {
        let Some((source, facts)) = files.get(state, file) else {
            continue;
        };
        if sites.iter().any(|(offset, role)| {
            *role == Role::Reference
                && !qualified(source, *offset)
                && enclosing(file, source, facts, *offset).is_none()
        }) {
            open.insert(file.clone());
        }
    }
    open
}

/// Imports and file-scope declarations of the new name in a file that binds the old one.
fn file_scope(
    state: &RepositoryState,
    files: &mut Files,
    rename: &Rename,
    scope: &Scope,
    file: &str,
    away: &BTreeSet<(String, usize)>,
    found: &mut Vec<Value>,
) {
    let Some((source, facts)) = files.get(state, file) else {
        return;
    };
    for import in super::rename_scripts::imports(file, source, facts) {
        if !import
            .bindings
            .iter()
            .any(|(_, local)| *local == rename.new_name)
        {
            continue;
        }
        let moved = occurrences(file, source, &rename.new_name)
            .iter()
            .filter(|occurrence| occurrence.start >= import.start && occurrence.end <= import.end)
            .any(|occurrence| away.contains(&(file.to_owned(), occurrence.start)));
        if moved {
            continue;
        }
        found.push(conflict(
            "NAME_TAKEN",
            file,
            import.line,
            rename,
            &format!(
                "`{}` is already imported into {file}, which would also bind the renamed `{}`",
                rename.new_name, rename.old_name
            ),
        ));
    }
    if file == scope.declaring {
        return;
    }
    for declaration in &facts.declarations {
        if declaration.name != rename.new_name
            || declaration.owner.is_some()
            || matches!(
                declaration.kind,
                DeclarationKind::Method | DeclarationKind::Field
            )
            || covers_any(away, file, declaration.span.start, declaration.span.end)
        {
            continue;
        }
        found.push(conflict(
            "NAME_TAKEN",
            file,
            declaration.span.line,
            rename,
            &format!(
                "`{}` is already declared in {file}, which would also bind the renamed `{}`",
                rename.new_name, rename.old_name
            ),
        ));
    }
}

/// The innermost function (or function-valued binding) around `offset`: its range and name.
fn enclosing(
    path: &str,
    source: &str,
    facts: &Facts,
    offset: usize,
) -> Option<(usize, usize, String)> {
    facts
        .declarations
        .iter()
        .filter(|declaration| {
            matches!(
                declaration.kind,
                DeclarationKind::Function
                    | DeclarationKind::Method
                    | DeclarationKind::Constant
                    | DeclarationKind::Variable
            )
        })
        .filter_map(|declaration| {
            let (start, end) = if is_python(path) {
                let range = crate::declaration::locate(
                    source,
                    path,
                    &declaration.name,
                    declaration.span.line,
                )
                .filter(|range| range.end_proven)?;
                (range.start, range.end)
            } else {
                (declaration.extent.start, declaration.extent.end)
            };
            (start <= offset && offset < end).then(|| (start, end, declaration.name.clone()))
        })
        .min_by_key(|(start, end, _)| end - start)
}

/// Two renames in one batch giving one new name to two symbols that share a scope or a file
/// that binds both.
fn batch_collisions(renames: &[Rename]) -> Vec<Value> {
    let mut found = Vec::new();
    for (index, first) in renames.iter().enumerate() {
        for second in renames.iter().skip(index + 1) {
            if first.new_name != second.new_name {
                continue;
            }
            let shared = match (first.scope.as_ref(), second.scope.as_ref()) {
                (Some(one), Some(two)) => {
                    if one.declaring == two.declaring
                        && one.owner == two.owner
                        && one.method == two.method
                    {
                        Some(one.declaring.clone())
                    } else {
                        binding_files(first, one)
                            .intersection(&binding_files(second, two))
                            .next()
                            .cloned()
                    }
                }
                (None, None) => Some(String::new()),
                _ => None,
            };
            if let Some(file) = shared {
                // The line of the second declaration in the shared file, else of the first; 0
                // when the shared file declares neither (it imports both).
                let line = [second.scope.as_ref(), first.scope.as_ref()]
                    .into_iter()
                    .flatten()
                    .find(|scope| scope.declaring == file)
                    .map_or(0, |scope| scope.line);
                found.push(json!({
                    "kind": "NAME_COLLISION",
                    "newName": first.new_name,
                    "from": [first.old_name, second.old_name],
                    "file": file,
                    "line": line,
                    "reason": "more than one symbol would end up with this name in one scope",
                }));
            }
        }
    }
    found
}

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset.min(source.len())].matches('\n').count() + 1
}

// ---------------------------------------------------------------------------------------------
// Completeness
// ---------------------------------------------------------------------------------------------

/// Decides each rename's completeness from its evidence and lists what it could not prove.
///
/// A rename is `COMPLETE` only when every site it plans is backed by a graph edge or a parser
/// and the repository-wide net leaves no code occurrence unexplained and no file unread.
/// Renames that share an old name share one net, so one never reports another's sites. A rename
/// that rewrites text (a route, a label that is not an identifier) is judged by
/// [`settle_text`].
pub(super) fn settle(state: &RepositoryState, renames: &mut [Rename]) {
    settle_symbols(state, renames);
    for rename in renames.iter_mut().filter(|rename| rename.scope.is_none()) {
        settle_text(state, rename);
    }
}

/// Settles one rename against what its net leaves open (`open` sites, listed in `listing`).
///
/// Only what keeps the plan `PARTIAL` goes to `uncertain`; string and comment text that merely
/// spells the old name goes to `text`, so a `COMPLETE` plan never lists an uncertain site.
fn settle_one(rename: &mut Rename, open: usize, listing: &Listing) {
    let own = rename.unbacked.len() + rename.beyond.len();
    rename.completeness =
        Completeness::from_evidence(rename.unbacked.len(), open + rename.beyond.len());
    let mut uncertain = listing.open.clone();
    uncertain.extend(rename.unbacked.iter().chain(&rename.beyond).cloned());
    rename.uncertain = uncertain;
    rename.uncertain_count = listing.open_total + own;
    rename.text.clone_from(&listing.text);
    rename.text_count = listing.text_total;
}

/// A text rewrite's completeness: the text is what it renames, so every other spelling of it —
/// in code, a string or a comment — is open, as is every file the net could not read.
fn settle_text(state: &RepositoryState, rename: &mut Rename) {
    let mut explained = Explained::new();
    for (file, sites) in &rename.planned {
        for (offset, _) in sites {
            explained.range(file, *offset, offset + rename.old_name.len());
        }
    }
    let net = NameNet::scan(state, &rename.old_name, &explained);
    let listed = listing(state, &net, &[], &rename.old_name, &Shape::default());
    let mut open = listed.open;
    open.extend(listed.text);
    open.truncate(MOST_UNCERTAIN);
    let merged = Listing {
        open,
        open_total: listed.open_total + listed.text_total,
        text: Vec::new(),
        text_total: 0,
    };
    settle_one(rename, net.open_count() + net.text.len(), &merged);
}

/// A module's Python stub beside it: `pkg/core.pyi` for `pkg/core.py`, and the other way round.
/// A type checker reads the stub instead of the module, so the two are one interface.
fn stub_sibling(path: &str) -> Option<String> {
    path.strip_suffix(".pyi")
        .map(|stem| format!("{stem}.py"))
        .or_else(|| path.strip_suffix(".py").map(|stem| format!("{stem}.pyi")))
}

/// [`settle`] for the renames of identifier-named symbols.
fn settle_symbols(state: &RepositoryState, renames: &mut [Rename]) {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, rename) in renames.iter().enumerate() {
        if rename.scope.is_some() {
            groups
                .entry(rename.old_name.clone())
                .or_default()
                .push(index);
        }
    }
    for (name, members) in groups {
        let mut explained = Explained::new();
        let mut ids = BTreeSet::new();
        let mut shape = Shape::default();
        let mut callable = true;
        // The languages the renamed symbols are declared in; `None` once one is unknown or may
        // be called from another language.
        let mut families = Some(BTreeSet::new());
        for rename in members.iter().filter_map(|index| renames.get(*index)) {
            if let Some(scope) = rename.scope.as_ref() {
                ids.insert(scope.id.clone());
                shape.method |= scope.method;
                callable &= scope.callable;
                shape.stubs.extend(stub_sibling(&scope.declaring));
                let family = super::rename_calls::family(&scope.declaring)
                    .filter(|family| !exported_across(state, &scope.declaring, family));
                families = families.zip(family).map(|(mut known, family)| {
                    known.insert(family);
                    known
                });
            }
            for (file, sites) in &rename.planned {
                for (offset, _) in sites {
                    explained.range(file, *offset, offset + name.len());
                }
            }
            for (file, offset) in &rename.explained {
                explained.range(file, *offset, offset + name.len());
            }
        }
        let (found, unreadable) = repository_occurrences(state, &name);
        let kind = Kind {
            method: shape.method,
            callable,
            stubs: &shape.stubs,
        };
        explain_others(state, &name, &ids, &found, &kind, &mut explained);
        let mut net = NameNet {
            unreadable,
            ..NameNet::default()
        };
        let mut sources: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut other_language = Vec::new();
        for occurrence in found {
            if explained.covers(&occurrence) {
                continue;
            }
            if foreign(families.as_ref(), &occurrence) {
                other_language.push(occurrence);
                continue;
            }
            let source = sources
                .entry(occurrence.file.clone())
                .or_insert_with(|| read_source(state.root(), &occurrence.file));
            let expanded = source.as_deref().is_some_and(|source| {
                attribute_path(&occurrence.file, source, &occurrence.occurrence)
            });
            if occurrence.occurrence.context.is_code() || expanded {
                net.unexplained.push(occurrence);
            } else {
                net.text.push(occurrence);
            }
        }
        net.promote_doc_tests(state);
        let listed = listing(state, &net, &other_language, &name, &shape);
        let calls = if shape.method {
            call_forms(state, &net)
        } else {
            0
        };
        for index in members {
            if let Some(rename) = renames.get_mut(index) {
                settle_one(rename, net.open_count(), &listed);
                if rename.scope.as_ref().is_some_and(|scope| scope.method) {
                    rename.call_sites = calls;
                }
                rename.dangling = dangling(state, rename, &net);
            }
        }
    }
}

/// A code occurrence in a file of another language than every renamed symbol's, when none of
/// them can be called across languages (see [`exported_across`]). Text stays, since a string may
/// name it.
fn foreign(families: Option<&BTreeSet<&'static str>>, found: &RepoOccurrence) -> bool {
    found.occurrence.context.is_code()
        && families.is_some_and(|families| {
            super::rename_calls::family(&found.file)
                .is_some_and(|family| !families.is_empty() && !families.contains(family))
        })
}

/// Whether a symbol declared in `path` may be called from another language: anything declared
/// in C (every language has a C foreign-function interface), Solidity (its ABI is called from
/// scripts) or SQL (called by name from any client), and anything in a file carrying a binding
/// or export marker for another language.
///
/// The marker is looked for in the whole declaring file, so a `#[pymethods]` block or an
/// `extern "C"` item anywhere in it counts: a missed marker would hide a caller, an extra one
/// only lists occurrences a reviewer can dismiss.
fn exported_across(state: &RepositoryState, path: &str, family: &str) -> bool {
    let markers: &[&str] = match family {
        "c" | "solidity" | "sql" => return true,
        "rust" => &[
            "no_mangle",
            "export_name",
            "extern \"C\"",
            "extern \"C-unwind\"",
            "extern \"system\"",
            "extern fn",
            "wasm_bindgen",
            "pyfunction",
            "pymethods",
            "pyclass",
            "pymodule",
            "napi",
            "uniffi",
            "cxx::bridge",
            "extendr",
            "rustler",
            "jni",
            "Java_",
            "flutter_rust_bridge",
        ],
        "go" => &["//export", "import \"C\""],
        "jvm" => &[" native ", "external fun", "@JvmStatic", "@JvmName"],
        "dotnet" => &[
            "DllImport",
            "LibraryImport",
            "UnmanagedCallersOnly",
            "ComVisible",
        ],
        _ => return false,
    };
    read_source(state.root(), path)
        .is_none_or(|source| markers.iter().any(|marker| source.contains(marker)))
}

/// Keys of attribute arguments whose string is a function path a derive expands into a call:
/// serde's, and the common validation, builder and CLI derives'.
const PATH_KEYS: [&str; 16] = [
    "default",
    "with",
    "serialize_with",
    "deserialize_with",
    "skip_serializing_if",
    "getter",
    "custom",
    "function",
    "validator",
    "value_parser",
    "parse_with",
    "from_fn",
    "try_from_fn",
    "handler",
    "callback",
    "predicate",
];

/// Whether a string occurrence is a Rust path a derive or an attribute macro expands into code:
/// the whole string is a path ending in the name, written inside an attribute, and either
/// qualified (`"crate::a::Config::default_port"`) or the value of a key that takes a function
/// (`#[serde(default = "default_port")]`). Renaming the item without it leaves the expansion
/// calling a name that no longer exists. A `rename = "name"` or a doc string is text.
fn attribute_path(path: &str, source: &str, occurrence: &Occurrence) -> bool {
    if occurrence.context.is_code() || super::rename_calls::family(path) != Some("rust") {
        return false;
    }
    let path_character =
        |character: char| character.is_alphanumeric() || matches!(character, '_' | ':');
    let head = &source[..occurrence.start];
    let open = head.trim_end_matches(path_character);
    let tail = &source[occurrence.end..];
    if !open.ends_with('"') || !tail.starts_with('"') {
        return false;
    }
    let qualified = head.len() > open.len();
    let key = open[..open.len() - 1]
        .trim_end()
        .strip_suffix('=')
        .map(|before| word_before(before, before.len()));
    if !qualified && !key.is_some_and(|key| PATH_KEYS.contains(&key)) {
        return false;
    }
    // Out through the brackets around the string: an unclosed `#[` is an attribute, an unclosed
    // `{` or a `;` is a body.
    let mut depth = 0_usize;
    for (index, character) in open[..open.len() - 1].char_indices().rev() {
        if open.len() - index > 4096 {
            return false;
        }
        match character {
            ']' | ')' | '}' => depth += 1,
            '[' | '(' | '{' if depth > 0 => depth -= 1,
            '[' => return open[..index].trim_end_matches('!').ends_with('#'),
            '{' | ';' if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

/// The refusal for a rename that would leave a shorthand property of the symbol reading a name
/// that no longer exists (see [`dangling`]).
pub(super) fn left_dangling(rename: &Rename) -> Option<Value> {
    let (file, line) = rename.dangling.first()?;
    Some(json!({
        "status": "BLOCKED",
        "reason": format!(
            "renaming `{}` would leave the shorthand property `{{ {} }}` at {file}:{line} reading \
             a name that no longer exists; a shorthand property is both the object's key and a \
             reference, and rename_symbol does not split it into `{}: {}`",
            rename.old_name, rename.old_name, rename.old_name, rename.new_name
        ),
        "oldName": rename.old_name,
        "newName": rename.new_name,
        "shorthandProperties": rename
            .dangling
            .iter()
            .map(|(file, line)| json!({"file": file, "line": line}))
            .collect::<Vec<_>>(),
        "uncertainReferences": rename.uncertain,
        "uncertainCount": rename.uncertain_count,
        "next": "nothing was planned. Write each shorthand property out as `name: name` first, \
                 then rename again; the key is then a property name and stays.",
    }))
}

/// For a JavaScript or TypeScript symbol bound at module level: unexplained shorthand properties
/// of it (`module.exports = { name }`, `export default { name }`) outside every function of a
/// file the rename binds the name in. Nothing there can shadow the binding, so each is the
/// symbol, and renaming the declaration without it leaves the object reading a name that no
/// longer exists.
fn dangling(state: &RepositoryState, rename: &Rename, net: &NameNet) -> Vec<(String, u32)> {
    let Some(scope) = rename.scope.as_ref() else {
        return Vec::new();
    };
    if scope.method || !scope.module_level || !is_script(&scope.declaring) {
        return Vec::new();
    }
    let bound = binding_files(rename, scope);
    let mut files: BTreeMap<&str, Option<(String, String, Facts)>> = BTreeMap::new();
    let mut found = Vec::new();
    for occurrence in &net.unexplained {
        if !bound.contains(&occurrence.file)
            || !is_script(&occurrence.file)
            || is_python(&occurrence.file)
        {
            continue;
        }
        let read = files.entry(occurrence.file.as_str()).or_insert_with(|| {
            let source = read_source(state.root(), &occurrence.file)?;
            let code = crate::lexical::code_only(&occurrence.file, &source);
            let facts =
                weavatrix_parse::extract_path(&occurrence.file, &source).unwrap_or_default();
            Some((source, code, facts))
        });
        let Some((source, code, facts)) = read.as_ref() else {
            continue;
        };
        let (start, end) = (occurrence.occurrence.start, occurrence.occurrence.end);
        if shorthand_property(code, start, end)
            && enclosing(&occurrence.file, source, facts, start).is_none()
        {
            found.push((occurrence.file.clone(), occurrence.occurrence.line));
        }
    }
    found
}

/// `{ name }` or `{ a, name, b }` in an object literal, not a destructuring pattern.
fn shorthand_property(code: &str, start: usize, end: usize) -> bool {
    let head = code[..start].trim_end();
    let tail = code[end..].trim_start();
    if !(head.ends_with('{') || head.ends_with(','))
        || !(tail.starts_with('}') || tail.starts_with(','))
    {
        return false;
    }
    let mut depth = 0_usize;
    let mut open = None;
    for (index, byte) in code.as_bytes()[..start].iter().enumerate().rev() {
        match byte {
            b'}' | b')' | b']' => depth += 1,
            b'{' if depth == 0 => {
                open = Some(index);
                break;
            }
            b'{' | b'(' | b'[' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let Some(open) = open else {
        return false;
    };
    let before = code[..open].trim_end();
    let pattern = ["const", "let", "var", "import", "export"]
        .contains(&word_before(code, before.len()))
        && !before.ends_with('=');
    let close = open + block_close(&code[open..]);
    let assigned = code[close..].trim_start().starts_with('=')
        && !code[close..].trim_start().starts_with("==")
        && !code[close..].trim_start().starts_with("=>");
    let literal = before.ends_with(['=', '(', ',', ':', '[', '?'])
        || before.ends_with("return")
        || before.ends_with("default");
    literal && !pattern && !assigned
}

/// The offset one past the brace closing the one `text` opens with.
fn block_close(text: &str) -> usize {
    let mut depth = 0_usize;
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
    }
    text.len()
}

/// How many unexplained code occurrences are written the way a method is called or named:
/// `.name(..)`, `Type::name`, and — outside Rust, where `x.name` reads a field — `x.name`.
///
/// A doc test is not counted. `cargo check` never compiles it, and the plan already stays
/// `PARTIAL` with it listed as `DOC_TEST`, as for a free function; counting it would refuse
/// every method whose own doc example calls it.
fn call_forms(state: &RepositoryState, net: &NameNet) -> usize {
    let mut sources: BTreeMap<&str, Option<String>> = BTreeMap::new();
    let mut calls = 0;
    for found in &net.unexplained {
        if super::name_net::is_doc_test(found) {
            continue;
        }
        let source = sources
            .entry(found.file.as_str())
            .or_insert_with(|| read_source(state.root(), &found.file));
        let Some(source) = source.as_deref() else {
            continue;
        };
        let shape = form(source, found.occurrence.start, found.occurrence.end);
        let rust = super::rename_calls::family(&found.file) == Some("rust");
        if matches!(shape, "METHOD_CALL" | "PATH") || (shape == "MEMBER" && !rust) {
            calls += 1;
        }
    }
    calls
}

/// What kind of symbols a group of renames with one old name is.
struct Kind<'a> {
    method: bool,
    callable: bool,
    /// The Python stubs beside the declaring modules, whose declarations are not another
    /// symbol's: they are the renamed symbol's own typed interface.
    stubs: &'a BTreeSet<String>,
}

/// How a group's occurrences are listed: a method's `.name(` calls lead, and an occurrence in a
/// declaring module's stub says why it matters.
#[derive(Default)]
struct Shape {
    method: bool,
    stubs: BTreeSet<String>,
}

/// One net's entries, most relevant first and capped, with how many there are of each.
struct Listing {
    /// What keeps the plan `PARTIAL`: open code occurrences, doc tests, unread files.
    open: Vec<Value>,
    open_total: usize,
    /// String and comment text spelling the name.
    text: Vec<Value>,
    text_total: usize,
}

/// Explains what belongs to *other* symbols named `name`: every declaration of that name, each
/// reference a graph edge resolves to one of them, and — for a function or method — each
/// `name::x` path segment, which names a module or a type, never a function.
///
/// For a method, a same-named declaration elsewhere may be the trait or base declaration it
/// implements, or an override of it — renaming one without the others breaks the trait or
/// silently changes which method runs — so those declarations stay unexplained. So does a
/// declaration in the declaring module's own Python stub (`core.pyi` beside `core.py`): it is
/// this symbol's typed interface, and a type checker reads it instead of the module.
fn explain_others(
    state: &RepositoryState,
    name: &str,
    ids: &BTreeSet<String>,
    found: &[RepoOccurrence],
    kind: &Kind<'_>,
    explained: &mut Explained,
) {
    let mut by_file: BTreeMap<&str, Vec<Occurrence>> = BTreeMap::new();
    for occurrence in found
        .iter()
        .filter(|found| found.occurrence.context.is_code())
    {
        by_file
            .entry(occurrence.file.as_str())
            .or_default()
            .push(occurrence.occurrence);
    }
    let mut sources = BTreeMap::new();
    for file in by_file.keys() {
        let Some(source) = read_source(state.root(), file) else {
            continue;
        };
        if !kind.method
            && !kind.stubs.contains(*file)
            && let Some(facts) = weavatrix_parse::extract_path(file, &source)
        {
            for declaration in facts.declarations.iter().filter(|item| item.name == name) {
                explained.range(file, declaration.span.start, declaration.span.end);
            }
        }
        if kind.callable {
            for occurrence in by_file.get(file).into_iter().flatten() {
                if path_segment(&source, occurrence.start, name.len()) {
                    explained.range(file, occurrence.start, occurrence.end);
                }
            }
        }
        sources.insert(*file, source);
    }
    let graph = state.graph();
    let others = graph
        .nodes()
        .iter()
        .filter(|node| {
            !ids.contains(node.id.as_str())
                && !matches!(node.kind, NodeKind::File | NodeKind::Repository)
                && node.label.trim_end_matches("()") == name
                && !node
                    .span
                    .as_ref()
                    .is_some_and(|span| kind.stubs.contains(&span.file.replace('\\', "/")))
        })
        .map(|node| node.id.as_str())
        .collect::<BTreeSet<_>>();
    for edge in graph.edges() {
        if !matches!(edge.kind, EdgeKind::Calls | EdgeKind::References)
            || !others.contains(edge.target.as_str())
        {
            continue;
        }
        let Some(span) = edge.provenance.span.as_ref() else {
            continue;
        };
        let file = span.file.replace('\\', "/");
        let (Some(source), Some(on_file)) =
            (sources.get(file.as_str()), by_file.get(file.as_str()))
        else {
            continue;
        };
        if let Some(occurrence) =
            first_at_or_after(source, on_file, span.start.line, span.start.column)
        {
            explained.range(&file, occurrence.start, occurrence.end);
        }
    }
}

/// The first code occurrence on 1-based `line` at or after 1-based byte `column`.
pub(super) fn first_at_or_after(
    source: &str,
    found: &[Occurrence],
    line: u32,
    column: u32,
) -> Option<Occurrence> {
    found
        .iter()
        .filter(|occurrence| occurrence.line == line && occurrence.context.is_code())
        .filter(|occurrence| byte_column(source, occurrence.start) >= column)
        .min_by_key(|occurrence| occurrence.start)
        .copied()
}

/// The 1-based byte column of `offset` on its line.
pub(super) fn byte_column(source: &str, offset: usize) -> u32 {
    let line_start = source[..offset.min(source.len())]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    u32::try_from(offset - line_start + 1).unwrap_or(u32::MAX)
}

/// How an unexplained occurrence is written, so a reviewer can tell a method call from noise.
fn form(source: &str, start: usize, end: usize) -> &'static str {
    let head = source[..start].trim_end();
    let tail = source[end..].trim_start();
    if head.ends_with('.') && !head.ends_with("..") {
        if tail.starts_with('(') || tail.starts_with("::<") {
            "METHOD_CALL"
        } else {
            "MEMBER"
        }
    } else if head.ends_with("::") {
        "PATH"
    } else {
        "BARE"
    }
}

fn excerpt(source: &str, offset: usize) -> String {
    let start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |index| offset + index);
    source[start..end].trim().chars().take(160).collect()
}

/// Why a code occurrence of the old name is open, by how it is written.
fn unproven_reason(form: &str) -> &'static str {
    match form {
        "METHOD_CALL" => {
            "a method call of the old name; no graph edge or receiver proves it calls the renamed \
             symbol, so it is not edited"
        }
        "MEMBER" => {
            "a member or field of the old name; nothing proves it is, or is not, the renamed \
             symbol, so it is not edited"
        }
        "PATH" => {
            "a path ending in the old name that no scope resolves to the renamed symbol; it is not \
             edited"
        }
        _ => {
            "code naming the old name that no graph edge, import or scope proves is the renamed \
             symbol (a macro body, a value use, an unlinked consumer); it is not edited"
        }
    }
}

/// One unexplained code occurrence as an uncertain reference, with its rank in the listing.
///
/// For a method, a `.name(` call is the likeliest real call site and leads the list; for
/// anything else a bare or path-qualified use does. A doc test, a path in an attribute string a
/// derive expands, and an occurrence in the declaring module's stub say so.
fn open_entry(found: &RepoOccurrence, source: &str, name: &str, shape: &Shape) -> (u8, Value) {
    if super::name_net::is_doc_test(found) {
        return (0, super::name_net::doc_test_reference(found, name));
    }
    let occurrence = &found.occurrence;
    let written = form(source, occurrence.start, occurrence.end);
    let rank = match (shape.method, written) {
        (true, "METHOD_CALL") | (false, "BARE" | "PATH") => 0,
        (true, "MEMBER") => 1,
        _ => 2,
    };
    // The only string occurrence the net holds as code (see `attribute_path`).
    let (kind, reason) = if occurrence.context == crate::lexical::Context::StringText {
        (
            "ATTRIBUTE_PATH",
            "a path in an attribute's string (`#[serde(default = \"...\")]`) that a derive expands \
             into a call of the old name; this plan does not edit it",
        )
    } else if shape.stubs.contains(&found.file) {
        (
            "STUB_OCCURRENCE",
            "the declaring module's type stub spells the old name; a type checker reads the stub \
             instead of the module, and this plan does not edit it",
        )
    } else {
        ("UNPROVEN_OCCURRENCE", unproven_reason(written))
    };
    (
        rank,
        json!({
            "file": found.file,
            "line": occurrence.line,
            "kind": kind,
            "context": occurrence.context.as_str(),
            "form": written,
            "excerpt": excerpt(source, occurrence.start),
            "reason": reason,
        }),
    )
}

/// The entries of one net, each kind most relevant first, deduplicated and capped.
///
/// Open code occurrences (doc tests and attribute paths included) and files nobody could read
/// keep a plan `PARTIAL`. String and comment text that spells the name is listed apart, because
/// it is no use of the symbol, and so is code in another language that cannot call the symbol
/// (`other_language`), after the text.
fn listing(
    state: &RepositoryState,
    net: &NameNet,
    other_language: &[RepoOccurrence],
    name: &str,
    shape: &Shape,
) -> Listing {
    let mut sources: BTreeMap<&str, Option<String>> = BTreeMap::new();
    let mut open: Vec<(u8, String, u32, Value)> = Vec::new();
    let mut text: Vec<(u8, String, u32, Value)> = Vec::new();
    for found in other_language {
        text.push((
            1,
            found.file.clone(),
            found.occurrence.line,
            json!({
                "file": found.file,
                "line": found.occurrence.line,
                "kind": "OTHER_LANGUAGE_OCCURRENCE",
                "context": found.occurrence.context.as_str(),
                "reason": "code in another language, which cannot call the symbol: nothing \
                           exports it across languages",
            }),
        ));
    }
    for (found, code) in net
        .unexplained
        .iter()
        .map(|found| (found, true))
        .chain(net.text.iter().map(|found| (found, false)))
    {
        let source = sources
            .entry(found.file.as_str())
            .or_insert_with(|| read_source(state.root(), &found.file));
        let Some(source) = source.as_deref() else {
            continue;
        };
        let occurrence = &found.occurrence;
        let key = (found.file.clone(), occurrence.line);
        if code {
            let (rank, entry) = open_entry(found, source, name, shape);
            open.push((rank, key.0, key.1, entry));
        } else {
            text.push((
                0,
                key.0,
                key.1,
                json!({
                    "file": found.file,
                    "line": occurrence.line,
                    "kind": "TEXT_OCCURRENCE",
                    "context": occurrence.context.as_str(),
                    "excerpt": excerpt(source, occurrence.start),
                    "reason": "string or comment text spelling the old name; it is not edited, and \
                               a dynamic lookup, a route table or a doc link may still depend on it",
                }),
            ));
        }
    }
    for file in &net.unreadable {
        open.push((
            4,
            file.clone(),
            0,
            json!({
                "file": file,
                "kind": "UNREADABLE_FILE",
                "reason": "the file could not be read, so its references were not checked",
            }),
        ));
    }
    let (open, open_total) = ranked(open);
    let (text, text_total) = ranked(text);
    Listing {
        open,
        open_total,
        text,
        text_total,
    }
}

/// Entries sorted by rank, file and line, each listed once, capped; and how many there are.
fn ranked(mut entries: Vec<(u8, String, u32, Value)>) -> (Vec<Value>, usize) {
    entries.sort_by(|left, right| (left.0, &left.1, left.2).cmp(&(right.0, &right.1, right.2)));
    let mut seen = BTreeSet::new();
    let listed = entries
        .into_iter()
        .map(|(_, _, _, entry)| entry)
        .filter(|entry| seen.insert(format!("{entry:?}")))
        .collect::<Vec<_>>();
    let total = listed.len();
    (listed.into_iter().take(MOST_UNCERTAIN).collect(), total)
}

/// Every uncertain reference of a batch, each listed once.
pub(super) fn merged_uncertain(renames: &[Rename]) -> (Vec<Value>, usize) {
    merged(renames, |rename| {
        (&rename.uncertain, rename.uncertain_count)
    })
}

/// Every string or comment occurrence of a batch's old names, each listed once.
pub(super) fn merged_text(renames: &[Rename]) -> (Vec<Value>, usize) {
    merged(renames, |rename| (&rename.text, rename.text_count))
}

fn merged(
    renames: &[Rename],
    part: impl Fn(&Rename) -> (&Vec<Value>, usize),
) -> (Vec<Value>, usize) {
    let mut seen = BTreeSet::new();
    let listed = renames
        .iter()
        .flat_map(|rename| part(rename).0.iter().cloned())
        .filter(|entry| seen.insert(format!("{entry:?}")))
        .collect::<Vec<_>>();
    let total = renames
        .iter()
        .map(|rename| part(rename).1)
        .sum::<usize>()
        .max(listed.len());
    (listed, total)
}

#[cfg(test)]
mod tests {
    use super::{form, python_names, qualified, word_after, word_before};

    #[test]
    fn a_python_module_path_names_one_file_or_none() {
        let files = [
            "bench/py/src/core.py".to_owned(),
            "bench/py/src/caller.py".to_owned(),
        ];
        assert!(python_names(
            "src.core",
            "bench/py/src/caller.py",
            "bench/py/src/core.py",
            &files
        ));
        assert!(python_names(
            ".core",
            "bench/py/src/caller.py",
            "bench/py/src/core.py",
            &files
        ));
        assert!(!python_names(
            "src.other",
            "bench/py/src/caller.py",
            "bench/py/src/core.py",
            &files
        ));
        let twice = ["a/src/core.py".to_owned(), "b/src/core.py".to_owned()];
        assert!(
            !python_names("src.core", "a/src/x.py", "a/src/core.py", &twice),
            "two files answer to the module path, so neither is proven"
        );
    }

    #[test]
    fn words_around_an_alias_are_read() {
        let source = "import { a as b } from 'x'";
        let at = source.find('b').expect("b");
        assert_eq!(word_before(source, at), "as");
        assert_eq!(word_after(source, source.find('a').expect("a") + 1), "as");
    }

    #[test]
    fn the_form_of_an_occurrence_separates_method_calls_from_members() {
        let source = "x.issue() + y.issue + z::issue + issue";
        let first = source.find("issue").expect("first");
        assert_eq!(form(source, first, first + 5), "METHOD_CALL");
        let second = source[first + 1..].find("issue").expect("second") + first + 1;
        assert_eq!(form(source, second, second + 5), "MEMBER");
        let last = source.rfind("issue").expect("last");
        assert_eq!(form(source, last, last + 5), "BARE");
    }

    #[test]
    fn a_range_or_a_spread_is_a_bare_use() {
        let range = "(0..issue).count()";
        let at = range.find("issue").expect("range");
        assert_eq!(form(range, at, at + 5), "BARE");
        assert!(!qualified(range, at));
        let spread = "f(...issue)";
        let at = spread.find("issue").expect("spread");
        assert!(!qualified(spread, at));
        let member = "x.issue";
        assert!(qualified(member, 2));
    }
}
