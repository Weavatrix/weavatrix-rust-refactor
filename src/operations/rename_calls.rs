//! Method call sites: which ones a rename proves, and the refusal when some stay unproven.
//!
//! No parse knows the type of a call's receiver, so `x.name(..)` is attributed to the renamed
//! method only when nothing else could answer to that call: the name is not a method of the
//! standard library or a common dependency, and the repository declares nothing else that a
//! `.name(..)` could reach in the method's language — in Rust another method (a field or a free
//! function never answers to a dot call), in a script any other declaration, with the name never
//! written other than as a member. Those calls are renamed with `LEXICAL_EXACT` provenance. A
//! Rust associated function that takes no `self` cannot be called with a dot at all, so every
//! `.name(..)` is another type's method.
//!
//! When a method's call sites stay unproven, renaming its declaration alone leaves every caller
//! calling a name that no longer exists. That plan is never offered: the rename is `BLOCKED`
//! with the sites listed, rather than previewed as an applicable `PARTIAL` plan.

use super::rename_paths::{self, MethodWanted, Shape};
use super::rename_symbol::{Rename, Role, add_site, drop_reference};
use crate::lexical::Occurrence;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{NodeKind, RepositoryState};

/// The method a rename starts from.
pub(super) struct Method<'a> {
    pub id: &'a str,
    pub file: &'a str,
    pub name: &'a str,
}

/// What the method proofs found beyond the planned sites.
#[derive(Default)]
pub(super) struct Proved {
    /// Occurrences that provably name something else.
    pub other: BTreeSet<(String, usize)>,
    /// Why `.name(..)` calls were not attributed to the method by its name; `None` when they
    /// were, or when the method cannot be called with a dot.
    pub unproven: Option<&'static str>,
}

/// The language family of a file: code in one family never calls a symbol of another.
pub(super) fn family(path: &str) -> Option<&'static str> {
    let extension = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    Some(match extension.as_str() {
        "rs" => "rust",
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => "script",
        "py" | "pyi" => "python",
        "go" => "go",
        "java" | "kt" | "kts" | "scala" => "jvm",
        "cs" => "dotnet",
        "sol" => "solidity",
        "rb" => "ruby",
        "php" => "php",
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => "c",
        "sql" => "sql",
        _ => return None,
    })
}

/// Adds the method's proven paths and calls to `planned`, drops graph references that provably
/// name something else, and says why calls stayed unproven.
pub(super) fn prove(
    state: &RepositoryState,
    method: &Method<'_>,
    code: &BTreeMap<String, Vec<Occurrence>>,
    sources: &BTreeMap<String, String>,
    planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
) -> Proved {
    let declared = planned.get(method.file).and_then(|sites| {
        sites
            .iter()
            .find(|(_, role)| **role == Role::Declaration)
            .map(|(offset, _)| *offset)
    });
    let Some(declared) = declared else {
        return Proved {
            unproven: Some("UNKNOWN_DECLARATION"),
            ..Proved::default()
        };
    };
    // Each file of the method's language is blanked to its code once, for every check below.
    let texts: BTreeMap<String, String> = code
        .keys()
        .filter(|path| family(path).is_some() && family(path) == family(method.file))
        .filter_map(|path| {
            let source = sources.get(path)?;
            Some((path.clone(), crate::lexical::code_only(path, source)))
        })
        .collect();
    let context = Context {
        state,
        method,
        declared,
        code,
        sources,
        texts,
    };
    match family(method.file) {
        Some("rust") => context.rust(planned),
        Some(kind @ ("script" | "python")) => context.script(kind, planned),
        _ => Proved {
            unproven: Some("UNSUPPORTED_LANGUAGE"),
            ..Proved::default()
        },
    }
}

/// Everything one method proof reads.
struct Context<'a> {
    state: &'a RepositoryState,
    method: &'a Method<'a>,
    declared: usize,
    code: &'a BTreeMap<String, Vec<Occurrence>>,
    sources: &'a BTreeMap<String, String>,
    /// The code-only text of every file of the method's language holding its name.
    texts: BTreeMap<String, String>,
}

