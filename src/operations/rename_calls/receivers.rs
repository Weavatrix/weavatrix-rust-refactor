//! Script members whose receiver is provably outside the repository.
//!
//! `x.name(..)` in JavaScript, TypeScript or Python names whatever `x` holds, and no parse knows
//! that in general. Some receivers are known all the same: a global the file never rebinds
//! (`Math.abs`, `process.exit`, `JSON.parse`, `str.join`), a module or binding imported from a
//! package outside the repository (`os.path.exists` after `import os`, `pool.query` where `pool`
//! is `new pg.Pool()` and `pg` is imported from `'pg'`). Such a member is never a repository
//! class's method, whatever its name, so it is neither renamed nor held against the rename — and
//! a graph edge that resolved it to the method is wrong and dropped.
//!
//! Everything else — `this`, `self`, a parameter, a call's result, a name bound twice — is
//! unknown and left to the name proof.

use std::collections::BTreeSet;
use weavatrix_rust::{NodeKind, RepositoryState};

/// What the repository itself provides, so an import of it is never taken for a package's.
pub(in crate::operations) struct Repository {
    /// Every directory and file stem of an indexed Python file: a module `import x` may reach.
    python_modules: BTreeSet<String>,
    /// The `name` of every `package.json` beside an indexed script file or above it.
    packages: BTreeSet<String>,
    /// The first directory of every indexed path, and the one after a leading `src/`: names a
    /// bundler alias or a `baseUrl` may resolve a bare specifier to.
    directories: BTreeSet<String>,
}

impl Repository {
    pub(in crate::operations) fn read(state: &RepositoryState) -> Self {
        let files = state
            .graph()
            .nodes()
            .iter()
            .filter(|node| node.kind == NodeKind::File)
            .map(|node| node.label.replace('\\', "/"))
            .collect::<Vec<_>>();
        let mut python_modules = BTreeSet::new();
        let mut directories = BTreeSet::new();
        let mut manifests = BTreeSet::new();
        for file in &files {
            let parts = file.split('/').collect::<Vec<_>>();
            let Some((last, folders)) = parts.split_last() else {
                continue;
            };
            if let Some(first) = folders.first() {
                directories.insert((*first).to_owned());
                if *first == "src"
                    && let Some(second) = folders.get(1)
                {
                    directories.insert((*second).to_owned());
                }
            }
            match super::family(file) {
                Some("python") => {
                    python_modules.extend(folders.iter().map(|folder| (*folder).to_owned()));
                    if let Some((stem, _)) = last.rsplit_once('.') {
                        python_modules.insert(stem.to_owned());
                    }
                }
                Some("script") => {
                    for depth in 0..=folders.len() {
                        manifests.insert(folders[..depth].join("/"));
                    }
                }
                _ => {}
            }
        }
        let packages = manifests
            .iter()
            .filter_map(|folder| {
                let path = if folder.is_empty() {
                    "package.json".to_owned()
                } else {
                    format!("{folder}/package.json")
                };
                crate::evidence::read_source(state.root(), &path)
            })
            .filter_map(|manifest| package_name(&manifest))
            .collect();
        Self {
            python_modules,
            packages,
            directories,
        }
    }

    /// Whether an import specifier written in a file of `path`'s language names a package
    /// outside the repository.
    fn external(&self, python: bool, specifier: &str) -> bool {
        if python {
            let top = specifier.split('.').next().unwrap_or_default();
            return !specifier.starts_with('.')
                && !top.is_empty()
                && !self.python_modules.contains(top);
        }
        if specifier.starts_with("node:") {
            return true;
        }
        if specifier.starts_with(['.', '/', '~', '#', '$']) || specifier.starts_with("@/") {
            return false;
        }
        let mut segments = specifier.split('/');
        let first = segments.next().unwrap_or_default();
        let package = if first.starts_with('@') {
            format!("{first}/{}", segments.next().unwrap_or_default())
        } else {
            first.to_owned()
        };
        !first.is_empty() && !self.packages.contains(&package) && !self.directories.contains(first)
    }
}

/// The `"name"` of a `package.json`.
fn package_name(manifest: &str) -> Option<String> {
    let at = manifest.find("\"name\"")?;
    let rest = manifest[at + 6..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let rest = rest.strip_prefix('"')?;
    rest.split('"').next().map(str::to_owned)
}

/// One script file, read for the receivers of its members.
pub(in crate::operations) struct ScriptFile<'a> {
    pub path: &'a str,
    pub source: &'a str,
    /// The file's code-only text, at the same offsets as `source`.
    pub code: &'a str,
    /// Each import's local binding and its specifier.
    imports: Vec<(String, String)>,
    /// The byte range of each import statement (for Python's `import a`, of the module name).
    statements: Vec<(usize, usize)>,
}

