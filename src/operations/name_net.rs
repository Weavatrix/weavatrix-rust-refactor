//! The repository-wide check every destructive or rewriting operation runs before it claims
//! "nothing else uses this".
//!
//! The graph's edges are the references its extractors understood. A call inside a macro
//! argument, a constant captured by a format string (`"{LIMIT}"`), a function passed as a
//! callback value, a name looked up with `getattr(module, "name")`, an import used only inside a
//! template literal — none of them is an edge. An operation that trusts edges alone deletes or
//! rewrites as if those uses did not exist, and the result fails to compile or breaks at run
//! time.
//!
//! [`NameNet::scan`] reads every indexed file with [`crate::lexical`] and keeps each occurrence
//! of the name that the operation's own evidence does not explain:
//!
//! * an unexplained code or interpolation occurrence ([`crate::lexical::Context::is_code`]) is a possible use
//!   the graph missed. Any one of them turns a "safe to delete" or "unused" verdict into
//!   `UNPROVEN`, and keeps a rewrite's completeness `PARTIAL`;
//! * a string or comment occurrence is uncertain text (`getattr(m, "name")`, a route table, a
//!   doc link). It is reported, and blocks a deletion, but is never itself edited;
//! * a file the scan could not read is reported by name, because "no other use" cannot be
//!   claimed over a file nobody read.
//!
//! An occurrence proves the *name* appears, never that it refers to *this* symbol: a local
//! variable or another type's method may share it. That is the point — the operation cannot tell,
//! so it must not claim.

use crate::lexical::{RepoOccurrence, repository_occurrences};
use blazingly_json::{Value, json};
use weavatrix_rust::RepositoryState;

/// How many occurrences a report lists before it only counts.
const REPORT_CAP: usize = 40;

/// The sites an operation already accounts for: its own declaration, the references it proved
/// and will edit, the lines its graph edges point at.
#[derive(Debug, Default, Clone)]
pub(crate) struct Explained {
    ranges: Vec<(String, usize, usize)>,
    lines: Vec<(String, u32)>,
}

impl Explained {
    /// An empty set: nothing is explained yet.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Explains every occurrence whose name lies inside `start..end` of `file`.
    pub(crate) fn range(&mut self, file: &str, start: usize, end: usize) -> &mut Self {
        self.ranges.push((normalize(file), start, end));
        self
    }

    /// Explains every occurrence on 1-based `line` of `file` (a graph edge's line).
    pub(crate) fn line(&mut self, file: &str, line: u32) -> &mut Self {
        self.lines.push((normalize(file), line));
        self
    }

    /// Whether the occurrence is one of the sites this set accounts for.
    pub(crate) fn covers(&self, found: &RepoOccurrence) -> bool {
        let file = found.file.as_str();
        let occurrence = &found.occurrence;
        self.ranges.iter().any(|(path, start, end)| {
            path == file && occurrence.start >= *start && occurrence.end <= *end
        }) || self
            .lines
            .iter()
            .any(|(path, line)| path == file && *line == occurrence.line)
    }
}

fn normalize(file: &str) -> String {
    file.replace('\\', "/")
}

/// Every occurrence of one name the operation's evidence does not explain.
#[derive(Debug, Default, Clone)]
pub(crate) struct NameNet {
    /// Code and interpolation occurrences nothing explained: possible uses the graph missed.
    pub unexplained: Vec<RepoOccurrence>,
    /// String and comment occurrences nothing explained: uncertain text.
    pub text: Vec<RepoOccurrence>,
    /// Indexed files the scan could not read.
    pub unreadable: Vec<String>,
}

impl NameNet {
    /// Scans every indexed file for `name` and keeps what `explained` does not cover.
    pub(crate) fn scan(state: &RepositoryState, name: &str, explained: &Explained) -> Self {
        let (found, unreadable) = repository_occurrences(state, name);
        let mut net = Self {
            unreadable,
            ..Self::default()
        };
        for occurrence in found {
            if explained.covers(&occurrence) {
                continue;
            }
            if occurrence.occurrence.context.is_code() {
                net.unexplained.push(occurrence);
            } else {
                net.text.push(occurrence);
            }
        }
        net
    }

    /// No unexplained code occurrence and no unread file: the graph's answer stands.
    pub(crate) fn code_is_clear(&self) -> bool {
        self.unexplained.is_empty() && self.unreadable.is_empty()
    }

    /// Nothing unexplained at all, text included: safe to *remove* the name.
    pub(crate) fn is_clear(&self) -> bool {
        self.code_is_clear() && self.text.is_empty()
    }

    /// The occurrences an operation must not claim past, for a refusal or a review list.
    pub(crate) fn report(&self) -> Value {
        json!({
            "unexplainedCode": listed(&self.unexplained),
            "unexplainedCodeCount": self.unexplained.len(),
            "uncertainText": listed(&self.text),
            "uncertainTextCount": self.text.len(),
            "unreadableFiles": self.unreadable,
            "truncated": self.unexplained.len() > REPORT_CAP || self.text.len() > REPORT_CAP,
        })
    }

    /// A one-line reason naming the first site, for a verdict's `reason`.
    pub(crate) fn summary(&self, name: &str) -> String {
        let first = self.unexplained.first().or_else(|| self.text.first());
        let mut parts = Vec::new();
        if !self.unexplained.is_empty() {
            parts.push(format!(
                "{} code occurrence(s) of `{name}` no graph edge explains",
                self.unexplained.len()
            ));
        }
        if !self.text.is_empty() {
            parts.push(format!("{} string/comment occurrence(s)", self.text.len()));
        }
        if !self.unreadable.is_empty() {
            parts.push(format!("{} unreadable file(s)", self.unreadable.len()));
        }
        let site = first.map_or_else(String::new, |found| {
            format!(
                " (first: {}:{} {})",
                found.file,
                found.occurrence.line,
                found.occurrence.context.as_str()
            )
        });
        format!("{}{site}", parts.join(", "))
    }
}

/// The identifier a graph label names: `Type::method()` and `Type.method` are `method`.
pub(crate) fn bare_name(label: &str) -> &str {
    let label = label.trim_end_matches("()");
    label
        .rsplit(['.', ':', '#', '/'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(label)
}

/// What calls a declaration without naming it in code: an entry point or a framework binding.
///
/// `main`, a `#[test]` or `#[no_mangle]` function, a `#[tokio::main]` entry, a Flask
/// `@app.route` handler, a pytest fixture, a Java `@Test`, a Python special method (`__str__`,
/// `__enter__`) — nothing in the repository calls them, and deleting them still breaks the
/// build, the test suite or the service. `leading` is the declaration's attached trivia
/// (`source[range.leading..range.start]`). Attributes that only tune compilation or lints
/// (`#[inline]`, `#[must_use]`, `#[allow(...)]`, `#[cfg(...)]`, `#[derive(...)]`,
/// `@staticmethod`, `@property`, `@Override`, `@Deprecated`) are not bindings. `#[cfg_attr(p,
/// a, b)]` binds when `a` or `b` does, and `#[unsafe(no_mangle)]` when `no_mangle` does, however
/// many lines the attribute spans. An annotation inside a comment binds nothing.
///
/// An override is not a binding but dispatch, which [`dispatch`] reports.
///
/// Any attribute or decorator outside the inert lists gives `Some`, including one this module
/// does not recognise; [`certain_binding`] tells the two apart.
pub(crate) fn binding(name: &str, leading: &str) -> Option<String> {
    classify_binding(name, leading).map(|found| match found {
        Binding::Certain(reason) | Binding::Unrecognised(reason) => reason,
    })
}

/// [`binding`], but only when something is known to call the declaration through it: `main`, a
/// special method, `#[test]`, `#[no_mangle]`, a route, a fixture, a Java `@Test`, a C# `[Fact]`.
///
/// An attribute or decorator this module does not recognise — `#[tracing::instrument]`, a
/// logging wrapper defined two lines above — gives `None` here and `Some` from [`binding`]: it
/// may register the declaration where no repository text names it, or only wrap it, and nothing
/// says which. Deleting such a declaration is unproven, not known to break.
pub(crate) fn certain_binding(name: &str, leading: &str) -> Option<String> {
    match classify_binding(name, leading)? {
        Binding::Certain(reason) => Some(reason),
        Binding::Unrecognised(_) => None,
    }
}

/// What a runtime calls by its name alone, by the declaring file's language: a C# `Main`, a Go
/// `init` or `TestXxx` in a `_test.go` file, a Windows `WinMain` or `DllMain`, a Python test
/// function in a `test_*.py` module or a `pytest_*` hook.
///
/// [`binding`] knows `main` in every language. These names are entry points only in their own
/// language — a JavaScript function called `Main` or `init` is an ordinary function — so they
/// need the path.
pub(crate) fn runtime_entry(path: &str, name: &str) -> Option<String> {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let python_test_module = stem.starts_with("test_") || stem.ends_with("_test");
    let reason = match extension(path) {
        "cs" | "vb" | "fs" if name == "Main" => "the program entry point the .NET runtime calls",
        "go" if name == "init" => "a package initialiser the Go runtime runs before `main`",
        "go" if stem.ends_with("_test") && go_test_function(name) => {
            "a test, benchmark, example or fuzz target `go test` finds by its name"
        }
        "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" if WINDOWS_ENTRIES.contains(&name) => {
            "an entry point the Windows loader calls"
        }
        "py" if name.starts_with("pytest_") => "a pytest hook the plugin manager calls by name",
        "py" if python_test_module && name.starts_with("test") => {
            "a test pytest or unittest collects by its name"
        }
        "py" if python_test_module && PYTHON_TEST_HOOKS.contains(&name) => {
            "a setup or teardown hook the test runner calls by its name"
        }
        _ => return None,
    };
    Some(format!("`{name}` is {reason}"))
}

/// Windows entry points besides `main`.
const WINDOWS_ENTRIES: [&str; 6] = [
    "WinMain",
    "wWinMain",
    "wmain",
    "DllMain",
    "_tmain",
    "_tWinMain",
];

/// Module- and class-level hooks pytest and unittest call in a test module.
const PYTHON_TEST_HOOKS: [&str; 10] = [
    "setup_module",
    "teardown_module",
    "setup_function",
    "teardown_function",
    "setup_method",
    "teardown_method",
    "setup_class",
    "teardown_class",
    "setUpModule",
    "tearDownModule",
];

/// `TestXxx`, `BenchmarkXxx`, `ExampleXxx`, `FuzzXxx`: the prefix, then nothing or a character
/// that is not a lower-case letter (`Testing` is not a test).
fn go_test_function(name: &str) -> bool {
    ["Test", "Benchmark", "Example", "Fuzz"]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| !rest.starts_with(|character: char| character.is_lowercase()))
        })
}