impl Context<'_> {
    fn rust(&self, planned: &mut BTreeMap<String, BTreeMap<usize, Role>>) -> Proved {
        let method = self.method;
        let Some(source) = self.sources.get(method.file) else {
            return Proved {
                unproven: Some("UNKNOWN_DECLARATION"),
                ..Proved::default()
            };
        };
        let (shape, owner) = rename_paths::owner_of_method(source, self.declared, method.name);
        let mut proved = Proved::default();
        if let Shape::Inherent { .. } = shape {
            let mut all = self.sources.clone();
            if let Some(owner) = owner.as_deref() {
                for (path, text) in rust_files_mentioning(self.state, owner) {
                    all.entry(path).or_insert(text);
                }
            }
            let wanted = MethodWanted {
                declaring: method.file,
                declared: self.declared,
                name: method.name,
                occurrences: self.code,
                codes: &self.texts,
            };
            let found = rename_paths::method_sites(self.state, &wanted, &all);
            for (path, offset) in found.sites {
                add_site(planned, path, offset, Role::Path);
            }
            proved.other = found.other;
        }
        let calls = self.calls("rust");
        proved.unproven = match shape {
            Shape::Inherent { receiver: false } => {
                // Only a method taking `self` can be called with a dot.
                proved.other.extend(calls);
                None
            }
            Shape::Inherent { receiver: true } => {
                let why = self.rust_unique();
                if why.is_none() {
                    for (path, offset) in calls {
                        add_site(planned, path, offset, Role::MethodCall);
                    }
                }
                why
            }
            Shape::Trait => Some("TRAIT_METHOD"),
            Shape::Unknown => Some("UNKNOWN_DECLARATION"),
        };
        for (path, offset) in &proved.other {
            drop_reference(planned, path, *offset);
        }
        proved
    }

    fn script(
        &self,
        kind: &'static str,
        planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
    ) -> Proved {
        let name = self.method.name;
        let python = kind == "python";
        let standard = if python {
            PYTHON_STANDARD.contains(&name) || (name.starts_with("__") && name.ends_with("__"))
        } else {
            SCRIPT_STANDARD.contains(&name)
        };
        let why = if standard {
            Some("STANDARD_NAME")
        } else if self.declared_elsewhere(kind) {
            Some("DECLARED_ELSEWHERE")
        } else {
            self.script_uses(kind)
        };
        if why.is_none() {
            for (path, offset) in self.calls(kind) {
                add_site(planned, path, offset, Role::MethodCall);
            }
        }
        Proved {
            other: BTreeSet::new(),
            unproven: why,
        }
    }

    /// The occurrences in the files of `kind`, with each file's code-only text.
    fn family_files(&self, kind: &str) -> Vec<(&str, &str, &[Occurrence])> {
        self.code
            .iter()
            .filter(|(path, _)| family(path) == Some(kind))
            .filter_map(|(path, found)| {
                let text = self.texts.get(path)?;
                Some((path.as_str(), text.as_str(), found.as_slice()))
            })
            .collect()
    }

    /// Every `.name(..)` call (`.name::<T>(..)` in Rust, `.name?.(..)` in a script) in the files
    /// of `kind`.
    fn calls(&self, kind: &str) -> Vec<(String, usize)> {
        let mut found = Vec::new();
        for (path, text, occurrences) in self.family_files(kind) {
            for occurrence in occurrences {
                if path == self.method.file && occurrence.start == self.declared {
                    continue;
                }
                let head = text[..occurrence.start].trim_end();
                let tail = text[occurrence.end..].trim_start();
                let member = head.ends_with('.') && !head.ends_with("..");
                let called = tail.starts_with('(')
                    || (kind == "rust" && tail.starts_with("::<"))
                    || (kind == "script" && tail.starts_with("?.("));
                if member && called {
                    found.push((path.to_owned(), occurrence.start));
                }
            }
        }
        found
    }

    /// Another symbol of the same name in the method's language, as the graph knows it.
    fn declared_elsewhere(&self, kind: &str) -> bool {
        self.state.graph().nodes().iter().any(|node| {
            node.id.as_str() != self.method.id
                && !matches!(
                    node.kind,
                    NodeKind::File | NodeKind::Repository | NodeKind::Module
                )
                && super::name_net::bare_name(&node.label) == self.method.name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| family(&span.file.replace('\\', "/")) == Some(kind))
        })
    }

    /// Why a Rust `.name(..)` call might not be this method: the name is a standard one, or
    /// another method carries it.
    ///
    /// Only a method answers to `x.name(..)` in Rust: the compiler refuses to call a field that
    /// way (`(x.name)(..)` is how a callable field is called), and a free function or a local is
    /// never reached through a receiver. So a field, a free `fn` or a binding of the same name
    /// does not make the call ambiguous; another `fn name` in an `impl` or a trait does.
    fn rust_unique(&self) -> Option<&'static str> {
        if RUST_STANDARD.contains(&self.method.name) {
            return Some("STANDARD_NAME");
        }
        let graph = self.state.graph();
        let rust_node = |kind: NodeKind| {
            graph
                .nodes()
                .iter()
                .filter(move |node| {
                    node.id.as_str() != self.method.id
                        && node.kind == kind
                        && super::name_net::bare_name(&node.label) == self.method.name
                })
                .filter_map(|node| node.span.as_ref())
                .filter(|span| family(&span.file) == Some("rust"))
                .map(|span| (span.file.replace('\\', "/"), span.start.line))
        };
        if rust_node(NodeKind::Method).next().is_some() {
            return Some("DECLARED_ELSEWHERE");
        }
        let free = rust_node(NodeKind::Function).collect::<BTreeSet<_>>();
        for (path, text, occurrences) in self.family_files("rust") {
            for occurrence in occurrences {
                if path == self.method.file && occurrence.start == self.declared {
                    continue;
                }
                let declares = word_before(text[..occurrence.start].trim_end()) == "fn";
                if declares && !free.contains(&(path.to_owned(), occurrence.line)) {
                    // A `fn` the graph does not know as a free function: perhaps another type's
                    // method, in an `impl` nested in a body or generated by a macro.
                    return Some("DECLARED_ELSEWHERE");
                }
            }
        }
        None
    }

    /// Why a script `.name(..)` call might not be this method: another declaration of the name,
    /// a use of it other than as a member, or a member assigned, which defines a property.
    fn script_uses(&self, kind: &str) -> Option<&'static str> {
        for (path, text, occurrences) in self.family_files(kind) {
            let Some(source) = self.sources.get(path) else {
                continue;
            };
            if let Some(facts) = weavatrix_parse::extract_path(path, source) {
                let rival = facts.declarations.iter().any(|declaration| {
                    declaration.name == self.method.name
                        && !(path == self.method.file
                            && (declaration.span.start..=declaration.span.end)
                                .contains(&self.declared))
                });
                if rival {
                    return Some("DECLARED_ELSEWHERE");
                }
            }
            for occurrence in occurrences {
                if path == self.method.file && occurrence.start == self.declared {
                    continue;
                }
                let head = text[..occurrence.start].trim_end();
                if !head.ends_with('.') || head.ends_with("..") {
                    return Some("USED_UNQUALIFIED");
                }
                if assigned(text[occurrence.end..].trim_start()) {
                    return Some("ASSIGNED_MEMBER");
                }
            }
        }
        None
    }
}

