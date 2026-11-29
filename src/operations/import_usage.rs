//! Whether an imported name is used, for the statement readers other than Rust's.
//!
//! An occurrence counts when [`crate::lexical`] places it in code or in an interpolation, and it
//! lies outside every import statement — an import's own text names the binding without using
//! it. In JavaScript and TypeScript a `{@link name}` in a comment also counts, and so does the
//! factory a classic JSX pragma names (`/** @jsx jsx */`), which every element compiles to a
//! call of. In Python a string occurrence is held back as uncertain, and so is a name another
//! module imports from this one (a module's imports are its attributes) and a name imported
//! from a package that has a submodule of that name (importing it runs it). An unaliased Go
//! import binds the name in its package clause, which is read when the package is local.
//!
//! The file is lexed once ([`Classified`]); every name is a substring search over that.

use super::organize_imports::{Binding, Import};
use crate::lexical::{Classified, Context, Occurrence, code_only};
use std::collections::BTreeMap;
use weavatrix_parse::Language;
use weavatrix_rust::{NodeKind, RepositoryState};

pub(super) const PY_STRING: &str = "the name appears in a Python string, which can be an \
     `__all__` export or a `getattr` lookup, so it was not removed";
pub(super) const PY_ELSEWHERE: &str = "another module imports from this one and names this \
     binding, so it can import it from here; it was not removed";
pub(super) const PY_UNREAD: &str = "another Python module could not be read, so an import of \
     this name from here cannot be ruled out";
pub(super) const PY_SUBMODULE: &str = "the name can be a submodule of the package it is imported \
     from (`from . import name`, or the package has a module of that name), and importing a \
     module runs it, so it was not removed";

/// Where a name occurs outside the import statements.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Seen {
    /// In code, an interpolation or a doc link: a use.
    pub(super) code: bool,
    /// In plain string text.
    pub(super) text: bool,
}

/// A file read from the repository, lexed the first time a name is looked up in it.
pub(super) struct LazyFile {
    path: String,
    source: String,
    classified: Option<Classified>,
}

impl LazyFile {
    pub(super) fn new(path: String, source: String) -> Self {
        Self {
            path,
            source,
            classified: None,
        }
    }

    pub(super) fn source(&self) -> &str {
        &self.source
    }

    pub(super) fn path(&self) -> &str {
        &self.path
    }

    pub(super) fn occurrences(&mut self, name: &str) -> Vec<Occurrence> {
        if !self.source.contains(name) {
            return Vec::new();
        }
        self.classified
            .get_or_insert_with(|| Classified::new(&self.path, &self.source))
            .occurrences(name)
    }

    /// Whether the name occurs in code or in an interpolation.
    pub(super) fn names(&mut self, name: &str) -> bool {
        self.occurrences(name)
            .iter()
            .any(|found| found.context.is_code())
    }
}

/// The other Python modules that can import from this one, read once per call.
struct Importers {
    files: Vec<LazyFile>,
    unreadable: bool,
}

pub(super) struct Usage<'a> {
    state: &'a RepositoryState,
    path: &'a str,
    language: Option<Language>,
    classified: Classified,
    excluded: Vec<(usize, usize)>,
    seen: BTreeMap<String, Seen>,
    importers: Option<Importers>,
    python_files: Option<Vec<String>>,
    go_packages: BTreeMap<String, Option<String>>,
}

impl<'a> Usage<'a> {
    pub(super) fn new(
        state: &'a RepositoryState,
        path: &'a str,
        source: &'a str,
        language: Option<Language>,
        excluded: Vec<(usize, usize)>,
    ) -> Self {
        Self {
            state,
            path,
            language,
            classified: Classified::new(path, source),
            excluded,
            seen: BTreeMap::new(),
            importers: None,
            python_files: None,
            go_packages: BTreeMap::new(),
        }
    }