impl<'a> ScriptFile<'a> {
    pub(in crate::operations) fn new(path: &'a str, source: &'a str, code: &'a str) -> Self {
        let facts = weavatrix_parse::extract_path(path, source).unwrap_or_default();
        let imports = facts
            .imports
            .iter()
            .flat_map(|import| {
                import.bindings.iter().map(|binding| {
                    let local = binding.local.split('.').next().unwrap_or_default();
                    (local.to_owned(), import.specifier.clone())
                })
            })
            .collect();
        let statements = facts
            .imports
            .iter()
            .map(|import| (import.span.start, import.span.end))
            .collect();
        Self {
            path,
            source,
            code,
            imports,
            statements,
        }
    }

    fn python(&self) -> bool {
        super::family(self.path) == Some("python")
    }

    /// Whether the member whose name starts at `at` is read from a receiver outside the
    /// repository.
    pub(in crate::operations) fn outside(&self, repository: &Repository, at: usize) -> bool {
        let Some(root) = receiver_root(self.code, at) else {
            return false;
        };
        self.binding_outside(repository, root, 0)
    }

    fn binding_outside(&self, repository: &Repository, root: &str, depth: usize) -> bool {
        if depth > 3 || matches!(root, "this" | "super" | "self" | "cls") {
            return false;
        }
        let bindings = self.bindings(root);
        // The parser reports `const x = require('m')` as an import too: one module either way.
        let mut modules = self
            .imports
            .iter()
            .filter(|(local, _)| local == root)
            .map(|(_, specifier)| specifier.as_str())
            .collect::<BTreeSet<_>>();
        let mut others = Vec::new();
        for binding in &bindings {
            match binding {
                Initial::Require(specifier) => {
                    modules.insert(specifier);
                }
                other => others.push(other),
            }
        }
        let modules = modules.into_iter().collect::<Vec<_>>();
        match (modules.as_slice(), others.as_slice()) {
            ([specifier], []) => repository.external(self.python(), specifier),
            ([], [Initial::From(inner)]) => self.binding_outside(repository, inner, depth + 1),
            ([], []) => {
                let globals = if self.python() {
                    PYTHON_GLOBALS
                } else {
                    SCRIPT_GLOBALS
                };
                globals.contains(&root) && self.only_a_receiver(root)
            }
            _ => false,
        }
    }

    /// Whether `name` appears in the file only as the head of a member chain, `name.x`: never
    /// bound, assigned, passed or declared, so it is the global of that name.
    fn only_a_receiver(&self, name: &str) -> bool {
        words(self.code, name).all(|(start, end)| {
            let tail = self.code[end..].trim_start();
            let head = self.code[..start].trim_end();
            tail.starts_with('.') && !tail.starts_with("..") && !head.ends_with('.')
        })
    }

    /// What `name` is bound to by the declarations and assignments of the file. Anything the
    /// reading does not understand — a parameter, a loop variable, a `function name` — is
    /// `Unknown`, which keeps the receiver unknown.
    fn bindings(&self, name: &str) -> Vec<Initial> {
        let mut found = Vec::new();
        for (start, end) in words(self.code, name) {
            let head = self.code[..start].trim_end();
            let tail = self.code[end..].trim_start();
            let imported = self
                .statements
                .iter()
                .any(|(from, to)| *from <= start && end <= *to);
            if imported
                || (head.ends_with('.') && !head.ends_with(".."))
                || (tail.starts_with('.') && !tail.starts_with(".."))
            {
                // `x.name` is another object's member; `name.x` reads the binding.
                continue;
            }
            if let Some(initial) = self.declared(start, end) {
                found.push(initial);
                continue;
            }
            if self.used(head, tail) {
                continue;
            }
            found.push(Initial::Unknown);
        }
        found
    }

    /// A use that binds nothing: a call argument, an operand, a returned value.
    fn used(&self, head: &str, tail: &str) -> bool {
        let python = self.python();
        let binds_after = ["=", ":", ",", ")", "]", "}", "in ", "of ", "as "];
        let assigned = tail.starts_with('=') && !tail.starts_with("==");
        if assigned
            || (python && tail.starts_with(':'))
            || binds_after
                .iter()
                .any(|after| tail.starts_with(after) && head.ends_with(['(', ',', '{', '[']))
        {
            return false;
        }
        let declaring = [
            "const", "let", "var", "function", "class", "def", "import", "as", "for", "catch",
            "global", "nonlocal", "lambda",
        ];
        !declaring.contains(&word_before(head))
    }