/// Every indexed Rust file whose text mentions `name` anywhere, by path: the files whose `use`
/// items may reach a type of that name. A plain substring test, since a stray mention in a
/// comment costs one parse and a missed file costs a re-export.
fn rust_files_mentioning(state: &RepositoryState, name: &str) -> BTreeMap<String, String> {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|path| family(path) == Some("rust"))
        .filter_map(|path| {
            let source = crate::evidence::read_source(state.root(), &path)?;
            source.contains(name).then_some((path, source))
        })
        .collect()
}

/// `= x`, `+= x` and the other assignment operators, but not `==`, `===` or `=>`.
fn assigned(tail: &str) -> bool {
    let operator = tail
        .find(|character: char| !"=+-*/%&|^<>?!".contains(character))
        .map_or(tail, |end| &tail[..end]);
    operator.ends_with('=')
        && !matches!(operator, "==" | "===" | "!=" | "!==" | "<=" | ">=")
        && !operator.starts_with("=>")
}

fn word_before(head: &str) -> &str {
    let start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    &head[start..]
}

/// What each reason for an unproven call means, for the refusal.
fn explain(why: &str, name: &str) -> String {
    match why {
        "TRAIT_METHOD" => format!(
            "`{name}` belongs to a trait or a trait implementation: the trait and every \
             implementation would have to be renamed with it"
        ),
        "DECLARED_ELSEWHERE" => format!(
            "another method (in a script, any other declaration) is also named `{name}`, so a \
             `.{name}(..)` call cannot be attributed by its name"
        ),
        "STANDARD_NAME" => format!(
            "`{name}` is also a method of the standard library or a common dependency, so a \
             `.{name}(..)` call may be one of those"
        ),
        "USED_UNQUALIFIED" => format!(
            "`{name}` is also written other than as a member (a local, a key, a destructuring), \
             so its calls cannot be attributed by the name"
        ),
        "ASSIGNED_MEMBER" => format!(
            "a `.{name}` member is assigned somewhere, which defines a property of that name on \
             another object"
        ),
        _ => format!("the declaration of `{name}` could not be read as a method of one type"),
    }
}

