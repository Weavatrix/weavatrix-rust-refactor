//! Python, JavaScript and TypeScript scopes for a rename.
//!
//! Both languages resolve a bare name lexically: the function it is written in, the functions
//! around that one, then the module, then the builtins or globals. A rename that gives a symbol
//! the name `locate` therefore has to know what `locate` already means wherever the symbol is
//! used or becomes bound: a binding in a function around a renamed call captures the call, a
//! module-level `locate = 5` is overwritten, and a use of a builtin `len` in a file whose import
//! now binds `len` silently calls the renamed function. A key (`{ locate: x }`), a keyword
//! argument (`f(locate=x)`) or a member (`x.locate`) binds nothing and is not in the way.
//!
//! Python import statements are read from the text here, parenthesised and continued ones
//! included; the parser's facts do not carry their names.

use super::rename_paths::Clash;
use std::collections::BTreeSet;
use weavatrix_parse::{DeclarationKind, Facts};

/// One import or re-export statement and the names it binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Import {
    pub specifier: String,
    /// The statement's first line, 1-based: where the graph's import edge starts.
    pub line: u32,
    pub start: usize,
    pub end: usize,
    /// `export ... from`, which forwards the names rather than binding them.
    pub reexport: bool,
    /// `from x import *`.
    pub star: bool,
    /// Imported name and the local name it binds.
    pub bindings: Vec<(String, String)>,
}

pub(super) fn is_python(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "py" | "pyi"))
}

/// The import statements of a script file: read from the text for Python, from the parser's
/// facts otherwise.
pub(super) fn imports(path: &str, source: &str, facts: &Facts) -> Vec<Import> {
    if is_python(path) {
        return python_imports(path, source);
    }
    facts
        .imports
        .iter()
        .map(|import| Import {
            specifier: import.specifier.clone(),
            line: import.span.line,
            start: import.span.start,
            end: import.span.end,
            reexport: import.reexport,
            star: false,
            bindings: import
                .bindings
                .iter()
                .map(|binding| (binding.imported.clone(), binding.local.clone()))
                .collect(),
        })
        .collect()
}

/// `from a.b import c, d as e`, `from . import (x,\n y)` and `from m import *`, with the byte
/// range each statement spans. Plain `import a.b` binds a module and is not read.
fn python_imports(path: &str, source: &str) -> Vec<Import> {
    let code = crate::lexical::code_only(path, source);
    let mut found = Vec::new();
    let mut line_start = 0_usize;
    for (line_index, line) in code.split('\n').enumerate() {
        let start = line_start + (line.len() - line.trim_start().len());
        line_start += line.len() + 1;
        if let Some(import) = python_from(&code, start)
            && let Ok(number) = u32::try_from(line_index + 1)
        {
            found.push(Import {
                line: number,
                ..import
            });
        }
    }
    found
}

/// The `from` statement starting at `start`, if one does.
fn python_from(code: &str, start: usize) -> Option<Import> {
    let rest = code.get(start..)?.strip_prefix("from")?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let after_from = start + 4 + (rest.len() - rest.trim_start().len());
    let specifier_len = code[after_from..]
        .find(|character: char| !(character.is_alphanumeric() || matches!(character, '_' | '.')))
        .unwrap_or(code.len() - after_from);
    let specifier = code[after_from..after_from + specifier_len].to_owned();
    let tail = &code[after_from + specifier_len..];
    let names_start = after_from + specifier_len + (tail.len() - tail.trim_start().len());
    let names = code[names_start..].strip_prefix("import")?;
    if specifier.is_empty() || !names.starts_with([' ', '\t', '(']) {
        return None;
    }
    let mut cursor = names_start + 6;
    cursor += code[cursor..].len() - code[cursor..].trim_start_matches([' ', '\t']).len();
    let (from, end) = if code[cursor..].starts_with('(') {
        let close = code[cursor..]
            .find(')')
            .map_or(code.len(), |at| cursor + at);
        (cursor + 1, close)
    } else {
        let mut end = cursor;
        let bytes = code.as_bytes();
        while end < code.len() && bytes[end] != b'\n' && bytes[end] != b';' {
            if bytes[end] == b'\\' && bytes.get(end + 1) == Some(&b'\n') {
                end += 1;
            }
            end += 1;
        }
        (cursor, end)
    };
    let mut bindings = Vec::new();
    let mut star = false;
    for part in code[from..end].split(',') {
        let words = part
            .split(|character: char| character.is_whitespace() || character == '\\')
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>();
        match words.as_slice() {
            ["*"] => star = true,
            [name] => bindings.push(((*name).to_owned(), (*name).to_owned())),
            [name, "as", alias] => bindings.push(((*name).to_owned(), (*alias).to_owned())),
            _ => {}
        }
    }
    Some(Import {
        specifier,
        line: 0,
        start,
        end: (end + 1).min(code.len()),
        reexport: false,
        star,
        bindings,
    })
}

