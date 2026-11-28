//! Import, re-export and `use` statements, read at the token where a name occurs in one.
//!
//! Only the specifier tokens of such a statement import or export the name. Anything else on the
//! same line — a call after `;`, `require('./m').f(...)` — is code like any other and is examined
//! as such. A specifier renamed with `as` (or `{ f: alias } = require(..)`) gives the declaration
//! a second spelling, which discovery follows.

use super::source::{Family, Source};

/// One import or re-export statement, by its lines, and the file it imports when that is a
/// repository file the graph resolved.
pub(super) struct ImportLine {
    pub first: u32,
    pub last: u32,
    pub target: Option<String>,
}

/// What one specifier token of an import-like statement does.
#[derive(Clone, Debug, Default)]
pub(super) struct Specifier {
    /// The statement binds this token's text in the file (`a` in `import { x as a }`).
    pub binds: bool,
    /// The name bound under this token (`x` above); `None` for a whole module (`import * as ns`,
    /// `const ns = require(..)`, Python `import m`).
    pub imported: Option<String>,
    /// The token this one is renamed to (`y` in `x as y`), when this token is the original.
    pub alias: Option<usize>,
    /// The statement re-exports what it names to other modules (`export { .. } from`, `pub use`,
    /// a Python package `__init__`).
    pub exported: bool,
    /// Python: the module text of the statement (`M` in `from M import x`, `a.b` in `import a.b`).
    pub module: Option<String>,
    /// A `CommonJS` `require`, whose exported names the required file has to prove.
    pub required: bool,
    /// The token that starts the statement (`import`, `export`, `use`, `from`, or the `const` of
    /// a `require`).
    pub statement: usize,
}

/// The specifier role of the identifier at code token `index`, or `None` when it is not part of
/// an import, re-export or `use` statement.
pub(super) fn specifier(source: &Source, index: usize) -> Option<Specifier> {
    if !source.is_identifier(index) {
        return None;
    }
    match source.family {
        Family::Script => script_statement(source, index).or_else(|| script_require(source, index)),
        Family::Python => python(source, index),
        Family::Rust => rust(source, index),
    }
}

/// The token before `index`, or `""` at the start.
fn before(source: &Source, index: usize) -> &str {
    index.checked_sub(1).map_or("", |at| source.text_of(at))
}

/// `import` / `export` that starts the clause holding `index`, walking back over clause tokens.
fn script_keyword(source: &Source, index: usize) -> Option<usize> {
    let mut at = index;
    for _ in 0..512 {
        let previous = at.checked_sub(1)?;
        let text = source.text_of(previous);
        if matches!(text, "import" | "export") && !before(source, previous).ends_with('.') {
            return Some(previous);
        }
        if !(source.is_identifier(previous) || matches!(text, "," | "{" | "*" | "as")) {
            return None;
        }
        at = previous;
    }
    None
}

fn script_statement(source: &Source, index: usize) -> Option<Specifier> {
    let keyword = script_keyword(source, index)?;
    let export = source.is(keyword, "export");
    let base = Specifier {
        exported: export,
        statement: keyword,
        ..Specifier::default()
    };
    let mut at = keyword + 1;
    if source.is(at, "type") && (source.is(at + 1, "{") || source.is(at + 1, "*")) {
        at += 1;
    }
    // `import name from` / `import name, { .. } from` / TS `import name = require(..)`.
    if !export && source.is_identifier(at) && !source.is(at, "from") {
        if at == index {
            return Some(Specifier {
                binds: true,
                imported: (!source.is(at + 1, "=")).then(|| "default".to_owned()),
                ..base
            });
        }
        at += 1;
        if !source.is(at, ",") {
            return None;
        }
        at += 1;
    }
    if source.is(at, "*") && source.is(at + 1, "as") && source.is_identifier(at + 2) {
        return (index == at + 2).then_some(Specifier {
            binds: !export,
            ..base
        });
    }
    if !source.is(at, "{") {
        return None;
    }
    let close = source.closing(at)?;
    (at < index && index < close)
        .then(|| braced_specifier(source, index, at, close, base))
        .flatten()
}

/// `index` among the specifiers of `{ a, b as c, type d }` (from `open` to `close`).
fn braced_specifier(
    source: &Source,
    index: usize,
    open: usize,
    close: usize,
    base: Specifier,
) -> Option<Specifier> {
    let mut at = open + 1;
    while at < close {
        if source.is(at, "type") && source.is_identifier(at + 1) && !source.is(at + 1, "as") {
            at += 1;
        }
        let original = at;
        let alias = (source.is(at + 1, "as") && source.is_identifier(at + 2)).then_some(at + 2);
        let end = alias.map_or(original + 1, |alias| alias + 1);
        let imported = Some(source.text_of(original).to_owned());
        if index == original {
            return Some(Specifier {
                binds: !base.exported && alias.is_none(),
                imported,
                alias,
                ..base
            });
        }
        if Some(index) == alias {
            return Some(Specifier {
                binds: !base.exported,
                imported,
                ..base
            });
        }
        if !source.is(end, ",") {
            return None;
        }
        at = end + 1;
    }
    None
}