/// The refusal for a method rename whose call sites stay unproven: renaming the declaration
/// alone would leave them calling a name that no longer exists.
pub(super) fn left_calls(rename: &Rename) -> Option<Value> {
    let scope = rename.scope.as_ref()?;
    if !scope.method || rename.call_sites == 0 {
        return None;
    }
    let calls = rename.call_sites;
    let because = rename.call_proof.map_or_else(
        || {
            "some of its uses could not be proven to be this method (a path through a type that \
             does not resolve, or a member read without a call)"
                .to_owned()
        },
        |why| explain(why, &rename.old_name),
    );
    Some(json!({
        "status": "BLOCKED",
        "reason": format!(
            "renaming only the declaration would leave {calls} call site(s) calling the old name \
             `{}`: {because}",
            rename.old_name
        ),
        "oldName": rename.old_name,
        "newName": rename.new_name,
        "callSites": calls,
        "callProof": rename.call_proof,
        "provenEdits": rename.edits(),
        "uncertainReferences": rename.uncertain,
        "uncertainCount": rename.uncertain_count,
        "next": "nothing was planned. Every uncertainReference of form METHOD_CALL, PATH or \
                 MEMBER may call this method and rename_symbol cannot prove which do; rename the \
                 declaration and the calls that are this method's together by hand, or give the \
                 method a name no other symbol carries first.",
    }))
}