    /// `const name = <initial>`, `let name = ..`, `var name = ..`, Python's `name = ..` at the
    /// start of a statement, or `const { name } = require('x')`.
    fn declared(&self, start: usize, end: usize) -> Option<Initial> {
        let head = self.code[..start].trim_end();
        let tail = self.code[end..].trim_start();
        let python = self.python();
        let keyword = word_before(head);
        let line_start = self.code[..start].rfind('\n').map_or(0, |index| index + 1);
        let on_line = self.code[line_start..start].trim();
        let plain = if python {
            on_line.is_empty() || on_line.ends_with(';')
        } else {
            matches!(keyword, "const" | "let" | "var")
        };
        let simple = tail.starts_with('=') && !tail.starts_with("==") && !tail.starts_with("=>");
        if plain && simple {
            let value_at = self.code.len() - tail.len() + 1;
            return Some(self.initial(value_at));
        }
        // `const { a, name } = require('x')`: the destructured binding comes from the module.
        if !python
            && (head.ends_with('{') || head.ends_with(','))
            && (tail.starts_with('}') || tail.starts_with(','))
        {
            let open = head.rfind('{')?;
            let before = self.code[..open].trim_end();
            if !matches!(word_before(before), "const" | "let" | "var") {
                return None;
            }
            let close = open + self.code[open..].find('}')?;
            let after = self.code[close + 1..].trim_start();
            if after.starts_with('=') && !after.starts_with("==") {
                let value_at = self.code.len() - after.len() + 1;
                return match self.initial(value_at) {
                    require @ Initial::Require(_) => Some(require),
                    _ => Some(Initial::Unknown),
                };
            }
        }
        None
    }

    /// What the value written at `at` starts from: `require('x')`, or the root of a member
    /// chain or call (`new pg.Pool()` starts from `pg`).
    fn initial(&self, at: usize) -> Initial {
        let mut value = self.code[at..].trim_start();
        for prefix in ["await ", "new "] {
            value = value.strip_prefix(prefix).map_or(value, str::trim_start);
        }
        let offset = self.code.len() - value.len();
        if let Some(rest) = value.strip_prefix("require") {
            let rest = rest.trim_start();
            if let Some(inner) = rest.strip_prefix('(') {
                let open = self.code.len() - inner.len();
                let close = self.code[open..]
                    .find(')')
                    .map_or(open, |found| open + found);
                let written = self.source.get(open..close).unwrap_or_default().trim();
                let specifier = written.trim_matches(['\'', '"', '`']);
                if !specifier.is_empty() && specifier.len() + 2 == written.len() {
                    return Initial::Require(specifier.to_owned());
                }
            }
            return Initial::Unknown;
        }
        let end = value
            .find(|character: char| {
                !(character.is_alphanumeric() || matches!(character, '_' | '$'))
            })
            .unwrap_or(value.len());
        let root = &self.code[offset..offset + end];
        let after = value[end..].trim_start();
        if root.is_empty() || !(after.starts_with('.') || after.starts_with('(')) {
            return Initial::Unknown;
        }
        Initial::From(root.to_owned())
    }
}

/// What a binding is initialised with.
enum Initial {
    Require(String),
    From(String),
    Unknown,
}

/// The head of the member chain ending in the member whose name starts at `at`: `pool` for
/// `pool.query`, `os` for `os.path.exists`; `None` when the chain holds a call, an index or
/// anything but names.
fn receiver_root(code: &str, at: usize) -> Option<&str> {
    let mut head = code[..at].trim_end();
    loop {
        head = head
            .strip_suffix("?.")
            .or_else(|| head.strip_suffix('.').filter(|rest| !rest.ends_with('.')))?
            .trim_end();
        let start = head
            .rfind(|character: char| {
                !(character.is_alphanumeric() || matches!(character, '_' | '$'))
            })
            .map_or(0, |index| index + 1);
        let word = &head[start..];
        if word.is_empty() || word.starts_with(|character: char| character.is_ascii_digit()) {
            return None;
        }
        let before = head[..start].trim_end();
        if before.ends_with('.') && !before.ends_with("..") {
            head = before;
            continue;
        }
        return Some(word);
    }
}

/// The whole-word occurrences of `name` in `code`.
fn words<'c>(code: &'c str, name: &'c str) -> impl Iterator<Item = (usize, usize)> + 'c {
    let word = |character: char| character.is_alphanumeric() || matches!(character, '_' | '$');
    code.match_indices(name).filter_map(move |(start, _)| {
        let end = start + name.len();
        let clear_before = code[..start].chars().next_back().is_none_or(|c| !word(c));
        let clear_after = code[end..].chars().next().is_none_or(|c| !word(c));
        (clear_before && clear_after).then_some((start, end))
    })
}