/// Identifier and punctuation tokens of blanked-code text, with their offsets.
fn tokens(code: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut chars = code.char_indices().peekable();
    while let Some((at, character)) = chars.next() {
        if character.is_alphanumeric() || character == '_' || character == '$' {
            let mut end = at + character.len_utf8();
            while let Some((next, following)) = chars.peek().copied() {
                if !(following.is_alphanumeric() || following == '_' || following == '$') {
                    break;
                }
                end = next + following.len_utf8();
                chars.next();
            }
            found.push((at, &code[at..end]));
        } else if !character.is_whitespace() {
            found.push((at, &code[at..at + character.len_utf8()]));
        }
    }
    found
}

/// Whether the JavaScript or TypeScript module `source` exports `name` as its default:
/// `export default function name`, `export default name`, `export { name as default }`.
pub(super) fn default_export(path: &str, source: &str, name: &str) -> bool {
    let code = crate::lexical::code_only(path, source);
    let tokens = tokens(&code);
    let text = |index: usize| tokens.get(index).map_or("", |(_, text)| *text);
    for index in 0..tokens.len() {
        if text(index) != "export" {
            continue;
        }
        if text(index + 1) == "default" {
            let mut cursor = index + 2;
            for skipped in ["async", "function", "*", "class"] {
                if text(cursor) == skipped {
                    cursor += 1;
                }
            }
            if text(cursor) == name {
                return true;
            }
        } else if text(index + 1) == "{" {
            let mut cursor = index + 2;
            while cursor < tokens.len() && text(cursor) != "}" {
                if text(cursor) == name && text(cursor + 1) == "as" && text(cursor + 2) == "default"
                {
                    return true;
                }
                cursor += 1;
            }
        }
    }
    false
}

/// Offsets of `name` written as an entry of the module's `__all__` list: `__all__ = ["name"]`.
pub(super) fn dunder_all(path: &str, source: &str, name: &str) -> Vec<usize> {
    if !is_python(path) || !source.contains("__all__") {
        return Vec::new();
    }
    let code = crate::lexical::code_only(path, source);
    let mut found = Vec::new();
    for (at, _) in code.match_indices("__all__") {
        let line_start = code[..at].rfind('\n').map_or(0, |index| index + 1);
        if !code[line_start..at].trim().is_empty() {
            continue;
        }
        let rest = code[at + 7..].trim_start();
        let Some(rest) = rest
            .strip_prefix("+=")
            .or_else(|| rest.strip_prefix('='))
            .map(str::trim_start)
        else {
            continue;
        };
        let open = code.len() - rest.len();
        let Some(close) = closing(&code, open) else {
            continue;
        };
        for occurrence in crate::lexical::occurrences(path, source, name) {
            let quoted = |offset: usize| source.as_bytes().get(offset).copied();
            if occurrence.start > open
                && occurrence.end < close
                && !occurrence.context.is_code()
                && matches!(quoted(occurrence.start.wrapping_sub(1)), Some(b'"' | b'\''))
                && quoted(occurrence.start.wrapping_sub(1)) == quoted(occurrence.end)
            {
                found.push(occurrence.start);
            }
        }
    }
    found
}