/// How an attribute, a decorator or a name ties a declaration to something that calls it.
enum Binding {
    /// Known to be called without being named.
    Certain(String),
    /// Not inert, but not recognised either.
    Unrecognised(String),
}

fn classify_binding(name: &str, leading: &str) -> Option<Binding> {
    if name == "main" || name == "__main__" {
        return Some(Binding::Certain(format!(
            "`{name}` is a program entry point"
        )));
    }
    if name.len() > 4 && name.starts_with("__") && name.ends_with("__") {
        return Some(Binding::Certain(format!(
            "`{name}` is a special method the runtime calls without naming it"
        )));
    }
    let mut unrecognised = None;
    let mut lines = leading.lines().map(str::trim);
    let mut in_comment = false;
    while let Some(line) = lines.next() {
        if in_comment {
            in_comment = !line.contains("*/");
            continue;
        }
        if let Some(comment) = line.strip_prefix("/*") {
            in_comment = !comment.contains("*/");
            continue;
        }
        let found = if let Some(attribute) = line.strip_prefix("#[") {
            let mut text = attribute.to_owned();
            let mut end = attribute_end(&text);
            while end.is_none() {
                let Some(next) = lines.next() else {
                    break;
                };
                text.push('\n');
                text.push_str(next);
                end = attribute_end(&text);
            }
            rust_attribute(&text[..end.unwrap_or(text.len())])
        } else if let Some(decorator) = line.strip_prefix('@') {
            decorator_binding(decorator)
        } else if let Some(attribute) = line.strip_prefix('[').filter(|_| !line.starts_with("[[")) {
            csharp_attribute(attribute)
        } else {
            None
        };
        match found {
            Some(Binding::Certain(reason)) => return Some(Binding::Certain(reason)),
            Some(other) => unrecognised = unrecognised.or(Some(other)),
            None => {}
        }
    }
    unrecognised
}

fn unrecognised(what: &str) -> Binding {
    Binding::Unrecognised(format!(
        "it carries {what}, which this tool does not recognise: it may register the declaration \
         where no repository text names it, or only wrap it"
    ))
}

/// A Rust attribute's binding, given the text inside `#[...]`.
fn rust_attribute(content: &str) -> Option<Binding> {
    let mut paths = Vec::new();
    rust_paths(content, &mut paths);
    let certain = paths.iter().find(|path| {
        let tail = path.rsplit("::").next().unwrap_or_default();
        RUST_CERTAIN.contains(&tail)
    });
    match (certain, paths.first()) {
        (Some(path), _) => Some(Binding::Certain(format!(
            "bound by the attribute `#[{path}]`"
        ))),
        (None, Some(path)) => Some(unrecognised(&format!("the attribute `#[{path}]`"))),
        (None, None) => None,
    }
}

/// A decorator or annotation's binding, given the text after `@`.
fn decorator_binding(decorator: &str) -> Option<Binding> {
    let path = decorator.split(['(', ' ']).next().unwrap_or_default();
    let head = path.split('.').next().unwrap_or_default();
    let tail = path.rsplit('.').next().unwrap_or_default();
    if path.is_empty() || DECORATOR_INERT.contains(&head) || DECORATOR_INERT.contains(&tail) {
        return None;
    }
    Some(if head == "pytest" || DECORATOR_CERTAIN.contains(&tail) {
        Binding::Certain(format!("bound by the decorator `@{path}`"))
    } else {
        unrecognised(&format!("the decorator `@{path}`"))
    })
}

/// A C# attribute's binding — `[Fact]`, `[TestMethod]`, `[HttpGet("x")]` — given the text after
/// `[`.
fn csharp_attribute(attribute: &str) -> Option<Binding> {
    let path = attribute
        .split(['(', ']', ',', ' '])
        .next()
        .unwrap_or_default();
    let path = path.strip_suffix("Attribute").unwrap_or(path);
    let named = path.starts_with(char::is_alphabetic)
        && path
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '_' | '.'));
    if !named || CSHARP_INERT.contains(&path) {
        return None;
    }
    let tail = path.rsplit('.').next().unwrap_or_default();
    Some(if CSHARP_CERTAIN.contains(&tail) {
        Binding::Certain(format!("bound by the attribute `[{path}]`"))
    } else {
        unrecognised(&format!("the attribute `[{path}]`"))
    })
}