/// `const ns = require('m')` and `const { a, b: c } = require('m')`, each a whole statement.
fn script_require(source: &Source, index: usize) -> Option<Specifier> {
    let requires = |at: usize| {
        source.is(at, "=")
            && source.is(at + 1, "require")
            && source.is(at + 2, "(")
            && source
                .closing(at + 2)
                .is_some_and(|close| source.ends_statement(close + 1))
    };
    let previous = before(source, index);
    if matches!(previous, "const" | "let" | "var") && requires(index + 1) {
        return Some(Specifier {
            binds: true,
            required: true,
            statement: index - 1,
            ..Specifier::default()
        });
    }
    let open = source
        .enclosing(index)
        .filter(|open| source.is(*open, "{"))?;
    let keyword = open.checked_sub(1)?;
    if !matches!(source.text_of(keyword), "const" | "let" | "var")
        || !requires(source.closing(open)? + 1)
    {
        return None;
    }
    let base = Specifier {
        required: true,
        statement: keyword,
        ..Specifier::default()
    };
    let ends = |at: usize| matches!(source.text_of(at), "," | "}");
    if matches!(previous, "{" | ",") {
        let imported = Some(source.text_of(index).to_owned());
        if source.is(index + 1, ":") && source.is_identifier(index + 2) && ends(index + 3) {
            return Some(Specifier {
                imported,
                alias: Some(index + 2),
                ..base
            });
        }
        return ends(index + 1).then_some(Specifier {
            binds: true,
            imported,
            ..base
        });
    }
    (previous == ":"
        && source.is_identifier(index.checked_sub(2)?)
        && matches!(before(source, index - 2), "{" | ",")
        && ends(index + 1))
    .then(|| Specifier {
        binds: true,
        imported: Some(source.text_of(index - 2).to_owned()),
        ..base
    })
}

/// The first token of the Python logical line holding `index` (a parenthesized import list
/// spans lines), after any `;` on that line.
fn python_statement(source: &Source, index: usize) -> usize {
    let mut anchor = index;
    while let Some(open) = source.enclosing(anchor) {
        anchor = open;
    }
    let line = source.line_of(source.code[anchor].start);
    let mut start = anchor;
    while start > 0 && source.line_of(source.code[start - 1].start) == line {
        start -= 1;
    }
    (start..index)
        .rev()
        .find(|at| source.is(*at, ";"))
        .map_or(start, |at| at + 1)
}

fn python(source: &Source, index: usize) -> Option<Specifier> {
    let start = python_statement(source, index);
    let exported = source.path.ends_with("__init__.py") || source.path == "__init__.py";
    let base = Specifier {
        exported,
        statement: start,
        ..Specifier::default()
    };
    match source.text_of(start) {
        "from" => {
            let import = (start + 1..index).find(|at| source.is(*at, "import"));
            let Some(import) = import else {
                // A segment of the module path, not a binding.
                return (index > start).then_some(base);
            };
            let module = (start + 1..import)
                .map(|at| source.text_of(at))
                .collect::<String>();
            Some(python_name(
                source,
                index,
                Specifier {
                    module: Some(module),
                    ..base
                },
            ))
        }
        "import" => {
            if source.is(index - 1, ".") {
                return Some(base);
            }
            let mut end = index;
            while source.is(end + 1, ".") && source.is_identifier(end + 2) {
                end += 2;
            }
            if source.is(index - 1, "as") {
                let mut first = index - 2;
                while first >= 2 && source.is(first - 1, ".") {
                    first -= 2;
                }
                let module = (first..index - 1)
                    .map(|at| source.text_of(at))
                    .collect::<String>();
                return Some(Specifier {
                    binds: true,
                    module: Some(module),
                    ..base
                });
            }
            let module = (index..=end)
                .map(|at| source.text_of(at))
                .collect::<String>();
            Some(Specifier {
                binds: !source.is(end + 1, "as"),
                module: Some(module),
                ..base
            })
        }
        _ => None,
    }
}

/// A name after `import` in `from M import a, b as c`.
fn python_name(source: &Source, index: usize, base: Specifier) -> Specifier {
    if source.is(index + 1, "as") && source.is_identifier(index + 2) {
        return Specifier {
            imported: Some(source.text_of(index).to_owned()),
            alias: Some(index + 2),
            ..base
        };
    }
    if source.is(index - 1, "as") {
        return Specifier {
            binds: true,
            imported: Some(source.text_of(index - 2).to_owned()),
            ..base
        };
    }
    Specifier {
        binds: true,
        imported: Some(source.text_of(index).to_owned()),
        ..base
    }
}