/// Method names of the Rust standard library and its most common dependencies.
const RUST_STANDARD: &[&str] = &[
    "abs",
    "add",
    "add_assign",
    "all",
    "and",
    "and_modify",
    "and_then",
    "any",
    "append",
    "apply",
    "as_array",
    "as_bool",
    "as_bytes",
    "as_deref",
    "as_deref_mut",
    "as_f64",
    "as_i64",
    "as_millis",
    "as_mut",
    "as_mut_slice",
    "as_object",
    "as_path",
    "as_ptr",
    "as_ref",
    "as_secs",
    "as_slice",
    "as_str",
    "as_u64",
    "binary_search",
    "binary_search_by",
    "binary_search_by_key",
    "bitand",
    "bitor",
    "bitxor",
    "borrow",
    "borrow_mut",
    "build",
    "by_ref",
    "bytes",
    "call",
    "call_mut",
    "call_once",
    "capacity",
    "cause",
    "ceil",
    "chain",
    "char_indices",
    "chars",
    "check",
    "checked_add",
    "checked_div",
    "checked_mul",
    "checked_sub",
    "chunks",
    "chunks_exact",
    "clamp",
    "clear",
    "clone",
    "clone_from",
    "cloned",
    "close",
    "cmp",
    "code",
    "collect",
    "column",
    "compare_exchange",
    "components",
    "concat",
    "consume",
    "contains",
    "contains_key",
    "copied",
    "count",
    "count_ones",
    "create",
    "cycle",
    "data",
    "dedup",
    "dedup_by",
    "dedup_by_key",
    "default",
    "delete",
    "deref",
    "deref_mut",
    "description",
    "deserialize",
    "difference",
    "display",
    "div",
    "downgrade",
    "drain",
    "drop",
    "duration_since",
    "elapsed",
    "emit",
    "ends_with",
    "entry",
    "enumerate",
    "eq",
    "eq_ignore_ascii_case",
    "err",
    "error",
    "exists",
    "expect",
    "expect_err",
    "extend",
    "extend_from_slice",
    "extension",
    "fetch_add",
    "fetch_sub",
    "file",
    "file_name",
    "file_stem",
    "fill",
    "fill_buf",
    "filter",
    "filter_map",
    "find",
    "find_map",
    "finish",
    "first",
    "first_mut",
    "flat_map",
    "flatten",
    "floor",
    "flush",
    "fmt",
    "fold",
    "for_each",
    "from",
    "from_iter",
    "from_str",
    "fuse",
    "ge",
    "get",
    "get_key_value",
    "get_mut",
    "get_or_insert",
    "get_or_insert_with",
    "gt",
    "handle",
    "hash",
    "id",
    "index",
    "index_mut",
    "init",
    "insert",
    "inspect",
    "inspect_err",
    "intersection",
    "into",
    "into_inner",
    "into_iter",
    "into_keys",
    "into_owned",
    "into_values",
    "is_alphabetic",
    "is_alphanumeric",
    "is_ascii",
    "is_ascii_digit",
    "is_dir",
    "is_empty",
    "is_err",
    "is_err_and",
    "is_file",
    "is_none",
    "is_none_or",
    "is_numeric",
    "is_ok",
    "is_ok_and",
    "is_some",
    "is_some_and",
    "is_subset",
    "is_superset",
    "is_whitespace",
    "iter",
    "iter_mut",
    "join",
    "key",
    "keys",
    "kind",
    "label",
    "last",
    "last_mut",
    "le",
    "len",
    "line",
    "lines",
    "load",
    "lock",
    "lt",
    "map",
    "map_err",
    "map_or",
    "map_or_else",
    "map_while",
    "match_indices",
    "matches",
    "max",
    "max_by",
    "max_by_key",
    "merge",
    "message",
    "metadata",
    "min",
    "min_by",
    "min_by_key",
    "mul",
    "name",
    "ne",
    "neg",
    "new",
    "next",
    "next_back",
    "not",
    "notify_all",
    "notify_one",
    "now",
    "nth",
    "offset",
    "ok",
    "ok_or",
    "ok_or_else",
    "open",
    "or",
    "or_default",
    "or_else",
    "or_insert",
    "or_insert_with",
    "parent",
    "parse",
    "partial_cmp",
    "partition",
    "path",
    "peekable",
    "poll",
    "pop",
    "pop_first",
    "pop_last",
    "position",
    "pow",
    "process",
    "product",
    "push",
    "push_str",
    "range",
    "range_mut",
    "read",
    "read_exact",
    "read_line",
    "read_to_end",
    "read_to_string",
    "recv",
    "reduce",
    "rem",
    "remove",
    "render",
    "repeat",
    "replace",
    "replacen",
    "reserve",
    "reset",
    "resize",
    "resolve",
    "result",
    "retain",
    "retain_mut",
    "rev",
    "reverse",
    "rewind",
    "rfind",
    "round",
    "rposition",
    "rsplit",
    "rsplit_once",
    "rsplitn",
    "run",
    "save",
    "scan",
    "seek",
    "send",
    "serialize",
    "set",
    "set_extension",
    "shl",
    "shr",
    "shrink_to_fit",
    "signum",
    "size",
    "size_hint",
    "skip",
    "skip_while",
    "sort",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
    "sort_unstable_by",
    "sort_unstable_by_key",
    "source",
    "span",
    "split",
    "split_at",
    "split_off",
    "split_once",
    "split_whitespace",
    "splitn",
    "spawn",
    "sqrt",
    "start",
    "starts_with",
    "state",
    "status",
    "step_by",
    "stop",
    "store",
    "stream_position",
    "strip_prefix",
    "strip_suffix",
    "sub",
    "sub_assign",
    "sum",
    "swap",
    "symmetric_difference",
    "take",
    "take_while",
    "text",
    "to_ascii_lowercase",
    "to_ascii_uppercase",
    "to_be_bytes",
    "to_digit",
    "to_le_bytes",
    "to_lowercase",
    "to_owned",
    "to_path_buf",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_tokens",
    "to_uppercase",
    "to_vec",
    "trailing_zeros",
    "transpose",
    "trim",
    "trim_end",
    "trim_end_matches",
    "trim_matches",
    "trim_start",
    "trim_start_matches",
    "truncate",
    "try_fold",
    "try_for_each",
    "try_from",
    "try_into",
    "try_lock",
    "try_recv",
    "try_send",
    "type_id",
    "union",
    "unwrap",
    "unwrap_err",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "unzip",
    "update",
    "upgrade",
    "validate",
    "value",
    "values",
    "values_mut",
    "visit",
    "wait",
    "walk",
    "windows",
    "with_capacity",
    "with_extension",
    "with_file_name",
    "wrapping_add",
    "wrapping_mul",
    "wrapping_sub",
    "write",
    "write_all",
    "write_fmt",
    "write_str",
    "xor",
    "zip",
];