    /// The name a binding is judged by, and the reader's hold on it.
    ///
    /// An unaliased Go import binds its package's name, which can differ from the last segment
    /// of its path: when the package is in this repository its package clause decides, and the
    /// reader's doubt about the segment no longer applies.
    pub(super) fn judged(&mut self, binding: &Binding) -> (String, Option<&'static str>) {
        if self.language == Some(Language::Go) {
            let literal = self
                .classified
                .source()
                .get(binding.start..binding.end)
                .filter(|spec| spec.starts_with(['"', '`']))
                .map(str::to_owned);
            if let Some(package) = literal.and_then(|literal| self.go_package(&literal)) {
                return (package, None);
            }
        }
        (binding.local.clone(), binding.hold)
    }

    pub(super) fn seen(&mut self, name: &str) -> Seen {
        if let Some(seen) = self.seen.get(name) {
            return *seen;
        }
        let script = matches!(
            self.language,
            Some(Language::JavaScript | Language::TypeScript)
        );
        let source = self.classified.source();
        let mut seen = Seen::default();
        for found in self.classified.occurrences(name) {
            if self
                .excluded
                .iter()
                .any(|(start, end)| found.start >= *start && found.end <= *end)
            {
                continue;
            }
            match found.context {
                Context::Code | Context::Interpolation => seen.code = true,
                Context::Comment => {
                    seen.code |= script
                        && (link_like(source, found.start, found.end)
                            || jsx_pragma(source, found.start));
                }
                Context::StringText => seen.text = true,
            }
        }
        self.seen.insert(name.to_owned(), seen);
        seen
    }

    /// Why a binding whose name this file does not use still cannot be removed, if anything.
    pub(super) fn hold(
        &mut self,
        statement: &Import,
        name: &str,
        seen: Seen,
    ) -> Option<&'static str> {
        if self.language != Some(Language::Python) {
            return None;
        }
        if seen.text {
            return Some(PY_STRING);
        }
        if let Some(module) = &statement.module
            && self.submodule(module, name)
        {
            return Some(PY_SUBMODULE);
        }
        let importers = self
            .importers
            .get_or_insert_with(|| python_importers(self.state, self.path));
        for file in &mut importers.files {
            if file.names(name) {
                return Some(PY_ELSEWHERE);
            }
        }
        importers.unreadable.then_some(PY_UNREAD)
    }

    /// Whether `from module import name` can import a submodule: the graph has a file
    /// `<module>/<name>.py` or `<module>/<name>/__init__.py`, or the module is only dots.
    fn submodule(&mut self, module: &str, name: &str) -> bool {
        let rest = module.trim_start_matches('.');
        if rest.is_empty() {
            return true;
        }
        let stem = format!("{}/{name}", rest.replace('.', "/"));
        let files = self.python_files.get_or_insert_with(|| {
            graph_files(self.state)
                .filter(|label| has_extension(label, "py"))
                .collect()
        });
        [format!("{stem}.py"), format!("{stem}/__init__.py")]
            .iter()
            .any(|tail| {
                files
                    .iter()
                    .any(|file| file == tail || file.ends_with(&format!("/{tail}")))
            })
    }

    /// The package name a Go import path binds, read from the package clause of a local package
    /// whose directory the path ends with; `None` when no such package is in the repository.
    fn go_package(&mut self, literal: &str) -> Option<String> {
        let import = literal.trim_matches(|character| matches!(character, '"' | '`'));
        if let Some(known) = self.go_packages.get(import) {
            return known.clone();
        }
        let found = go_package_name(self.state, import);
        self.go_packages.insert(import.to_owned(), found.clone());
        found
    }
}