fn word_before(head: &str) -> &str {
    let start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    &head[start..]
}

/// Globals of JavaScript, Node and the browser that hold built-in methods.
const SCRIPT_GLOBALS: &[&str] = &[
    "Array",
    "ArrayBuffer",
    "Atomics",
    "BigInt",
    "Boolean",
    "Buffer",
    "DataView",
    "Date",
    "Error",
    "Intl",
    "JSON",
    "Map",
    "Math",
    "Number",
    "Object",
    "Promise",
    "Proxy",
    "Reflect",
    "RegExp",
    "Set",
    "String",
    "Symbol",
    "URL",
    "URLSearchParams",
    "WeakMap",
    "WeakSet",
    "WebAssembly",
    "console",
    "crypto",
    "document",
    "globalThis",
    "history",
    "localStorage",
    "location",
    "navigator",
    "performance",
    "process",
    "sessionStorage",
    "window",
];

/// Python builtins that hold methods.
const PYTHON_GLOBALS: &[&str] = &[
    "bool",
    "bytearray",
    "bytes",
    "complex",
    "dict",
    "float",
    "frozenset",
    "int",
    "list",
    "object",
    "set",
    "str",
    "tuple",
    "type",
];

#[cfg(test)]
mod tests {
    use super::{Repository, ScriptFile, package_name, receiver_root};
    use std::collections::BTreeSet;

    fn repository() -> Repository {
        Repository {
            python_modules: BTreeSet::from(["pkg".to_owned(), "store".to_owned()]),
            packages: BTreeSet::from(["@me/core".to_owned()]),
            directories: BTreeSet::from(["src".to_owned(), "models".to_owned()]),
        }
    }

    #[test]
    fn member_chains_end_at_their_root() {
        assert_eq!(receiver_root("os.path.exists", 8), Some("os"));
        assert_eq!(receiver_root("pool?.query", 6), Some("pool"));
        assert_eq!(receiver_root("new Vec2(-1).abs", 13), None);
        assert_eq!(receiver_root("[1].map", 4), None);
        assert_eq!(receiver_root("abs", 0), None);
    }

    #[test]
    fn globals_and_packages_are_outside_and_repository_bindings_are_not() {
        let js = "import pg from 'pg'\nimport { Repo } from './repo.mjs'\nconst pool = new pg.Pool()\nconst fs = require('node:fs')\nexport function run(db) {\n  Math.abs(1)\n  pool.query('x')\n  fs.readFileSync('a')\n  db.query('y')\n  new Repo().query('z')\n}\n";
        let at = |needle: &str| js.find(needle).expect("needle");
        let code = crate::lexical::code_only("src/a.mjs", js);
        let file = ScriptFile::new("src/a.mjs", js, &code);
        let repository = repository();
        assert!(file.outside(&repository, at("abs(1)")));
        assert!(file.outside(&repository, at("query('x')")));
        assert!(file.outside(&repository, at("readFileSync")));
        assert!(!file.outside(&repository, at("query('y')")));
        assert!(!file.outside(&repository, at("query('z')")));
    }

    #[test]
    fn a_rebound_global_is_not_the_global() {
        let js = "const Math = makeMath()\nexport const n = Math.abs(1)\n";
        let code = crate::lexical::code_only("src/a.mjs", js);
        let file = ScriptFile::new("src/a.mjs", js, &code);
        assert!(!file.outside(&repository(), js.find("abs").expect("abs")));
    }

    #[test]
    fn python_modules_outside_the_repository_are_outside() {
        let py = "import os\nimport json\nfrom pkg import store\n\n\ndef f(s):\n    os.path.exists(s)\n    json.dumps(s)\n    store.exists(s)\n    s.exists()\n";
        let code = crate::lexical::code_only("pkg/a.py", py);
        let file = ScriptFile::new("pkg/a.py", py, &code);
        let repository = repository();
        let at = |needle: &str| py.find(needle).expect("needle");
        assert!(file.outside(&repository, at("exists(s)\n    json")));
        assert!(file.outside(&repository, at("dumps")));
        assert!(!file.outside(&repository, at("exists(s)\n    s.")));
        assert!(!file.outside(&repository, at("exists()")));
    }

    #[test]
    fn package_manifests_name_their_package() {
        assert_eq!(
            package_name("{\n  \"name\": \"@me/core\",\n  \"version\": \"1\"\n}"),
            Some("@me/core".to_owned())
        );
    }
}