/// The byte where a Rust attribute's `#[` is closed, given the text after `#[`.
fn attribute_end(text: &str) -> Option<usize> {
    let mut depth = 1_u32;
    let mut quoted = false;
    let mut escaped = false;
    for (index, character) in text.char_indices() {
        if quoted {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match character {
            '"' => quoted = true,
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (character == ']').then_some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Every attribute path in `content` (the text inside `#[...]`) that is not inert, looking
/// through `cfg_attr(p, a, b)` and `unsafe(...)`.
fn rust_paths(content: &str, paths: &mut Vec<String>) {
    let content = content.trim();
    let split = content
        .find(|character: char| matches!(character, '(' | '=' | '[') || character.is_whitespace())
        .unwrap_or(content.len());
    let path = &content[..split];
    let head = path.split("::").next().unwrap_or_default();
    if matches!(head, "cfg_attr" | "unsafe") {
        let Some(arguments) = parenthesized(&content[split..]) else {
            // An attribute this cannot read is not proven inert.
            paths.push(path.to_owned());
            return;
        };
        let skip = usize::from(head == "cfg_attr");
        for part in top_level_parts(arguments).into_iter().skip(skip) {
            rust_paths(part, paths);
        }
        return;
    }
    if !path.is_empty() && !RUST_INERT.contains(&head) {
        paths.push(path.to_owned());
    }
}

/// The text inside the parentheses `text` opens with, or `None` when they do not close.
fn parenthesized(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let inner = text.strip_prefix('(')?;
    let mut depth = 1_u32;
    let mut quoted = false;
    let mut escaped = false;
    for (index, character) in inner.char_indices() {
        if quoted {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match character {
            '"' => quoted = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&inner[..index]);
                }
            }
            _ => {}
        }
    }
    None
}

/// `text` split at the commas outside every bracket and string, each part trimmed.
fn top_level_parts(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_u32;
    let mut quoted = false;
    let mut escaped = false;
    let mut from = 0_usize;
    for (index, character) in text.char_indices() {
        if quoted {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match character {
            '"' => quoted = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(text[from..index].trim());
                from = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[from..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

/// Rust attributes that tune compilation or lints and bind nothing.
const RUST_INERT: [&str; 20] = [
    "path",
    "serde",
    "default",
    "inline",
    "must_use",
    "allow",
    "warn",
    "deny",
    "expect",
    "forbid",
    "doc",
    "cfg",
    "track_caller",
    "cold",
    "derive",
    "repr",
    "deprecated",
    "non_exhaustive",
    "rustfmt",
    "clippy",
];

/// Decorators and annotations that change how a function is called, not whether it is.
const DECORATOR_INERT: [&str; 24] = [
    "staticmethod",
    "classmethod",
    "property",
    "abstractmethod",
    "functools",
    "cache",
    "cached_property",
    "lru_cache",
    "wraps",
    "overload",
    "override",
    "typing",
    "Override",
    "dataclass",
    "contextmanager",
    "asynccontextmanager",
    "contextlib",
    "final",
    "Deprecated",
    "deprecated",
    "SuppressWarnings",
    "SafeVarargs",
    "Nullable",
    "NonNull",
];

/// C# attributes that annotate a member without registering it anywhere.
const CSHARP_INERT: [&str; 8] = [
    "Obsolete",
    "MethodImpl",
    "DebuggerStepThrough",
    "DebuggerHidden",
    "DebuggerNonUserCode",
    "Pure",
    "SuppressMessage",
    "ExcludeFromCodeCoverage",
];

/// Last segments of Rust attributes that make a harness, the linker or a framework call the
/// item: tests and benches, async-runtime entries, exported symbols, proc macros, routes.
const RUST_CERTAIN: [&str; 30] = [
    "test",
    "bench",
    "main",
    "rstest",
    "fixture",
    "test_case",
    "quickcheck",
    "proptest",
    "no_mangle",
    "export_name",
    "link_section",
    "used",
    "proc_macro",
    "proc_macro_derive",
    "proc_macro_attribute",
    "panic_handler",
    "global_allocator",
    "alloc_error_handler",
    "wasm_bindgen",
    "ctor",
    "dtor",
    "pyfunction",
    "pymethods",
    "napi",
    "get",
    "post",
    "put",
    "delete",
    "patch",
    "route",
];

/// Last segments of decorators and annotations that register the declaration with a test
/// runner, a router, a scheduler, a dependency-injection container or an event source.
const DECORATOR_CERTAIN: [&str; 63] = [
    // Python: routes, CLIs, tasks, signals, registries, fixtures.
    "route",
    "get",
    "post",
    "put",
    "delete",
    "patch",
    "head",
    "options",
    "websocket",
    "api_view",
    "command",
    "group",
    "task",
    "shared_task",
    "receiver",
    "register",
    "fixture",
    "hookimpl",
    "listens_for",
    "on_event",
    "on",
    "event",
    "callback",
    "handler",
    "subscribe",
    // Java and Kotlin: tests, lifecycle, Spring.
    "Test",
    "ParameterizedTest",
    "RepeatedTest",
    "TestFactory",
    "TestTemplate",
    "BeforeEach",
    "AfterEach",
    "BeforeAll",
    "AfterAll",
    "Before",
    "After",
    "BeforeClass",
    "AfterClass",
    "Bean",
    "GetMapping",
    "PostMapping",
    "PutMapping",
    "DeleteMapping",
    "PatchMapping",
    "RequestMapping",
    "EventListener",
    "Scheduled",
    "PostConstruct",
    "PreDestroy",
    "KafkaListener",
    "Subscribe",
    // TypeScript: Angular and NestJS.
    "HostListener",
    "Input",
    "Output",
    "Get",
    "Post",
    "Put",
    "Delete",
    "Patch",
    "Cron",
    "OnEvent",
    "MessagePattern",
    // Swift.
    "main",
];

/// C# attributes that make a test runner, a router or the runtime call the member.
const CSHARP_CERTAIN: [&str; 28] = [
    "Fact",
    "Theory",
    "Test",
    "TestCase",
    "TestCaseSource",
    "TestMethod",
    "DataTestMethod",
    "SetUp",
    "TearDown",
    "OneTimeSetUp",
    "OneTimeTearDown",
    "TestInitialize",
    "TestCleanup",
    "ClassInitialize",
    "ClassCleanup",
    "AssemblyInitialize",
    "HttpGet",
    "HttpPost",
    "HttpPut",
    "HttpDelete",
    "HttpPatch",
    "Route",
    "UnmanagedCallersOnly",
    "ModuleInitializer",
    "Benchmark",
    "GlobalSetup",
    "FunctionName",
    "JSInvokable",
];

/// How a declaration is reached by dispatch rather than by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dispatch {
    /// It implements or overrides a supertype member: deleting it breaks the build or changes
    /// which code runs. A method of a Rust `impl Trait for Type`, or one marked `override` /
    /// `@Override` / `@override`.
    Certain(String),
    /// It is a member of a type that declares a supertype (`extends`, `implements`, Python base
    /// classes, `class A : B`). A base class or a framework may call it by dispatch; nothing in
    /// the repository can say whether one does.
    Possible(String),
}

/// Whether the declaration at `range` is reached by dispatch, judged over its own source.
///
/// Neither the graph nor the name net can see this use: `impl Display for X { fn fmt }` is
/// called by `format!`, a `@Override` by the supertype's callers, a React `render()` by the
/// framework — and the method's name may occur nowhere else in the repository.
pub(crate) fn dispatch(
    path: &str,
    source: &str,
    name: &str,
    range: &crate::declaration::DeclarationRange,
) -> Option<Dispatch> {
    if range.end > source.len() || range.leading > range.start || range.start > range.end {
        return None;
    }
    let code = crate::lexical::code_only(path, source);
    if let Some(marker) = override_marker(path, &code, name, range) {
        return Some(Dispatch::Certain(format!(
            "marked `{marker}`: the supertype's callers reach it by dispatch, never by its name"
        )));
    }
    let python = matches!(extension(path), "py" | "pyi");
    let header = if python {
        python_enclosing_header(&code, range.start)
    } else {
        braced_enclosing_header(&code, range.leading)
    }?;
    if extension(path) == "rs" {
        return rust_trait_impl(&header).map(|(trait_name, type_name)| {
            Dispatch::Certain(format!(
                "implements `{trait_name}` for `{type_name}`: trait dispatch calls it without \
                 naming it"
            ))
        });
    }
    if python && name.starts_with("__") && !name.ends_with("__") {
        // A name-mangled `__private` member is `_Class__private` to every other class: a base
        // class cannot reach it by dispatch.
        return None;
    }
    let supertype = if python {
        python_bases(&header)
    } else {
        declared_supertype(&header)
    }?;
    Some(Dispatch::Possible(format!(
        "a member of `{supertype}`: a base class or framework may call it by dispatch, which \
         no repository text shows"
    )))
}

fn extension(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |(_, extension)| extension)
}

/// `override`, `@Override` or `@override` among the declaration's annotations and modifiers,
/// or after a C++ parameter list.
fn override_marker(
    path: &str,
    code: &str,
    name: &str,
    range: &crate::declaration::DeclarationRange,
) -> Option<&'static str> {
    let declaration = &code[range.start..range.end];
    let name_at = word_at(declaration, name).map_or(range.start, |offset| range.start + offset);
    let before = &code[range.leading..name_at];
    for marker in ["@Override", "@override", "override"] {
        let bare = marker.trim_start_matches('@');
        if word_at(before, bare)
            .is_some_and(|offset| !marker.starts_with('@') || before[..offset].ends_with('@'))
        {
            return Some(marker);
        }
    }
    let cpp = matches!(
        extension(path),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "h"
    );
    let signature_end = declaration.find(['{', ';']).unwrap_or(declaration.len());
    (cpp && word_at(&declaration[..signature_end], "override").is_some()).then_some("override")
}

/// The offset of the first whole-word `word` in `text`.
fn word_at(text: &str, word: &str) -> Option<usize> {
    let identifier = |character: char| character.is_alphanumeric() || character == '_';
    let mut from = 0_usize;
    while let Some(found) = text[from..].find(word) {
        let start = from + found;
        let end = start + word.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if !before.is_some_and(identifier) && !after.is_some_and(identifier) {
            return Some(start);
        }
        from = start + word.len().max(1);
    }
    None
}

/// The header of the innermost `{` block enclosing `at`: `impl Display for X`, `class A
/// extends B`. Comments and strings are already blanked in `code`.
fn braced_enclosing_header(code: &str, at: usize) -> Option<String> {
    let mut depth = 0_u32;
    for (index, character) in code[..at].char_indices().rev() {
        match character {
            '}' => depth += 1,
            '{' if depth == 0 => {
                let begin = code[..index]
                    .rfind([';', '{', '}'])
                    .map_or(0, |boundary| boundary + 1);
                return Some(code[begin..index].trim().to_owned());
            }
            '{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The `class` (or `def`) line a Python declaration at `at` is indented under.
fn python_enclosing_header(code: &str, at: usize) -> Option<String> {
    let line_start = code[..at].rfind('\n').map_or(0, |index| index + 1);
    let indent = |line: &str| line.len() - line.trim_start().len();
    let own = indent(&code[line_start..at]);
    if own == 0 {
        return None;
    }
    let above = &code[..line_start];
    let mut lines = above.lines().rev().filter(|line| !line.trim().is_empty());
    let last = lines.find(|line| indent(line) < own)?;
    // `class A(\n    Base,\n):` — walk up to the line that opened the bracket.
    let balance = |line: &str| {
        let count = |set: &[char]| i64::try_from(line.matches(set).count()).unwrap_or(0);
        count(&[')', ']']) - count(&['(', '['])
    };
    let mut open = balance(last);
    let mut header = vec![last.trim()];
    while open > 0 {
        let line = lines.next()?;
        open += balance(line);
        header.push(line.trim());
    }
    header.reverse();
    Some(header.join(" "))
}

/// `(trait, type)` when `header` is a Rust `impl Trait for Type` block.
///
/// The header must start with `impl` (after attributes and `unsafe`), so a nested function
/// returning `impl for<'a> Fn(&'a str)` is not mistaken for one, and `for` counts only outside
/// the impl's generics and before its `where` clause, so `for<'a>` bounds do not either.
fn rust_trait_impl(header: &str) -> Option<(String, String)> {
    let mut rest = header.trim_start();
    while let Some(attribute) = rest.strip_prefix("#[") {
        let end = attribute_end(attribute)?;
        rest = attribute[end + 1..].trim_start();
    }
    if let Some(after) = rest.strip_prefix("unsafe") {
        rest = after.trim_start();
    }
    let rest = rest.strip_prefix("impl")?;
    if !rest.starts_with(|character: char| character == '<' || character.is_whitespace()) {
        return None;
    }
    let rest = rest.trim_start();
    let rest = if rest.starts_with('<') {
        after_angles(rest)?
    } else {
        rest
    };
    let rest = word_at(rest, "where").map_or(rest, |at| &rest[..at]);
    let mut from = 0_usize;
    while let Some(offset) = word_at(&rest[from..], "for") {
        let at = from + offset;
        if angle_depth(&rest[..at]) == 0 {
            let trait_name = rest[..at].trim();
            let type_name = rest[at + "for".len()..].trim();
            return (!trait_name.is_empty() && !type_name.is_empty())
                .then(|| (trait_name.to_owned(), type_name.to_owned()));
        }
        from = at + "for".len();
    }
    None
}

/// How many `<` are open at the end of `text`; `->` is an arrow, not a close.
fn angle_depth(text: &str) -> i64 {
    let mut depth = 0_i64;
    let mut previous = '\0';
    for character in text.chars() {
        match character {
            '<' => depth += 1,
            '>' if previous != '-' => depth -= 1,
            _ => {}
        }
        previous = character;
    }
    depth
}

/// `text` after the `<...>` it opens with.
fn after_angles(text: &str) -> Option<&str> {
    let mut depth = 0_i64;
    let mut previous = '\0';
    for (index, character) in text.char_indices() {
        match character {
            '<' => depth += 1,
            '>' if previous != '-' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[index + 1..]);
                }
            }
            _ => {}
        }
        previous = character;
    }
    None
}

/// The type header itself when a brace-language type declares a supertype.
///
/// A generic parameter list is not a supertype: `class Box<T extends object>` and Kotlin's
/// `class Box<T : Any>` constrain `T` and extend nothing, so `<...>` is set aside first.
fn declared_supertype(header: &str) -> Option<String> {
    let header = header.split_whitespace().collect::<Vec<_>>().join(" ");
    let outer = without_generics(&header);
    let typed = ["class", "struct", "interface", "object", "record", "enum"]
        .iter()
        .any(|word| word_at(&outer, word).is_some());
    if !typed {
        return None;
    }
    let inherits = word_at(&outer, "extends").is_some()
        || word_at(&outer, "implements").is_some()
        || outer.char_indices().any(|(index, character)| {
            character == ':'
                && !outer[..index].ends_with(':')
                && !outer[index + 1..].starts_with(':')
        });
    inherits.then_some(header)
}

/// `text` without its `<...>` groups, nested ones included; `->` and `=>` are arrows, not closes.
fn without_generics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0_u32;
    let mut previous = '\0';
    for character in text.chars() {
        match character {
            '<' => depth += 1,
            '>' if depth > 0 && !matches!(previous, '-' | '=') => depth -= 1,
            _ if depth == 0 => out.push(character),
            _ => {}
        }
        previous = character;
    }
    out
}

/// The class header when a Python class lists a base other than `object`.
fn python_bases(header: &str) -> Option<String> {
    let rest = header.strip_prefix("class ")?;
    let bases =
        parenthesized(rest.trim_start_matches(|character: char| {
            character.is_alphanumeric() || character == '_'
        }))?;
    let real = top_level_parts(bases)
        .into_iter()
        .any(|base| base != "object" && !base.starts_with("metaclass"));
    real.then(|| header.trim_end_matches(':').to_owned())
}

fn listed(found: &[RepoOccurrence]) -> Value {
    Value::Array(
        found
            .iter()
            .take(REPORT_CAP)
            .map(|found| {
                json!({
                    "file": found.file,
                    "line": found.occurrence.line,
                    "context": found.occurrence.context.as_str(),
                })
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------------------------
// Labels from evidence
// ---------------------------------------------------------------------------------------------

/// What placed one planned edit, as the plan's `provenance` field names it.
///
/// No language server runs in this crate, so `EXACT_LSP` is never one of them: an edit names
/// only the evidence that actually placed it. Ordered weakest first, so the stronger of two
/// proofs of one site is the `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Provenance {
    /// Only a text match places it: the name or the pattern is spelled there. A graph edge that
    /// matched the name without binding it — "through an import of the defining module", or an
    /// edge with no position of its own — is this too.
    LexicalExact,
    /// A parser places it: a declaration, an import or re-export statement, or a path or scope
    /// this crate reads from the syntax.
    Extracted,
    /// A graph edge whose resolver bound this very reference to the symbol: through the
    /// referencing file's own scope, an exact imported-name binding, or the implementing type.
    Resolved,
}

/// Edge details that mean the graph's resolver bound a *bare* reference to its target. Any other
/// detail — "resolved through an import of the defining module", or none — is a name match: the
/// file imports the module and the word is spelled the same, which is how `join` from
/// `node:path` was once taken for a project function.
///
/// They hold for a bare name only. On a member (`x.name`) the Python resolver looks the last
/// segment up by name in the same scopes, so `self.handle.close()` "resolves in the referencing
/// file's own scope" to the one `close` the file declares, whatever `self.handle` is.
const RESOLVING_EDGE_DETAILS: [&str; 2] = [
    "resolved in the referencing file's own scope",
    "resolved through an exact imported-name binding",
];

/// The detail weavatrix-rust gives a Rust `self.name(...)` call: the one method of that name the
/// file declares, whatever `impl` the call sits in. It binds only once the call is shown to sit
/// in a method of the type that owns the target (see [`Provenance::of_member_edge`]).
pub(crate) const SELF_METHOD_DETAIL: &str = "resolved as a method on the implementing type";

impl Provenance {
    /// The plan's spelling: `RESOLVED`, `EXTRACTED` or `LEXICAL_EXACT`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::LexicalExact => "LEXICAL_EXACT",
            Self::Extracted => "EXTRACTED",
            Self::Resolved => "RESOLVED",
        }
    }

    /// Whether a graph edge or a parser backs the site, which `COMPLETE` requires of every one.
    pub(crate) const fn is_backed(self) -> bool {
        !matches!(self, Self::LexicalExact)
    }

    /// What a graph edge with this `detail` proves about the *bare* name it points at:
    /// `RESOLVED` only when the resolver bound the name; otherwise the edge is a name match. A
    /// member site is judged by [`Self::of_member_edge`].
    pub(crate) fn of_edge(detail: Option<&str>) -> Self {
        if detail.is_some_and(|detail| RESOLVING_EDGE_DETAILS.contains(&detail)) {
            Self::Resolved
        } else {
            Self::LexicalExact
        }
    }

    /// What a graph edge with this `detail` proves about a *member* site (`receiver.name`).
    ///
    /// No resolver here binds a member by its receiver's type, so the edge alone is a name
    /// match. `owner_proven` is the syntax's own proof — `self.name` / `this.name` / `cls.name`
    /// inside a method of the type that owns the target — which makes the site `EXTRACTED`, and
    /// a Rust self-method edge on such a site `RESOLVED`.
    pub(crate) fn of_member_edge(detail: Option<&str>, owner_proven: bool) -> Self {
        match (owner_proven, detail) {
            (true, Some(SELF_METHOD_DETAIL)) => Self::Resolved,
            (true, _) => Self::Extracted,
            (false, _) => Self::LexicalExact,
        }
    }
}

/// A plan's `completeness`, decided from its evidence and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Completeness {
    Complete,
    Partial,
}

impl Completeness {
    /// `COMPLETE` only when no planned site rests on a text match alone (`unbacked` is 0) and
    /// nothing is left open (`open` is 0): no unexplained code or interpolation occurrence, no
    /// unread file, no site the plan hands back for review. Anything else is `PARTIAL`, and the
    /// caller lists each of those sites in `uncertainReferences`.
    pub(crate) const fn from_evidence(unbacked: usize, open: usize) -> Self {
        if unbacked == 0 && open == 0 {
            Self::Complete
        } else {
            Self::Partial
        }
    }

    /// The contract's spelling: `COMPLETE` or `PARTIAL`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "COMPLETE",
            Self::Partial => "PARTIAL",
        }
    }

    pub(crate) const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    /// Two plans merged into one: complete only when both are.
    #[must_use]
    pub(crate) const fn and(self, other: Self) -> Self {
        if self.is_complete() && other.is_complete() {
            Self::Complete
        } else {
            Self::Partial
        }
    }
}

impl NameNet {
    /// How many sites this net leaves open: unexplained code or interpolation occurrences and
    /// unread files. String and comment text is reported, not counted.
    pub(crate) fn open_count(&self) -> usize {
        self.unexplained.len() + self.unreadable.len()
    }

    /// Every open site as an `uncertainReferences` entry: an occurrence by file, line, context
    /// and reason, an unread file by file and reason. Uncapped; the caller decides how many to
    /// list.
    pub(crate) fn open_references(&self, name: &str) -> Vec<Value> {
        let mut entries = self
            .unexplained
            .iter()
            .map(|found| {
                if is_doc_test(found) {
                    return doc_test_reference(found, name);
                }
                json!({
                    "file": found.file,
                    "line": found.occurrence.line,
                    "context": found.occurrence.context.as_str(),
                    "kind": "UNPROVEN_OCCURRENCE",
                    "reason": format!(
                        "code here names `{name}` and no graph edge or parsed reference the plan \
                         accounts for explains it"
                    ),
                })
            })
            .collect::<Vec<_>>();
        entries.extend(self.unreadable.iter().map(|file| {
            json!({
                "file": file,
                "kind": "UNREADABLE_FILE",
                "reason": "the file could not be read, so its references were not checked",
            })
        }));
        entries
    }

    /// Moves every Rust doc-test occurrence out of `text` into `unexplained`.
    ///
    /// A fenced code block in a `///` or `//!` comment is a doc test: `cargo test --doc` compiles
    /// and runs it, so a call in it is a use however much it looks like comment text. A rewrite
    /// that leaves it behind passes `cargo check` and fails the doc tests. The occurrence keeps
    /// its comment (or doc-string) context, which is how [`is_doc_test`] tells it apart
    /// afterwards. Blocks rustdoc does not compile (`text`, `ignore`, another language) and
    /// `compile_fail` blocks, which pass whatever the name, stay text.
    pub(crate) fn promote_doc_tests(&mut self, state: &RepositoryState) {
        let mut ranges: std::collections::BTreeMap<String, Vec<(usize, usize)>> =
            std::collections::BTreeMap::new();
        let mut kept = Vec::with_capacity(self.text.len());
        for found in std::mem::take(&mut self.text) {
            let rust = std::path::Path::new(&found.file)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"));
            if found.occurrence.context.is_code() || !rust {
                kept.push(found);
                continue;
            }
            let blocks = ranges.entry(found.file.clone()).or_insert_with(|| {
                crate::evidence::read_source(state.root(), &found.file)
                    .map(|source| rust_doc_tests(&source))
                    .unwrap_or_default()
            });
            let start = found.occurrence.start;
            if blocks
                .iter()
                .any(|(from, to)| (*from..*to).contains(&start))
            {
                self.unexplained.push(found);
            } else {
                kept.push(found);
            }
        }
        self.text = kept;
    }
}

/// Whether an unexplained occurrence is a Rust doc test that [`NameNet::promote_doc_tests`]
/// moved there: the only way a comment occurrence becomes unexplained code. (A rename also holds
/// a path in an attribute's string as code, which is no doc test.)
pub(crate) fn is_doc_test(found: &RepoOccurrence) -> bool {
    found.occurrence.context == crate::lexical::Context::Comment
}

/// The `uncertainReferences` entry of a doc-test occurrence.
pub(crate) fn doc_test_reference(found: &RepoOccurrence, name: &str) -> Value {
    json!({
        "file": found.file,
        "line": found.occurrence.line,
        "context": "DOC_TEST",
        "kind": "DOC_TEST",
        "reason": format!(
            "a Rust doc test names `{name}`; `cargo test --doc` compiles it, and this plan does \
             not edit it"
        ),
    })
}

/// Byte ranges of the compiled code blocks in a Rust file's line doc comments (`///`, `//!`).
/// `bulk_replace` reads the same blocks, line by line, through [`super::doc_tests`].
pub(crate) fn rust_doc_tests(source: &str) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, bool, &str)> = None;
    let mut offset = 0_usize;
    for line in source.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        let content = ["///", "//!"].iter().find_map(|marker| {
            trimmed
                .strip_prefix(marker)
                .filter(|rest| !rest.starts_with('/'))
        });
        let Some(content) = content else {
            // A doc comment ends where its lines end; an unclosed fence closes with it.
            if let Some((from, compiled, _)) = open.take()
                && compiled
            {
                blocks.push((from, start));
            }
            continue;
        };
        let content = content.trim();
        match open {
            Some((from, compiled, fence)) if content.starts_with(fence) => {
                if compiled {
                    blocks.push((from, start));
                }
                open = None;
            }
            Some(_) => {}
            None => {
                let fence = ["```", "~~~"]
                    .into_iter()
                    .find(|fence| content.starts_with(fence));
                if let Some(fence) = fence {
                    let info = content.trim_start_matches(fence.chars().next().unwrap_or('`'));
                    open = Some((offset, compiled_block(info), fence));
                }
            }
        }
    }
    if let Some((from, true, _)) = open {
        blocks.push((from, source.len()));
    }
    blocks
}