/// Whether a comment occurrence is a documentation link to the name rather than prose.
///
/// `[name]`, `` [`name`] ``, `[text](name)`, `[text]: name` (rustdoc) and `{@link name}` /
/// `@see name` (`JSDoc`) count; a name reached through a path (`a::name`, `A.name`) does not,
/// because the link does not need the import for it.
pub(super) fn link_like(source: &str, start: usize, end: usize) -> bool {
    let (Some(head), Some(tail)) = (source.get(..start), source.get(end..)) else {
        return false;
    };
    let before = &head[head.rfind('\n').map_or(0, |index| index + 1)..];
    let after = &tail[..tail.find('\n').unwrap_or(tail.len())];
    if before.ends_with("::") || before.ends_with('.') {
        return false;
    }
    let bracketed = before
        .rfind('[')
        .is_some_and(|open| !before[open..].contains(']'))
        && after.contains(']');
    let lead = before.trim_end_matches('`').trim_end();
    bracketed
        || lead.ends_with("](")
        || lead.ends_with("]:")
        || lead.ends_with("{@link")
        || lead.ends_with("{@linkcode")
        || lead.ends_with("{@linkplain")
        || lead.ends_with("@see")
}

/// Whether a comment occurrence is the factory of a classic JSX pragma: `@jsx name` or
/// `@jsxFrag name`. Every element then compiles to a call of that name.
fn jsx_pragma(source: &str, start: usize) -> bool {
    let Some(head) = source.get(..start) else {
        return false;
    };
    let before = &head[head.rfind('\n').map_or(0, |index| index + 1)..];
    let lead = before.trim_end();
    lead.len() < before.len() && (lead.ends_with("@jsx") || lead.ends_with("@jsxFrag"))
}

/// Whether `path` ends in `.extension`, in any case.
pub(super) fn has_extension(path: &str, extension: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|found| found.to_str())
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

/// Every file the graph indexed, as repository-relative paths with forward slashes.
fn graph_files(state: &RepositoryState) -> impl Iterator<Item = String> + '_ {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
}

/// The Python files that can import from `path`: they sit in its package, or they name its
/// module in code other than a `def` or `class` of that name, a call or an assignment target —
/// none of which can be the module. A function that merely shares its name is not an importer.
fn python_importers(state: &RepositoryState, path: &str) -> Importers {
    let normalized = path.replace('\\', "/");
    let (directory, file) = normalized
        .rsplit_once('/')
        .unwrap_or(("", normalized.as_str()));
    let stem = file
        .rsplit_once('.')
        .map_or(file, |(stem, _)| stem)
        .to_owned();
    let package = stem == "__init__";
    let module = if package {
        directory.rsplit('/').next().unwrap_or_default().to_owned()
    } else {
        stem
    };
    let prefix = if directory.is_empty() {
        String::new()
    } else {
        format!("{directory}/")
    };
    let mut importers = Importers {
        files: Vec::new(),
        unreadable: false,
    };
    let files = graph_files(state)
        .filter(|label| has_extension(label, "py") && *label != normalized)
        .collect::<Vec<_>>();
    for file in files {
        let Some(source) = crate::evidence::read_source(state.root(), &file) else {
            importers.unreadable = true;
            continue;
        };
        let in_package = package && file.starts_with(&prefix);
        let mut candidate = LazyFile::new(file, source);
        let names_module = !module.is_empty()
            && candidate
                .occurrences(&module)
                .iter()
                .any(|found| found.context.is_code() && imports_module(candidate.source(), found));
        if in_package || names_module {
            importers.files.push(candidate);
        }
    }
    importers
}

/// Whether a code occurrence of a module name can refer to the module: anything but the name of
/// a `def` or `class`, a call (`name(`) or an assignment target (`name =`). An import of it —
/// `from pkg import (name as alias,)`, `import pkg.name`, `name.attr` — always can.
fn imports_module(source: &str, found: &Occurrence) -> bool {
    let (Some(head), Some(tail)) = (source.get(..found.start), source.get(found.end..)) else {
        return true;
    };
    let line = &head[head.rfind('\n').map_or(0, |index| index + 1)..];
    let lead = line.trim_end();
    let keyword = |word: &str| {
        lead.len() < line.len()
            && lead.strip_suffix(word).is_some_and(|before| {
                before
                    .chars()
                    .next_back()
                    .is_none_or(|character| !(character.is_alphanumeric() || character == '_'))
            })
    };
    let next = tail.trim_start_matches([' ', '\t']);
    let called = next.starts_with('(');
    let assigned = next.starts_with('=') && !next.starts_with("==");
    !(keyword("def") || keyword("class") || called || assigned)
}