fn rust(source: &Source, index: usize) -> Option<Specifier> {
    let mut at = index;
    let keyword = loop {
        let previous = at.checked_sub(1)?;
        let text = source.text_of(previous);
        if text == "use" {
            break previous;
        }
        if !(source.is_identifier(previous) || matches!(text, "::" | "{" | "," | "}" | "as" | "*"))
            || index - previous > 512
        {
            return None;
        }
        at = previous;
    };
    let exported = before(source, keyword) == "pub" || before(source, keyword) == ")";
    let base = Specifier {
        exported,
        statement: keyword,
        ..Specifier::default()
    };
    if source.is(index + 1, "::") {
        return Some(base);
    }
    if source.is(index + 1, "as") && source.is_identifier(index + 2) {
        return Some(Specifier {
            imported: Some(source.text_of(index).to_owned()),
            alias: Some(index + 2),
            ..base
        });
    }
    let imported = if source.is(index - 1, "as") {
        source.text_of(index - 2).to_owned()
    } else {
        source.text_of(index).to_owned()
    };
    Some(Specifier {
        binds: true,
        imported: Some(imported),
        ..base
    })
}

/// The repository files a Python `from module import name` may load as a module: the module path
/// is resolved against the importing file for a relative import, against the root otherwise.
pub(super) fn python_module_files(importing: &str, module: &str, name: &str) -> Vec<String> {
    let dots = module
        .chars()
        .take_while(|character| *character == '.')
        .count();
    let rest = module[dots..].replace('.', "/");
    let mut base = if dots == 0 {
        String::new()
    } else {
        let mut directory = importing
            .rsplit_once('/')
            .map_or("", |(dir, _)| dir)
            .to_owned();
        for _ in 1..dots {
            directory = directory
                .rsplit_once('/')
                .map_or("", |(dir, _)| dir)
                .to_owned();
        }
        directory
    };
    for part in [rest.as_str(), name] {
        if part.is_empty() {
            continue;
        }
        if !base.is_empty() {
            base.push('/');
        }
        base.push_str(part);
    }
    let mut files = vec![format!("{base}.py"), format!("{base}/__init__.py")];
    if dots == 0 {
        files.extend([format!("src/{base}.py"), format!("src/{base}/__init__.py")]);
    }
    files
}

#[cfg(test)]
mod tests {
    use super::{python_module_files, specifier};
    use crate::operations::change_signature::source::{Family, Source};

    fn role(text: &str, path: &str, name: &str, nth: usize) -> Option<super::Specifier> {
        let source = Source::new(text.to_owned(), path, Family::of(path).expect("family"));
        let index = (0..source.code.len())
            .filter(|index| source.text_of(*index) == name)
            .nth(nth)
            .expect("name");
        specifier(&source, index)
    }

    #[test]
    fn a_call_after_an_import_on_the_same_line_is_not_a_specifier() {
        let text = "import { f } from './m.mjs'; export const r = f(1)\n";
        assert!(role(text, "a.mjs", "f", 0).is_some_and(|found| found.binds));
        assert!(role(text, "a.mjs", "f", 1).is_none());
    }

    #[test]
    fn an_alias_is_named_on_the_original_and_binds_on_the_alias() {
        let text = "export { f as g } from './m.mjs'\nimport { h as k } from './m.mjs'\n";
        let original = role(text, "a.mjs", "f", 0).expect("specifier");
        assert!(original.alias.is_some() && original.exported && !original.binds);
        let local = role(text, "a.mjs", "k", 0).expect("specifier");
        assert!(local.binds && local.imported.as_deref() == Some("h"));
    }

    #[test]
    fn python_and_rust_statements_are_read() {
        let python = "from .pyfmt import pad as padded\nimport pkg.mod\n";
        assert!(
            role(python, "pkg/__init__.py", "pad", 0).is_some_and(|found| found.alias.is_some())
        );
        assert!(role(python, "pkg/__init__.py", "pkg", 0).is_some_and(|found| found.binds));
        assert!(role(python, "pkg/__init__.py", "mod", 0).is_some_and(|found| !found.binds));
        let rust = "use crate::core::used as u;\nuse crate::core::{a, b};\n";
        assert!(role(rust, "a.rs", "used", 0).is_some_and(|found| found.alias.is_some()));
        assert!(role(rust, "a.rs", "b", 0).is_some_and(|found| found.binds));
        assert!(role(rust, "a.rs", "core", 0).is_some_and(|found| !found.binds));
    }

    #[test]
    fn a_require_binds_only_as_a_whole_statement() {
        let text = "const fmt = require('./f.cjs')\nconst r = require('./f.cjs').fmt(1)\n";
        assert!(role(text, "a.cjs", "fmt", 0).is_some_and(|found| found.binds && found.required));
        assert!(role(text, "a.cjs", "fmt", 1).is_none());
    }

    #[test]
    fn a_python_module_resolves_relative_and_absolute() {
        assert!(
            python_module_files("pkg/use.py", ".", "pyfmt").contains(&"pkg/pyfmt.py".to_owned())
        );
        assert!(python_module_files("use.py", "pkg", "pyfmt").contains(&"pkg/pyfmt.py".to_owned()));
    }
}