/// Whether rustdoc compiles a code block with this info string: no language or `rust`, and none
/// of `ignore`, `text` or `compile_fail` (a block that must fail to compile passes whatever the
/// name). Attributes such as `no_run`, `should_panic` or `edition2021` still compile it.
pub(crate) fn compiled_block(info: &str) -> bool {
    info.split(|character: char| character == ',' || character.is_whitespace())
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .all(|word| {
            matches!(
                word,
                "rust" | "no_run" | "should_panic" | "test_harness" | "standalone_crate"
            ) || word.starts_with("edition")
                || word.starts_with('{')
        })
}

// ---------------------------------------------------------------------------------------------
// OpenPoints from evidence
// ---------------------------------------------------------------------------------------------

/// The syntax gate checked only literals, delimiters and (for Python) block structure: code a
/// compiler or interpreter rejects can pass it.
pub(crate) const SYNTAX_CHECK_LEXICAL_ONLY: &str = "SYNTAX_CHECK_LEXICAL_ONLY";
/// No syntax check exists for the edited file's language.
pub(crate) const SYNTAX_CHECK_NOT_PERFORMED: &str = "SYNTAX_CHECK_NOT_PERFORMED";
/// The edited file does not pass the syntax gate (it may not have passed it before the edit).
pub(crate) const SYNTAX_CHECK_FAILED: &str = "SYNTAX_CHECK_FAILED";
/// Code that calls a method now runs in another module, whose trait imports were matched with
/// its own by name only.
pub(crate) const TRAIT_IMPORTS_MATCHED_BY_NAME: &str = "TRAIT_IMPORTS_MATCHED_BY_NAME";