/// Method names of JavaScript's built-in objects, the DOM and Node's common modules.
const SCRIPT_STANDARD: &[&str] = &[
    "abort",
    "add",
    "addEventListener",
    "addListener",
    "all",
    "allSettled",
    "any",
    "append",
    "appendChild",
    "apply",
    "assign",
    "at",
    "bind",
    "blur",
    "call",
    "catch",
    "charAt",
    "charCodeAt",
    "clear",
    "click",
    "close",
    "codePointAt",
    "concat",
    "connect",
    "create",
    "debug",
    "defineProperty",
    "delete",
    "destroy",
    "dispatchEvent",
    "emit",
    "end",
    "endsWith",
    "entries",
    "error",
    "every",
    "exec",
    "execute",
    "fetch",
    "fill",
    "filter",
    "finally",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flat",
    "flatMap",
    "floor",
    "focus",
    "forEach",
    "format",
    "freeze",
    "from",
    "get",
    "getAttribute",
    "getElementById",
    "getItem",
    "getTime",
    "handle",
    "has",
    "hasOwnProperty",
    "includes",
    "indexOf",
    "info",
    "init",
    "insert",
    "isArray",
    "isPrototypeOf",
    "join",
    "json",
    "keys",
    "lastIndexOf",
    "listen",
    "load",
    "localeCompare",
    "log",
    "map",
    "match",
    "matchAll",
    "max",
    "min",
    "next",
    "normalize",
    "now",
    "of",
    "off",
    "on",
    "once",
    "open",
    "padEnd",
    "padStart",
    "parse",
    "pipe",
    "pop",
    "push",
    "querySelector",
    "querySelectorAll",
    "race",
    "read",
    "reduce",
    "reduceRight",
    "reject",
    "remove",
    "removeAllListeners",
    "removeChild",
    "removeEventListener",
    "removeItem",
    "removeListener",
    "render",
    "repeat",
    "replace",
    "replaceAll",
    "request",
    "reset",
    "resolve",
    "return",
    "reverse",
    "round",
    "run",
    "save",
    "search",
    "send",
    "set",
    "setAttribute",
    "setItem",
    "shift",
    "slice",
    "some",
    "sort",
    "splice",
    "split",
    "start",
    "startsWith",
    "stop",
    "stringify",
    "subscribe",
    "substr",
    "substring",
    "test",
    "text",
    "then",
    "throw",
    "toFixed",
    "toISOString",
    "toJSON",
    "toLocaleString",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
    "unshift",
    "unsubscribe",
    "update",
    "use",
    "validate",
    "valueOf",
    "values",
    "warn",
    "write",
];

/// Method names of Python's built-in types and most common modules.
const PYTHON_STANDARD: &[&str] = &[
    "add",
    "append",
    "capitalize",
    "clear",
    "close",
    "copy",
    "count",
    "decode",
    "difference",
    "discard",
    "encode",
    "endswith",
    "extend",
    "find",
    "flush",
    "format",
    "fromkeys",
    "get",
    "group",
    "index",
    "insert",
    "intersection",
    "isdigit",
    "items",
    "join",
    "keys",
    "lower",
    "lstrip",
    "match",
    "open",
    "partition",
    "pop",
    "popitem",
    "read",
    "readline",
    "readlines",
    "remove",
    "replace",
    "reverse",
    "rfind",
    "rstrip",
    "run",
    "search",
    "seek",
    "send",
    "setdefault",
    "sort",
    "split",
    "splitlines",
    "start",
    "startswith",
    "strip",
    "sub",
    "tell",
    "union",
    "update",
    "upper",
    "values",
    "write",
    "writelines",
];

#[cfg(test)]
mod tests {
    use super::{assigned, family};

    #[test]
    fn assignments_are_told_from_comparisons_and_arrows() {
        assert!(assigned("= 3"));
        assert!(assigned("+= 1"));
        assert!(assigned("??= x"));
        assert!(!assigned("== 3"));
        assert!(!assigned("=== 3"));
        assert!(!assigned("=> 1"));
        assert!(!assigned("(1)"));
    }

    #[test]
    fn languages_fall_into_families() {
        assert_eq!(family("a/b.rs"), Some("rust"));
        assert_eq!(family("a/b.tsx"), Some("script"));
        assert_eq!(family("a/b.mjs"), family("a/c.ts"));
        assert_eq!(family("a/b.pyi"), Some("python"));
        assert_eq!(family("a/b.vue"), None);
    }
}