/// The package clause of a Go package in this repository whose directory the import path ends
/// with — the longest such directory — or `None`.
fn go_package_name(state: &RepositoryState, import: &str) -> Option<String> {
    let mut candidates = graph_files(state)
        .filter(|label| has_extension(label, "go") && !label.ends_with("_test.go"))
        .filter_map(|label| {
            let (directory, _) = label.rsplit_once('/')?;
            let matches = import == directory || import.ends_with(&format!("/{directory}"));
            matches.then(|| (directory.len(), label.clone()))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    candidates.into_iter().find_map(|(_, file)| {
        let source = crate::evidence::read_source(state.root(), &file)?;
        package_clause(&file, &source)
    })
}

/// The name in a Go file's `package name` clause.
fn package_clause(path: &str, source: &str) -> Option<String> {
    let code = code_only(path, source);
    let mut words = code.split_whitespace();
    if words.next()? != "package" {
        return None;
    }
    let name = words.next()?.trim_end_matches(';');
    let mut characters = name.chars();
    let identifier = characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_');
    identifier.then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{imports_module, jsx_pragma, link_like, package_clause};
    use crate::lexical::occurrences;

    fn linked(line: &str, name: &str) -> bool {
        let start = line.find(name).expect("name in line");
        link_like(line, start, start + name.len())
    }

    #[test]
    fn doc_links_count_and_prose_does_not() {
        assert!(linked("/// Same as [`helper`].", "helper"));
        assert!(linked("/// Same as [helper].", "helper"));
        assert!(linked("/// See [the helper](helper).", "helper"));
        assert!(linked(" * {@link helper}", "helper"));
        assert!(!linked("/// helper is mentioned here", "helper"));
        assert!(!linked("/// [`crate::util::helper`]", "helper"));
        assert!(!linked("// see Widget.helper for details", "helper"));
    }

    #[test]
    fn a_jsx_pragma_names_its_factory() {
        let source = "/** @jsx jsx */\n/** @jsxFrag Fragment */\n// jsx is mentioned\n";
        let at = |needle: &str| source.find(needle).expect("needle");
        assert!(jsx_pragma(source, at("jsx */")));
        assert!(jsx_pragma(source, at("Fragment")));
        assert!(!jsx_pragma(source, at("jsx is")));
    }

    #[test]
    fn a_module_is_imported_where_an_import_names_it() {
        let importer = |source: &str, module: &str| {
            occurrences("pkg/b.py", source, module)
                .iter()
                .any(|found| imports_module(source, found))
        };
        assert!(importer("from pkg.f import sep\n", "f"));
        assert!(importer("from . import f\n", "f"));
        assert!(importer("import f\n", "f"));
        assert!(importer("print(f.sep)\n", "f"));
        assert!(importer("from pkg import (\n    f as g,\n)\n", "f"));
        assert!(!importer("def f():\n    return 1\n", "f"));
        assert!(!importer("async def f():\n    return 1\n", "f"));
        assert!(!importer("class f:\n    pass\n", "f"));
        assert!(!importer("x = f(1)\n", "f"));
        assert!(!importer("f = 1\n", "f"));
        assert!(importer("undef f\n", "f"));
    }

    #[test]
    fn a_go_package_clause_is_read_past_comments() {
        assert_eq!(
            package_clause(
                "a/b.go",
                "//go:build linux\n\n// Package util.\npackage util\n"
            ),
            Some("util".to_owned())
        );
        assert_eq!(package_clause("a/b.go", "func main() {}\n"), None);
    }
}