/// The `uncertainReferences` entry of a [`TRAIT_IMPORTS_MATCHED_BY_NAME`] point: code in `file`
/// (at `line`, when there is one to name) that calls a method and now runs as `runs_as` in
/// `runs_in`. A method call resolves through the traits in scope; the plan matched the traits
/// `runs_in` imports with this file's by their names, not by the items they resolve to.
pub(crate) fn trait_match_reference(
    file: &str,
    line: Option<u32>,
    runs_as: &str,
    runs_in: &str,
) -> Value {
    let mut entry = json!({
        "file": file,
        "kind": TRAIT_IMPORTS_MATCHED_BY_NAME,
        "reason": format!(
            "the code here calls a method and now runs as `{runs_as}` in {runs_in}, where the \
             call resolves through the traits {runs_in} imports; they were matched with this \
             file's by name, not by the items they resolve to, so build to confirm the same \
             trait method is called"
        ),
    });
    if let (Some(line), Some(object)) = (line, entry.as_object_mut()) {
        object.insert("line".to_owned(), json!(line));
    }
    entry
}

/// A plan's `OpenPoints`, decided from the evidence its operation gathered.
///
/// `COMPLETE` means every claim the plan makes is proven — the graph edges and parser ranges it
/// rests on, the name net it ran, a real parse of every file it edits (Rust, by `syn`) — and
/// nothing the plan leaves behind is unexplained. Each open point is recorded under the warning
/// code that names it, and any one of them makes the plan `PARTIAL`; the codes are the answer's
/// `warnings`, so a `PARTIAL` label always says why and a `COMPLETE` one carries none.
///
/// A candidate the operation leaves untouched with a stated reason — a kept copy, an import left
/// in place — is not an open point: applying the plan does not depend on it.
#[derive(Debug, Default, Clone)]
pub(crate) struct OpenPoints {
    open: Vec<String>,
}