/// The offset of the bracket closing the one opening at `open` (`[`, `(` or `{`).
fn closing(code: &str, open: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    if !matches!(bytes.get(open), Some(b'[' | b'(' | b'{')) {
        return None;
    }
    let mut depth = 0_usize;
    for (index, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'[' | b'(' | b'{' => depth += 1,
            b']' | b')' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// The innermost bracket left open before `at`, and its offset.
fn open_bracket(code: &str, at: usize) -> Option<(u8, usize)> {
    let mut depth = 0_usize;
    for (index, byte) in code.as_bytes()[..at].iter().enumerate().rev() {
        match byte {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    return Some((*byte, index));
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn word_before(code: &str, at: usize) -> &str {
    let head = code[..at].trim_end();
    let start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    &head[start..]
}

/// The parameter list the bracket at `open` starts: `def name(` / `function name(` / `name(`
/// directly opening a method body, or an arrow function's `(...) =>`.
fn parameter_list(code: &str, open: usize, python: bool) -> bool {
    const STATEMENTS: [&str; 12] = [
        "if", "while", "for", "switch", "with", "return", "typeof", "await", "yield", "in", "of",
        "new",
    ];
    let head = code[..open].trim_end();
    let before = word_before(code, open);
    let keyword = word_before(code, head.len() - before.len());
    if python {
        return keyword == "def" || before == "lambda";
    }
    if keyword == "function" || before == "function" || before == "catch" {
        return true;
    }
    if STATEMENTS.contains(&before) {
        return false;
    }
    closing(code, open).is_some_and(|close| {
        let after = code[close + 1..].trim_start();
        after.starts_with("=>") || (!before.is_empty() && after.starts_with('{'))
    })
}

/// Whether the occurrence of a name at `start..end` binds nothing: a member (`x.name`), an
/// object key (`{ name: x }`), or a keyword argument (`f(name=x)`).
pub(super) fn inert(code: &str, start: usize, end: usize, python: bool) -> bool {
    let head = code[..start].trim_end();
    if head.ends_with('.') && !head.ends_with("..") {
        return true;
    }
    let tail = code[end..].trim_start();
    let opened = open_bracket(code, start);
    if python {
        return tail.starts_with('=')
            && !tail.starts_with("==")
            && opened
                .is_some_and(|(bracket, at)| bracket == b'(' && !parameter_list(code, at, true));
    }
    tail.starts_with(':')
        && !tail.starts_with("::")
        && head.ends_with(['{', ','])
        && opened.is_some_and(|(bracket, at)| bracket == b'{' && !parameter_list(code, at, false))
}

/// Whether the occurrence at `start..end` binds the name rather than using it.
fn binding_form(code: &str, start: usize, end: usize, python: bool) -> bool {
    const BINDING: [&str; 13] = [
        "def", "class", "function", "let", "const", "var", "for", "as", "import", "lambda",
        "global", "nonlocal", "catch",
    ];
    if BINDING.contains(&word_before(code, start)) {
        return true;
    }
    let tail = code[end..].trim_start();
    if !python && tail.starts_with("=>") {
        // The single parameter of an arrow function: `name => ...`.
        return true;
    }
    let assigned = (tail.starts_with('=') && !tail.starts_with("==") && !tail.starts_with("=>"))
        || tail.starts_with(":=")
        || [
            "+=", "-=", "*=", "/=", "%=", "|=", "&=", "^=", "//=", "**=", "<<=", ">>=",
        ]
        .iter()
        .any(|operator| tail.starts_with(operator));
    if assigned {
        return true;
    }
    if python && tail.starts_with(':') {
        let line_start = code[..start].rfind('\n').map_or(0, |index| index + 1);
        if code[line_start..start].trim().is_empty() {
            return true;
        }
    }
    open_bracket(code, start)
        .is_some_and(|(bracket, at)| bracket == b'(' && parameter_list(code, at, python))
}

/// JavaScript arrow functions, `(a, b) => body` and `a => body`: each from its parameters to
/// the end of its body, which the parser's declaration extents do not cover.
fn arrows(code: &str) -> Vec<(usize, usize)> {
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    for (at, _) in code.match_indices("=>") {
        let head = code[..at].trim_end();
        let start = if head.ends_with(')') {
            let mut depth = 0_usize;
            let mut open = None;
            for (index, byte) in bytes[..head.len()].iter().enumerate().rev() {
                match byte {
                    b')' | b']' | b'}' => depth += 1,
                    b'(' | b'[' | b'{' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            open = Some(index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(open) = open else {
                continue;
            };
            open
        } else {
            let start = head
                .rfind(|character: char| {
                    !(character.is_alphanumeric() || character == '_' || character == '$')
                })
                .map_or(0, |index| index + 1);
            if start == head.len() {
                continue;
            }
            start
        };
        let body = at + 2 + (code[at + 2..].len() - code[at + 2..].trim_start().len());
        let end = if bytes.get(body) == Some(&b'{') {
            closing(code, body).map_or(code.len(), |close| close + 1)
        } else {
            expression_end(bytes, body)
        };
        found.push((start, end));
    }
    found
}

/// Where an expression starting at `from` ends: a `,`, `;` or line break outside any bracket,
/// or a bracket it did not open.
fn expression_end(bytes: &[u8], from: usize) -> usize {
    let mut depth = 0_usize;
    for (index, byte) in bytes.iter().enumerate().skip(from) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return index;
                }
                depth -= 1;
            }
            b',' | b';' | b'\n' if depth == 0 => return index,
            _ => {}
        }
    }
    bytes.len()
}

/// A function or class of one file: its range, and the span of its own name.
struct Scope {
    range: (usize, usize),
    name: (usize, usize),
    class: bool,
}

/// The functions and classes of one script file.
struct Scopes(Vec<Scope>);

impl Scopes {
    fn of(path: &str, source: &str, facts: &Facts) -> Self {
        let python = is_python(path);
        let mut scopes = Vec::new();
        for declaration in &facts.declarations {
            let class = matches!(
                declaration.kind,
                DeclarationKind::Class | DeclarationKind::Interface
            );
            let function = matches!(
                declaration.kind,
                DeclarationKind::Function | DeclarationKind::Method
            ) || (matches!(
                declaration.kind,
                DeclarationKind::Constant | DeclarationKind::Variable
            ) && source
                .get(declaration.extent.start..declaration.extent.end)
                .is_some_and(|text| text.contains("=>") || text.contains("function")));
            if !(class || function) {
                continue;
            }
            let range = if python {
                let Some(range) = crate::declaration::locate(
                    source,
                    path,
                    &declaration.name,
                    declaration.span.line,
                )
                .filter(|range| range.end_proven) else {
                    continue;
                };
                (range.start, range.end)
            } else {
                (declaration.extent.start, declaration.extent.end)
            };
            scopes.push(Scope {
                range,
                name: (declaration.span.start, declaration.span.end),
                class,
            });
        }
        if !python {
            let code = crate::lexical::code_only(path, source);
            for (start, end) in arrows(&code) {
                scopes.push(Scope {
                    range: (start, end),
                    name: (start, start),
                    class: false,
                });
            }
        }
        Self(scopes)
    }

    /// Every function (not class) whose body holds `at`, innermost first; a function's own name
    /// belongs to the scope around it.
    fn functions(&self, at: usize) -> Vec<usize> {
        let mut found = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, scope)| {
                !scope.class
                    && scope.range.0 <= at
                    && at < scope.range.1
                    && !(scope.name.0 <= at && at < scope.name.1)
            })
            .collect::<Vec<_>>();
        found.sort_by_key(|(_, scope)| scope.range.1 - scope.range.0);
        found.into_iter().map(|(index, _)| index).collect()
    }

    /// Whether the innermost function or class around `at` is a class: a binding there is a
    /// class attribute, which no function and no module scope sees.
    fn in_class_body(&self, at: usize) -> bool {
        self.0
            .iter()
            .filter(|scope| {
                scope.range.0 <= at
                    && at < scope.range.1
                    && !(scope.name.0 <= at && at < scope.name.1)
            })
            .min_by_key(|scope| scope.range.1 - scope.range.0)
            .is_some_and(|scope| scope.class)
    }
}

/// What a rename has to keep free in one script file.
pub(super) struct ScriptFile<'a> {
    pub path: &'a str,
    pub source: &'a str,
    pub facts: &'a Facts,
    pub old: &'a str,
    pub new: &'a str,
    /// Planned unqualified references to the symbol in this file.
    pub references: &'a [usize],
    /// The rename binds the new name in this file's module scope.
    pub binds: bool,
    /// Occurrences of the new name a batch renames away.
    pub away: &'a BTreeSet<usize>,
}

/// Occurrences of the new name that a renamed reference would be captured by (`CAPTURE`), that
/// bind it in a module scope the rename binds it in too (`NAME_TAKEN`), or that today resolve to
/// a builtin or global and would resolve to the renamed symbol instead (`SHADOWS`).
pub(super) fn clashes(file: &ScriptFile<'_>) -> Vec<Clash> {
    let python = is_python(file.path);
    let code = crate::lexical::code_only(file.path, file.source);
    let scopes = Scopes::of(file.path, file.source, file.facts);
    let statements = imports(file.path, file.source, file.facts);
    let around = file
        .references
        .iter()
        .flat_map(|at| scopes.functions(*at))
        .collect::<BTreeSet<_>>();
    let occurrences = crate::lexical::occurrences(file.path, file.source, file.new)
        .into_iter()
        .filter(|occurrence| {
            occurrence.context.is_code()
                && !file.away.contains(&occurrence.start)
                && !inert(&code, occurrence.start, occurrence.end, python)
                && !statements
                    .iter()
                    .any(|import| import.start <= occurrence.start && occurrence.start < import.end)
                && !member_declaration(file.facts, file.new, occurrence.start)
        })
        .collect::<Vec<_>>();
    let binds_in = |function: usize| {
        occurrences.iter().any(|occurrence| {
            scopes.functions(occurrence.start).first() == Some(&function)
                && binding_form(&code, occurrence.start, occurrence.end, python)
        })
    };
    let mut found = Vec::new();
    for occurrence in &occurrences {
        let chain = scopes.functions(occurrence.start);
        let binding = binding_form(&code, occurrence.start, occurrence.end, python);
        let kind = match chain.first() {
            Some(innermost) if around.contains(innermost) => "CAPTURE",
            _ if !file.binds || (binding && scopes.in_class_body(occurrence.start)) => continue,
            None if binding => "NAME_TAKEN",
            Some(_) if chain.iter().any(|function| binds_in(*function)) => continue,
            _ => "SHADOWS",
        };
        found.push(Clash {
            kind,
            file: file.path.to_owned(),
            offset: occurrence.start,
            reason: match kind {
                "CAPTURE" => format!(
                    "`{}` is already bound or used in a function around a call of `{}`; the \
                     renamed call would resolve to it",
                    file.new, file.old
                ),
                "NAME_TAKEN" => format!(
                    "`{}` is already bound in the module scope that would also bind the renamed \
                     `{}`",
                    file.new, file.old
                ),
                _ => format!(
                    "`{}` here resolves to a builtin, a global or another module-level name; once \
                     `{}` is renamed it would resolve to the renamed symbol instead",
                    file.new, file.old
                ),
            },
        });
    }
    found
}

/// Whether `at` is the name of a class member (a JavaScript method or field), which lives on the
/// class, not in any scope a bare name is looked up in.
fn member_declaration(facts: &Facts, name: &str, at: usize) -> bool {
    facts.declarations.iter().any(|declaration| {
        declaration.name == name
            && declaration.span.start <= at
            && at < declaration.span.end
            && matches!(
                declaration.kind,
                DeclarationKind::Method | DeclarationKind::Field
            )
            && declaration.owner.as_ref().is_some_and(|owner| {
                facts.declarations.iter().any(|candidate| {
                    candidate.name == *owner
                        && matches!(
                            candidate.kind,
                            DeclarationKind::Class | DeclarationKind::Interface
                        )
                })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::{binding_form, default_export, dunder_all, inert, python_imports};

    #[test]
    fn parenthesised_and_continued_python_imports_are_read() {
        let source = "from .core import (\n    other,\n    resolve_target as rt,\n)\nfrom pkg import a, \\\n    b\nfrom x import *\n";
        let found = python_imports("pkg/caller.py", source);
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[0].specifier, ".core");
        assert_eq!(
            found[0].bindings,
            vec![
                ("other".to_owned(), "other".to_owned()),
                ("resolve_target".to_owned(), "rt".to_owned())
            ]
        );
        assert!(found[0].end > source.find("rt,").expect("alias"));
        assert_eq!(found[1].bindings.len(), 2);
        assert!(found[2].star);
        assert_eq!(found[2].line, 7);
    }

    #[test]
    fn default_exports_are_recognised() {
        let path = "src/pack.mjs";
        assert!(default_export(
            path,
            "export default function packRecords() {}\n",
            "packRecords"
        ));
        assert!(default_export(
            path,
            "function packRecords() {}\nexport { packRecords as default }\n",
            "packRecords"
        ));
        assert!(!default_export(
            path,
            "export function packRecords() {}\n",
            "packRecords"
        ));
    }

    #[test]
    fn dunder_all_entries_are_found() {
        let source = "__all__ = [\"resolve_target\", 'other']\n\ndef resolve_target():\n    pass\n";
        let found = dunder_all("pkg/core.py", source, "resolve_target");
        assert_eq!(found, vec![12]);
    }

    #[test]
    fn keys_and_keyword_arguments_bind_nothing() {
        let js = "f({ collect: 1 }, a ? collect : b)";
        let key = js.find("collect").expect("key");
        assert!(inert(js, key, key + 7, false));
        let ternary = js.rfind("collect").expect("ternary");
        assert!(!inert(js, ternary, ternary + 7, false));
        let python = "dict(locate=1)\ndef g(locate=1):\n    pass\n";
        let keyword = python.find("locate").expect("keyword");
        assert!(inert(python, keyword, keyword + 6, true));
        let parameter = python.rfind("locate").expect("parameter");
        assert!(!inert(python, parameter, parameter + 6, true));
        assert!(binding_form(python, parameter, parameter + 6, true));
    }
}
