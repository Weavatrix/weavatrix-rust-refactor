//! Names a `.name(..)` call may reach outside the repository: the methods of a language's
//! standard library and of its common dependencies.
//!
//! The lists are generated, not written by hand, because a hand-written list always misses the
//! one name a rename meets (`peek`, `push_back`, `saturating_sub`, `Math.abs`, `os.path.exists`):
//!
//! * `rust_std.txt`: every `pub fn` of `core`, `alloc` and `std` and every `fn` declared in one of
//!   their traits, read from the `rust-src` of the toolchain this crate builds with.
//! * `script_std.txt`: every property of JavaScript's globals and their prototype chains and of
//!   every export of Node's core modules, read from a running Node, plus the DOM, Web Components,
//!   React, Angular and Vue methods a browser or a framework calls.
//! * `python_std.txt`: every attribute of Python's built-in types and of every standard library
//!   module and the classes they export, read from a running Python interpreter.
//!
//! A Rust repository's own dependencies are read from its `Cargo.lock` (see
//! [`super::dependencies`]); the short lists below add the common third-party names a script or a
//! Python file reaches without a lockfile this backend can read.

const RUST_STD: &str = include_str!("rust_std.txt");
const SCRIPT_STD: &str = include_str!("script_std.txt");
const PYTHON_STD: &str = include_str!("python_std.txt");

/// Whether `name` is a method of Rust's standard library or of a very common dependency
/// (`serde_json`, `anyhow`, `itertools`, `syn`, `quote`) a repository may use without a lockfile.
pub(in crate::operations) fn rust(name: &str) -> bool {
    listed(RUST_STD, name) || RUST_COMMON.contains(&name)
}

/// Whether `name` is a property of a JavaScript built-in, Node, the DOM or a common package.
pub(in crate::operations) fn script(name: &str) -> bool {
    listed(SCRIPT_STD, name) || SCRIPT_COMMON.contains(&name)
}

/// Whether `name` is an attribute of a Python built-in, the standard library or a common package.
pub(in crate::operations) fn python(name: &str) -> bool {
    (name.starts_with("__") && name.ends_with("__"))
        || listed(PYTHON_STD, name)
        || PYTHON_COMMON.contains(&name)
}

fn listed(list: &str, name: &str) -> bool {
    list.lines().any(|line| line.trim_end_matches('\r') == name)
}

/// Methods the runtime or a framework calls by name, never written as a call in the code that
/// declares them: renaming one changes behaviour with no call site to rename.
pub(in crate::operations) fn implicit(path: &str, name: &str) -> bool {
    match super::family(path) {
        Some("python") => {
            (name.starts_with("__") && name.ends_with("__") && name.len() > 4)
                || PYTHON_IMPLICIT.contains(&name)
        }
        Some("script") => SCRIPT_IMPLICIT.contains(&name),
        _ => false,
    }
}

const PYTHON_IMPLICIT: &[&str] = &[
    "setUp",
    "tearDown",
    "setUpClass",
    "tearDownClass",
    "asyncSetUp",
    "asyncTearDown",
    "setup_method",
    "teardown_method",
    "setup_class",
    "teardown_class",
];

const SCRIPT_IMPLICIT: &[&str] = &[
    "constructor",
    "toString",
    "valueOf",
    "toJSON",
    "toLocaleString",
    "then",
    "handleEvent",
    "connectedCallback",
    "disconnectedCallback",
    "adoptedCallback",
    "attributeChangedCallback",
    "render",
    "componentDidMount",
    "componentDidUpdate",
    "componentWillUnmount",
    "shouldComponentUpdate",
    "getSnapshotBeforeUpdate",
    "componentDidCatch",
    "getDerivedStateFromProps",
    "getDerivedStateFromError",
    "ngOnInit",
    "ngOnDestroy",
    "ngOnChanges",
    "ngDoCheck",
    "ngAfterViewInit",
    "ngAfterViewChecked",
    "ngAfterContentInit",
    "ngAfterContentChecked",
];