impl OpenPoints {
    /// No open point yet.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Records an open point under its warning code, once.
    pub(crate) fn open(&mut self, warning: &str) -> &mut Self {
        if !self.open.iter().any(|known| known == warning) {
            self.open.push(warning.to_owned());
        }
        self
    }

    /// Records `warning` when `open` holds.
    pub(crate) fn open_if(&mut self, open: bool, warning: &str) -> &mut Self {
        if open {
            self.open(warning);
        }
        self
    }

    /// What the syntax gate proves about `edited`, the full text of a file the plan writes, read
    /// again rather than taken on trust: a `syn` parse proves it; the lexical gate is
    /// [`SYNTAX_CHECK_LEXICAL_ONLY`]; a language with no check is [`SYNTAX_CHECK_NOT_PERFORMED`];
    /// a file the gate refuses is [`SYNTAX_CHECK_FAILED`].
    pub(crate) fn syntax(&mut self, path: &str, edited: &str) -> &mut Self {
        use super::syntax_gate::{CheckKind, Syntax, check, check_kind};
        let warning = match (check_kind(path), check(path, edited)) {
            (CheckKind::Parsed, Syntax::Proven) => return self,
            (CheckKind::Lexical, Syntax::Proven) => SYNTAX_CHECK_LEXICAL_ONLY,
            (CheckKind::None, _) | (_, Syntax::Unchecked) => SYNTAX_CHECK_NOT_PERFORMED,
            (_, Syntax::Refused(_)) => SYNTAX_CHECK_FAILED,
        };
        self.open(warning)
    }

