//! Whether an imported name is used, for the statement readers other than Rust's.
//!
//! An occurrence counts when [`crate::lexical`] places it in code or in an interpolation, and it
//! lies outside every import statement — an import's own text names the binding without using
//! it. In JavaScript and TypeScript a `{@link name}` in a comment also counts. In Python a
//! string occurrence is held back as uncertain, and so is a name another module may import from
//! this one: a module's imports are its attributes.

use crate::lexical::{Context, occurrences};
use std::collections::BTreeMap;
use weavatrix_parse::Language;
use weavatrix_rust::{NodeKind, RepositoryState};

pub(super) const PY_STRING: &str = "the name appears in a Python string, which can be an \
     `__all__` export or a `getattr` lookup, so it was not removed";
pub(super) const PY_ELSEWHERE: &str = "another module names this module and this binding, and \
     can import it from here, so it was not removed";
pub(super) const PY_UNREAD: &str = "another Python module could not be read, so an import of \
     this name from here cannot be ruled out";

/// Where a name occurs outside the import statements.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Seen {
    /// In code, an interpolation or a doc link: a use.
    pub(super) code: bool,
    /// In plain string text.
    pub(super) text: bool,
}

/// The other Python modules that name this one, read once per call.
struct Importers {
    files: Vec<(String, String)>,
    unreadable: bool,
}

pub(super) struct Usage<'a> {
    state: &'a RepositoryState,
    path: &'a str,
    source: &'a str,
    language: Option<Language>,
    excluded: Vec<(usize, usize)>,
    seen: BTreeMap<String, Seen>,
    importers: Option<Importers>,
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
            source,
            language,
            excluded,
            seen: BTreeMap::new(),
            importers: None,
        }
    }

    pub(super) fn seen(&mut self, name: &str) -> Seen {
        if let Some(seen) = self.seen.get(name) {
            return *seen;
        }
        let links = matches!(
            self.language,
            Some(Language::JavaScript | Language::TypeScript)
        );
        let mut seen = Seen::default();
        for found in occurrences(self.path, self.source, name) {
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
                    seen.code |= links && link_like(self.source, found.start, found.end);
                }
                Context::StringText => seen.text = true,
            }
        }
        self.seen.insert(name.to_owned(), seen);
        seen
    }

    /// Why a binding whose name this file does not use still cannot be removed, if anything.
    pub(super) fn hold(&mut self, name: &str, seen: Seen) -> Option<&'static str> {
        if self.language != Some(Language::Python) {
            return None;
        }
        if seen.text {
            return Some(PY_STRING);
        }
        let importers = self
            .importers
            .get_or_insert_with(|| python_importers(self.state, self.path));
        if importers.files.iter().any(|(file, source)| {
            occurrences(file, source, name)
                .iter()
                .any(|found| found.context.is_code())
        }) {
            return Some(PY_ELSEWHERE);
        }
        importers.unreadable.then_some(PY_UNREAD)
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

/// Whether `path` ends in `.extension`, in any case.
pub(super) fn has_extension(path: &str, extension: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|found| found.to_str())
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

/// The Python files that can import from `path`: they name its module, or sit in its package.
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
    let files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|label| has_extension(label, "py") && *label != normalized)
        .collect::<Vec<_>>();
    for file in files {
        let Some(source) = crate::evidence::read_source(state.root(), &file) else {
            importers.unreadable = true;
            continue;
        };
        let in_package = package && file.starts_with(&prefix);
        let names_module = !module.is_empty()
            && occurrences(&file, &source, &module)
                .iter()
                .any(|found| found.context.is_code());
        if in_package || names_module {
            importers.files.push((file, source));
        }
    }
    importers
}

#[cfg(test)]
mod tests {
    use super::link_like;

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
}