/// Methods of Rust crates common enough to be met without their source at hand.
const RUST_COMMON: &[&str] = &[
    "as_array",
    "as_bool",
    "as_f64",
    "as_i64",
    "as_object",
    "as_object_mut",
    "as_array_mut",
    "as_str",
    "as_u64",
    "as_null",
    "pointer",
    "pointer_mut",
    "context",
    "with_context",
    "downcast",
    "chain",
    "root_cause",
    "backtrace",
    "to_tokens",
    "to_token_stream",
    "into_token_stream",
    "span",
    "byte_range",
    "parse2",
    "parse_quote",
    "sorted",
    "sorted_by",
    "sorted_by_key",
    "unique",
    "dedup",
    "join",
    "group_by",
    "chunk_by",
    "chunks",
    "tuple_windows",
    "tuples",
    "interleave",
    "intersperse",
    "collect_vec",
    "counts",
    "into_group_map",
    "into_group_map_by",
    "minmax",
    "positions",
    "cartesian_product",
    "combinations",
    "permutations",
    "multi_cartesian_product",
    "kmerge",
    "merge_join_by",
    "batching",
    "coalesce",
    "exactly_one",
    "at_most_one",
    "find_position",
    "fold1",
    "tree_fold1",
    "par_iter",
    "par_iter_mut",
    "into_par_iter",
    "par_bridge",
    "block_on",
    "boxed",
    "boxed_local",
    "fuse",
    "then",
    "map_ok",
    "and_then",
    "try_collect",
    "buffer_unordered",
    "buffered",
    "for_each_concurrent",
    "try_for_each_concurrent",
    "await",
    "spawn",
    "spawn_blocking",
    "block_in_place",
    "instrument",
    "in_current_span",
    "with_subscriber",
    "send",
    "recv",
    "subscribe",
    "lock",
    "read",
    "write",
    "captures",
    "captures_iter",
    "is_match",
    "find_iter",
    "replace_all",
    // Names common across frameworks and code generators (serde's derives, visitors, builders).
    "apply",
    "delete",
    "deserialize",
    "emit",
    "label",
    "process",
    "render",
    "reset",
    "resolve",
    "result",
    "save",
    "serialize",
    "state",
    "stop",
    "text",
    "validate",
    "visit",
    "walk",
];

/// Methods of JavaScript packages common enough to be met in any repository.
const SCRIPT_COMMON: &[&str] = &[
    "query",
    "execute",
    "connect",
    "release",
    "listen",
    "use",
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "head",
    "options",
    "all",
    "route",
    "send",
    "json",
    "status",
    "redirect",
    "render",
    "findOne",
    "findById",
    "findAll",
    "findMany",
    "findUnique",
    "findFirst",
    "create",
    "createMany",
    "update",
    "updateMany",
    "upsert",
    "destroy",
    "save",
    "insert",
    "select",
    "where",
    "from",
    "join",
    "orderBy",
    "groupBy",
    "limit",
    "offset",
    "count",
    "aggregate",
    "populate",
    "exec",
    "lean",
    "validate",
    "emit",
    "on",
    "off",
    "once",
    "subscribe",
    "unsubscribe",
    "pipe",
    "next",
    "complete",
    "error",
    "dispatch",
    "commit",
    "mount",
    "unmount",
    "describe",
    "it",
    "test",
    "expect",
    "toBe",
    "toEqual",
    "mock",
    "spyOn",
    "handle",
];

/// Attributes of Python packages common enough to be met in any repository.
const PYTHON_COMMON: &[&str] = &[
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "head",
    "options",
    "request",
    "json",
    "raise_for_status",
    "iter_content",
    "query",
    "filter",
    "filter_by",
    "first",
    "one",
    "one_or_none",
    "scalar",
    "scalars",
    "execute",
    "commit",
    "rollback",
    "flush",
    "refresh",
    "merge",
    "add",
    "add_all",
    "objects",
    "create",
    "save",
    "exclude",
    "annotate",
    "aggregate",
    "values_list",
    "order_by",
    "select_related",
    "prefetch_related",
    "route",
    "register_blueprint",
    "app_context",
    "test_client",
    "reshape",
    "astype",
    "apply",
    "groupby",
    "agg",
    "to_csv",
    "to_dict",
    "to_json",
    "dict",
    "model_dump",
    "model_validate",
    "parse_obj",
    "fixture",
    "mark",
    "parametrize",
    "raises",
    "assert_called_once_with",
    "assert_called_with",
];

#[cfg(test)]
mod tests {
    use super::{implicit, python, rust, script};

    #[test]
    fn the_generated_lists_hold_the_names_a_hand_written_list_missed() {
        for name in [
            "peek",
            "push_back",
            "push_front",
            "pop_front",
            "saturating_sub",
            "checked_rem",
            "abs_diff",
            "get_or_init",
            "downcast_ref",
            "canonicalize",
            "context",
            "with_context",
        ] {
            assert!(rust(name), "{name}");
        }
        for name in ["abs", "exit", "query", "cwd", "readFileSync", "toString"] {
            assert!(script(name), "{name}");
        }
        for name in [
            "exists",
            "dumps",
            "loads",
            "getLogger",
            "__str__",
            "strftime",
        ] {
            assert!(python(name), "{name}");
        }
    }

    #[test]
    fn a_repository_s_own_names_are_not_standard() {
        for name in [
            "blocking",
            "issue",
            "edits",
            "planning_only",
            "renamed_method",
        ] {
            assert!(!rust(name), "{name}");
        }
        assert!(!script("onClickWidget"));
        assert!(!python("bump_up"));
    }

    #[test]
    fn protocol_methods_are_called_implicitly() {
        assert!(implicit("a/m.py", "__str__"));
        assert!(implicit("a/m.mjs", "toString"));
        assert!(!implicit("a/m.mjs", "format"));
        assert!(!implicit("a/m.rs", "fmt"));
    }
}