    /// `COMPLETE` with no open point, `PARTIAL` otherwise.
    pub(crate) fn label(&self) -> &'static str {
        if self.open.is_empty() {
            "COMPLETE"
        } else {
            "PARTIAL"
        }
    }

    /// The open points, in the order they were recorded: the answer's `warnings`.
    pub(crate) fn warnings(&self) -> Vec<String> {
        self.open.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{Explained, NameNet};
    use crate::test_support::{fixture_repository, remove_fixture_path};

    fn net_for(files: &[(&str, &str)], name: &str, explain: impl Fn(&mut Explained)) -> NameNet {
        let root = fixture_repository(&format!("name-net-{name}"), files);
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let mut explained = Explained::new();
        explain(&mut explained);
        let net = NameNet::scan(engine.state(), name, &explained);
        remove_fixture_path(&root);
        net
    }

    const MANIFEST: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );

    #[test]
    fn a_call_inside_a_macro_argument_is_an_unexplained_code_occurrence() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "fn span() -> u32 {\n    1\n}\n\npub fn run() -> String {\n    format!(\"{}\", span())\n}\n",
                ),
            ],
            "span",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert_eq!(net.unexplained.len(), 1, "{net:?}");
        assert_eq!(net.unexplained[0].occurrence.line, 6);
        assert!(!net.code_is_clear());
    }

    #[test]
    fn a_constant_captured_by_a_format_string_is_a_possible_use() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "const LIMIT: usize = 3;\n\npub fn say() -> String {\n    format!(\"max {LIMIT}\")\n}\n",
                ),
            ],
            "LIMIT",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert_eq!(net.unexplained.len(), 1, "{net:?}");
        assert!(net.unexplained[0].occurrence.context.is_code());
    }

    #[test]
    fn explained_ranges_and_lines_are_not_reported() {
        let source = "fn helper() {}\n\npub fn run() {\n    helper();\n}\n";
        let net = net_for(
            &[MANIFEST, ("src/lib.rs", "mod a;\n"), ("src/a.rs", source)],
            "helper",
            |explained| {
                explained.range("src/a.rs", 0, 14).line("src/a.rs", 4);
            },
        );
        assert!(net.is_clear(), "{net:?}");
    }

    #[test]
    fn bare_names_drop_the_owner_and_the_call_parentheses() {
        assert_eq!(super::bare_name("Source::code()"), "code");
        assert_eq!(super::bare_name("Widget.render"), "render");
        assert_eq!(super::bare_name("helper"), "helper");
    }

    #[test]
    fn entry_points_and_framework_bindings_are_named_and_lint_attributes_are_not() {
        assert!(super::binding("main", "").is_some());
        assert!(super::binding("t", "#[test]\n").is_some());
        assert!(super::binding("run", "#[tokio::main]\n").is_some());
        assert!(super::binding("h", "@app.route(\"/\")\n").is_some());
        assert!(super::binding("f", "/// Docs.\n#[inline]\n#[must_use]\n").is_none());
        assert!(super::binding("f", "#[allow(clippy::x)]\n#[cfg(test)]\n").is_none());
        assert!(super::binding("f", "@staticmethod\n").is_none());
        assert!(super::binding("f", "@functools.lru_cache(maxsize=1)\n").is_none());
    }

    #[test]
    fn cfg_attr_binds_only_when_an_attribute_it_applies_binds() {
        use super::binding;
        assert!(binding("f", "#[cfg_attr(test, derive(Debug))]\n").is_none());
        assert!(binding("f", "#[cfg_attr(docsrs, doc(cfg(feature = \"a,b\")))]\n").is_none());
        let bound = binding("f", "#[cfg_attr(not(test), no_mangle)]\n");
        assert!(
            bound
                .as_deref()
                .is_some_and(|reason| reason.contains("no_mangle")),
            "{bound:?}"
        );
        assert!(binding("f", "#[cfg_attr(feature = \"rt\", tokio::main)]\n").is_some());
        assert!(binding("f", "#[cfg_attr(test, test)]\n").is_some());
        let multi = "#[cfg_attr(\n    feature = \"rt\",\n    inline,\n    tokio::main\n)]\n";
        assert!(
            binding("f", multi).is_some(),
            "the binding is on a later line"
        );
        let inert = "#[cfg_attr(\n    test,\n    allow(dead_code)\n)]\n";
        assert!(binding("f", inert).is_none());
        let unsafe_attribute = binding("f", "#[unsafe(no_mangle)]\n");
        assert!(
            unsafe_attribute
                .as_deref()
                .is_some_and(|reason| reason.contains("no_mangle")),
            "{unsafe_attribute:?}"
        );
    }

    #[test]
    fn test_frameworks_bind_and_lint_annotations_do_not() {
        use super::binding;
        assert!(binding("case", "#[rstest]\n#[case(1)]\n").is_some());
        assert!(binding("value", "#[rstest::fixture]\n").is_some());
        assert!(binding("run", "#[tokio::test]\n").is_some());
        assert!(binding("db", "@pytest.fixture\n").is_some());
        assert!(binding("db", "@pytest.fixture(scope=\"module\")\n").is_some());
        assert!(binding("one", "@Test\n").is_some());
        assert!(binding("one", "@ParameterizedTest\n@ValueSource(ints = {1})\n").is_some());
        assert!(binding("one", "@Override\n").is_none());
        assert!(binding("one", "/** Docs. */\n@Override\n").is_none());
        assert!(binding("one", "@Deprecated\n@SuppressWarnings(\"unchecked\")\n").is_none());
    }

    #[test]
    fn annotations_inside_comments_bind_nothing() {
        use super::binding;
        assert!(binding("f", "/**\n@Test\n#[test]\n*/\n").is_none());
        assert!(binding("f", "/* #[test] */\n").is_none());
        assert!(binding("f", "// @app.route(\"/\")\n# @pytest.fixture\n").is_none());
        assert!(binding("f", "/// #[test]\n").is_none());
    }

    #[test]
    fn known_bindings_are_certain_and_unknown_attributes_only_unproven() {
        use super::{binding, certain_binding};
        for (name, leading) in [
            ("t", "#[test]\n"),
            ("run", "#[tokio::main]\n"),
            ("f", "#[cfg_attr(test, test)]\n"),
            ("f", "#[unsafe(no_mangle)]\n"),
            ("case", "#[rstest]\n#[case(1)]\n"),
            ("case", "#[case(1)]\n#[rstest]\n"),
            ("h", "@app.route(\"/\")\n"),
            ("h", "@router.get(\"/items\")\n"),
            ("db", "@pytest.fixture\n"),
            ("t", "@pytest.mark.parametrize(\"x\", [1])\n"),
            ("one", "@Test\n"),
            ("on", "@HostListener(\n"),
            ("t", "[Fact]\n"),
            ("t", "[TestMethod]\n"),
            ("main", ""),
            ("__str__", ""),
        ] {
            assert!(
                certain_binding(name, leading).is_some(),
                "{name} {leading:?} is a certain binding"
            );
        }
        for (name, leading) in [
            ("traced", "#[tracing::instrument]\n"),
            (
                "traced",
                "#[cfg_attr(feature = \"t\", tracing::instrument)]\n",
            ),
            ("f", "#[async_trait]\n#[inline]\n"),
            ("f", "@log_calls\n"),
            ("f", "@decorate(a=1, b=2)\n"),
            ("f", "@value.setter\n"),
            ("f", "[MyCustom]\n"),
        ] {
            assert_eq!(certain_binding(name, leading), None, "{name} {leading:?}");
            let reason = binding(name, leading);
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("does not recognise")),
                "{name} {leading:?}: {reason:?}"
            );
        }
        let mixed = "#[cfg_attr(feature = \"t\", tracing::instrument, test)]\n";
        assert!(
            certain_binding("f", mixed).is_some_and(|reason| reason.contains("#[test]")),
            "a certain binding later in a cfg_attr wins"
        );
        assert!(certain_binding("f", "#[inline]\n@staticmethod\n").is_none());
        assert!(binding("f", "#[inline]\n@staticmethod\n").is_none());
    }

    #[test]
    fn entry_point_names_are_judged_by_language() {
        use super::runtime_entry;
        for (path, name) in [
            ("Program.cs", "Main"),
            ("src/App.vb", "Main"),
            ("main.go", "init"),
            ("pkg/x_test.go", "TestParse"),
            ("pkg/x_test.go", "Test"),
            ("pkg/x_test.go", "BenchmarkParse"),
            ("pkg/x_test.go", "Example_parse"),
            ("pkg/x_test.go", "FuzzParse"),
            ("win/app.c", "WinMain"),
            ("win/dll.cpp", "DllMain"),
            ("tests/test_core.py", "test_parse"),
            ("tests/core_test.py", "testParse"),
            ("tests/test_core.py", "setup_module"),
            ("conftest.py", "pytest_configure"),
        ] {
            assert!(
                runtime_entry(path, name).is_some(),
                "{path} {name} is an entry point"
            );
        }
        for (path, name) in [
            ("src/app.js", "Main"),
            ("src/app.ts", "init"),
            ("Program.cs", "main_helper"),
            ("pkg/x.go", "TestParse"),
            ("pkg/x_test.go", "Testing"),
            ("pkg/x_test.go", "helper"),
            ("src/core.py", "test_parse"),
            ("tests/test_core.py", "helper"),
            ("src/lib.rs", "init"),
        ] {
            assert_eq!(runtime_entry(path, name), None, "{path} {name}");
        }
    }

    #[test]
    fn a_generic_constraint_is_not_a_supertype() {
        use super::declared_supertype;
        assert_eq!(
            declared_supertype("export class Box<T extends object>"),
            None
        );
        assert_eq!(declared_supertype("class Box<T : Any>"), None);
        assert_eq!(
            declared_supertype("class Map<K, V extends Array<K>>"),
            None,
            "nested generics"
        );
        assert!(declared_supertype("class Box<T extends object> extends Base<T>").is_some());
        assert!(declared_supertype("class A<T> implements I<T>").is_some());
        assert!(declared_supertype("class A : B<int>").is_some());
        assert!(declared_supertype("class Fn<T = () => void> extends Base").is_some());
        let found = dispatched(
            "src/box.ts",
            "export class Box<T extends object> {\n  private unusedHelper(): number {\n    return 1\n  }\n}\n",
            "unusedHelper",
            2,
        );
        assert_eq!(found, None);
    }

    #[test]
    fn a_python_name_mangled_member_cannot_be_reached_by_its_base() {
        let python = "class A(Base):\n    def __secret(self):\n        return 1\n\n    def _hook(self):\n        return 2\n";
        assert_eq!(dispatched("pkg/a.py", python, "__secret", 2), None);
        assert!(possible(
            dispatched("pkg/a.py", python, "_hook", 5).as_ref()
        ));
    }

    #[test]
    fn special_methods_are_called_by_the_runtime() {
        use super::binding;
        assert!(binding("__str__", "").is_some());
        assert!(binding("__init__", "").is_some());
        assert!(binding("__getattr__", "").is_some());
        assert!(binding("_private", "").is_none());
        assert!(binding("__", "").is_none());
    }

    fn dispatched(path: &str, source: &str, name: &str, line: u32) -> Option<super::Dispatch> {
        let range = crate::declaration::locate(source, path, name, line).expect("declaration");
        super::dispatch(path, source, name, &range)
    }

    fn certain(found: Option<&super::Dispatch>, part: &str) -> bool {
        matches!(found, Some(super::Dispatch::Certain(reason)) if reason.contains(part))
    }

    fn possible(found: Option<&super::Dispatch>) -> bool {
        matches!(found, Some(super::Dispatch::Possible(_)))
    }

    #[test]
    fn a_rust_trait_impl_method_is_reached_by_dispatch_and_an_inherent_one_is_not() {
        let rust = "struct X;\n\nimpl std::fmt::Display for X {\n    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n        write!(f, \"{{}}\")\n    }\n}\n\nimpl X {\n    fn helper(&self) {}\n}\n";
        let found = dispatched("src/lib.rs", rust, "fmt", 4);
        assert!(certain(found.as_ref(), "Display"), "{found:?}");
        assert_eq!(dispatched("src/lib.rs", rust, "helper", 10), None);
        let generic = "#[async_trait]\nunsafe impl<T: Clone> Iterator for Wrap<T>\nwhere\n    T: for<'a> Fn(&'a str),\n{\n    fn next(&mut self) -> Option<u32> {\n        None\n    }\n}\n";
        let found = dispatched("src/lib.rs", generic, "next", 6);
        assert!(certain(found.as_ref(), "Iterator"), "{found:?}");
        let bound = "impl<F: for<'a> Fn(&'a str)> Wrap<F> {\n    fn call(&self) {}\n}\n";
        assert_eq!(dispatched("src/lib.rs", bound, "call", 2), None);
        let nested = "fn outer() -> impl for<'a> Fn(&'a str) {\n    fn inner() {}\n    |_| {}\n}\n";
        assert_eq!(dispatched("src/lib.rs", nested, "inner", 2), None);
    }

    #[test]
    fn overrides_are_certain_and_members_of_subtypes_are_possible() {
        let java = "class A extends B {\n  @Override\n  public String toString() { return \"a\"; }\n\n  private void helper() {}\n}\n";
        let found = dispatched("src/A.java", java, "toString", 3);
        assert!(certain(found.as_ref(), "@Override"), "{found:?}");
        assert!(possible(
            dispatched("src/A.java", java, "helper", 5).as_ref()
        ));
        let plain = "class A {\n  // @Override\n  private void helper() {}\n}\n";
        assert_eq!(dispatched("src/A.java", plain, "helper", 3), None);
        let csharp = "class A : B {\n  public override string ToString() { return \"a\"; }\n}\n";
        let found = dispatched("src/A.cs", csharp, "ToString", 2);
        assert!(certain(found.as_ref(), "override"), "{found:?}");
        let view = "class View extends Component {\n  render() {\n    return 1\n  }\n}\n";
        assert!(possible(
            dispatched("src/view.ts", view, "render", 2).as_ref()
        ));
        let lone = "class View {\n  render() {\n    return 1\n  }\n}\n";
        assert_eq!(dispatched("src/view.ts", lone, "render", 2), None);
    }

    #[test]
    fn a_python_member_of_a_subclass_may_be_called_by_its_base() {
        let python = "class Case(TestCase):\n    def setUp(self):\n        pass\n\n\nclass Plain:\n    def helper(self):\n        pass\n\n\nclass Old(object):\n    def helper(self):\n        pass\n";
        assert!(possible(
            dispatched("t/test_a.py", python, "setUp", 2).as_ref()
        ));
        assert_eq!(dispatched("t/test_a.py", python, "helper", 7), None);
        assert_eq!(dispatched("t/test_a.py", python, "helper", 12), None);
        let multi = "class Case(\n    TestCase,\n):\n    def setUp(self):\n        pass\n";
        assert!(possible(
            dispatched("t/test_a.py", multi, "setUp", 4).as_ref()
        ));
        let marked = "class A(Base):\n    @override\n    def run(self):\n        pass\n";
        let found = dispatched("t/a.py", marked, "run", 3);
        assert!(certain(found.as_ref(), "@override"), "{found:?}");
        let module = "def helper():\n    pass\n";
        assert_eq!(dispatched("t/a.py", module, "helper", 1), None);
    }

    #[test]
    fn a_name_in_a_string_is_uncertain_text_not_code() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "fn normalize() {}\n\npub fn table() -> &'static str {\n    \"normalize\"\n}\n",
                ),
            ],
            "normalize",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert!(net.code_is_clear(), "{net:?}");
        assert!(!net.is_clear());
        assert_eq!(net.text.len(), 1);
        let summary = net.summary("normalize");
        assert!(summary.contains("string/comment"), "{summary}");
    }

    #[test]
    fn completeness_is_complete_only_with_every_site_backed_and_nothing_open() {
        use super::Completeness;
        assert_eq!(Completeness::from_evidence(0, 0), Completeness::Complete);
        assert_eq!(Completeness::from_evidence(1, 0), Completeness::Partial);
        assert_eq!(Completeness::from_evidence(0, 1), Completeness::Partial);
        assert_eq!(Completeness::Complete.as_str(), "COMPLETE");
        assert_eq!(Completeness::Partial.as_str(), "PARTIAL");
        assert_eq!(
            Completeness::Complete.and(Completeness::Partial),
            Completeness::Partial
        );
        assert!(
            Completeness::Complete
                .and(Completeness::Complete)
                .is_complete()
        );
    }

    #[test]
    fn only_a_binding_edge_is_resolved_and_a_name_match_is_lexical() {
        use super::Provenance;
        for detail in [
            "resolved in the referencing file's own scope",
            "resolved through an exact imported-name binding",
        ] {
            assert_eq!(Provenance::of_edge(Some(detail)), Provenance::Resolved);
            assert_eq!(
                Provenance::of_member_edge(Some(detail), false),
                Provenance::LexicalExact,
                "on a member the same detail is a name match"
            );
            assert_eq!(
                Provenance::of_member_edge(Some(detail), true),
                Provenance::Extracted
            );
        }
        assert_eq!(
            Provenance::of_member_edge(Some(super::SELF_METHOD_DETAIL), true),
            Provenance::Resolved
        );
        assert_eq!(
            Provenance::of_member_edge(Some(super::SELF_METHOD_DETAIL), false),
            Provenance::LexicalExact,
            "`self.m()` in another type's impl"
        );
        for detail in [
            Some("resolved through an import of the defining module"),
            Some(super::SELF_METHOD_DETAIL),
            Some("something new"),
            None,
        ] {
            assert_eq!(
                Provenance::of_edge(detail),
                Provenance::LexicalExact,
                "{detail:?}"
            );
        }
        assert!(Provenance::Resolved > Provenance::Extracted);
        assert!(Provenance::Extracted > Provenance::LexicalExact);
        assert!(!Provenance::LexicalExact.is_backed());
        assert!(Provenance::Extracted.is_backed());
        let labels = [
            Provenance::Resolved,
            Provenance::Extracted,
            Provenance::LexicalExact,
        ]
        .map(Provenance::as_str);
        assert_eq!(labels, ["RESOLVED", "EXTRACTED", "LEXICAL_EXACT"]);
    }

    #[test]
    fn only_compiled_doc_comment_blocks_are_doc_tests() {
        let source = "/// Doubles.\n///\n/// ```\n/// assert_eq!(f(1), 2);\n/// ```\n///\n/// ```text\n/// f(1)\n/// ```\n//! ```no_run,edition2021\n//! f(2);\n//! ```\n/// ```compile_fail\n/// f();\n/// ```\n//// ```\n//// f(3)\n//// ```\npub fn f(x: u32) -> u32 {\n    x * 2\n}\n";
        let blocks = super::rust_doc_tests(source);
        let covered = |needle: &str| {
            let at = source.find(needle).expect("needle");
            blocks.iter().any(|(from, to)| (*from..*to).contains(&at))
        };
        assert!(covered("assert_eq!(f(1)"), "{blocks:?}");
        assert!(covered("f(2);"), "{blocks:?}");
        assert!(!covered("f(1)\n/// ```\n//!"), "a text block is prose");
        assert!(
            !covered("f();"),
            "a compile_fail block passes whatever the name"
        );
        assert!(!covered("f(3)"), "four slashes are an ordinary comment");
        assert!(!covered("x * 2"));
    }

    #[test]
    fn a_rust_doc_test_is_open_and_listed_as_one() {
        let root = fixture_repository(
            "name-net-doc-test",
            &[
                MANIFEST,
                ("src/lib.rs", "pub mod a;\n"),
                (
                    "src/a.rs",
                    "/// Says `span` in prose.\n///\n/// ```\n/// fixture::a::span();\n/// ```\npub fn span() {}\n",
                ),
            ],
        );
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let mut explained = Explained::new();
        explained.line("src/a.rs", 6);
        let mut net = NameNet::scan(engine.state(), "span", &explained);
        assert!(net.unexplained.is_empty(), "{net:?}");
        net.promote_doc_tests(engine.state());
        remove_fixture_path(&root);
        assert_eq!(net.unexplained.len(), 1, "{net:?}");
        assert_eq!(net.unexplained[0].occurrence.line, 4);
        assert_eq!(net.text.len(), 1, "the prose mention stays text: {net:?}");
        assert_eq!(net.open_count(), 1);
        let open = net.open_references("span");
        assert_eq!(
            open[0].get("kind").and_then(blazingly_json::Value::as_str),
            Some("DOC_TEST"),
            "{open:?}"
        );
    }

    #[test]
    fn every_open_site_of_a_net_names_file_line_context_and_reason() {
        let net = net_for(
            &[
                MANIFEST,
                ("src/lib.rs", "mod a;\n"),
                (
                    "src/a.rs",
                    "fn span() -> u32 {\n    1\n}\n\npub fn run() -> String {\n    format!(\"{}\", span())\n}\n",
                ),
            ],
            "span",
            |explained| {
                explained.line("src/a.rs", 1);
            },
        );
        assert_eq!(net.open_count(), 1);
        let open = net.open_references("span");
        assert_eq!(open.len(), 1, "{open:?}");
        let entry = &open[0];
        for field in ["file", "context", "reason"] {
            assert!(
                entry
                    .get(field)
                    .and_then(blazingly_json::Value::as_str)
                    .is_some_and(|text| !text.is_empty()),
                "{field}: {entry:?}"
            );
        }
        assert_eq!(
            entry.get("line").and_then(blazingly_json::Value::as_u64),
            Some(6)
        );
    }
}
