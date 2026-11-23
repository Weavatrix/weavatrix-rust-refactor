//! What the text around a declaration or an occurrence proves about scope.
//!
//! Two copies in one block are one name: whichever stays answers every reference. Two copies in
//! different blocks, files or modules are two names, and a reference has to be attributed to the
//! copy it means before the other one can go. These helpers answer those questions from the
//! source alone, over [`crate::lexical::code_only`] so a brace or a path inside a string or a
//! comment never counts.

use crate::evidence::read_source;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use weavatrix_parse::Language;
use weavatrix_rust::{NodeKind, RepositoryState};

/// How many indexed files, and how many declared modules, answer to each module name.
///
/// `side_g::name` proves which file it means only when one file is called `side_g` and no
/// inline `mod side_g { ... }` (which could re-export another copy) shares the name.
pub(super) struct Modules {
    files: BTreeMap<String, usize>,
    declared: BTreeMap<String, usize>,
}

impl Modules {
    pub(super) fn of(state: &RepositoryState) -> Self {
        let mut files = BTreeMap::<String, usize>::new();
        let mut declared = BTreeMap::<String, usize>::new();
        for node in state.graph().nodes() {
            if node.kind == NodeKind::File {
                if let Some(name) = module_name(&node.label.replace('\\', "/")) {
                    *files.entry(name).or_default() += 1;
                }
            } else if node.kind == NodeKind::Module {
                *declared.entry(node.label.clone()).or_default() += 1;
            }
        }
        Self { files, declared }
    }

    /// Whether exactly one indexed file, and at most one module declaration, use `name`.
    pub(super) fn unique(&self, name: &str) -> bool {
        self.files.get(name) == Some(&1) && self.declared.get(name).copied().unwrap_or(0) <= 1
    }
}

/// Every file the planner reads, read once: its text and its code-only projection.
pub(super) struct Sources<'a> {
    root: &'a Path,
    text: BTreeMap<String, Option<Rc<str>>>,
    code: BTreeMap<String, Option<Rc<str>>>,
}

impl<'a> Sources<'a> {
    pub(super) fn new(root: &'a Path) -> Self {
        Self {
            root,
            text: BTreeMap::new(),
            code: BTreeMap::new(),
        }
    }

    /// The file's text, or `None` when it is missing, too large or not UTF-8.
    pub(super) fn text(&mut self, file: &str) -> Option<Rc<str>> {
        let root = self.root;
        self.text
            .entry(file.to_owned())
            .or_insert_with(|| read_source(root, file).map(Rc::from))
            .clone()
    }

    /// The file with strings and comments blanked, offsets kept.
    pub(super) fn code(&mut self, file: &str) -> Option<Rc<str>> {
        if let Some(code) = self.code.get(file) {
            return code.clone();
        }
        let code = self
            .text(file)
            .map(|text| Rc::from(crate::lexical::code_only(file, &text)));
        self.code.insert(file.to_owned(), code.clone());
        code
    }
}

fn language_of(path: &str) -> Option<Language> {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(Language::from_extension)
}

/// Whether blocks in this file are delimited by indentation rather than brackets.
pub(super) fn indentation_scoped(path: &str) -> bool {
    language_of(path).is_some_and(|language| language.syntax().significant_indentation)
}

pub(super) fn is_rust(path: &str) -> bool {
    matches!(language_of(path), Some(Language::Rust))
}

fn column(source: &str, offset: usize) -> usize {
    let line_start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    offset - line_start
}

/// Whether the declaration at `first` and the later one at `second` (both `(start, end,
/// leading)`) sit directly in the same block of `code`.
///
/// Brackets: nothing between them may close the block they share (`} impl B {`, `} else {`).
/// Indentation: no line between them may dedent below them, and every statement at their own
/// indentation must itself be a declaration — an assignment between two Python `def`s runs
/// between them, and which copy it sees would change.
pub(super) fn same_block(
    path: &str,
    code: &str,
    first: (usize, usize, usize),
    second: (usize, usize, usize),
) -> bool {
    let (first_start, first_end, _) = first;
    let (second_start, _, second_leading) = second;
    if first_end > second_leading
        || second_start > code.len()
        || column(code, first_start) != column(code, second_start)
    {
        return false;
    }
    let Some(between) = code.get(first_end..second_leading) else {
        return false;
    };
    if indentation_scoped(path) {
        let indent = column(code, first_start);
        return between.lines().all(|line| {
            let trimmed = line.trim_start();
            if trimmed.is_empty() {
                return true;
            }
            let depth = line.len() - trimmed.len();
            depth > indent
                || (depth == indent
                    && ["def ", "async def ", "class ", "@"]
                        .iter()
                        .any(|head| trimmed.starts_with(head)))
        });
    }
    let mut depth = 0_i64;
    for character in between.chars() {
        match character {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// How an occurrence is reached.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Qualifier {
    /// A bare name: it resolves in the scope it is written in.
    Bare,
    /// `segment::name` or `segment.name`.
    Path(String),
    /// Reached through an expression or a path this check cannot read (`f().name`, `<T>::name`).
    Unknown,
}

/// The path segment, if any, written immediately before the name at `start`.
pub(super) fn qualifier(code: &str, start: usize) -> Qualifier {
    let before = code[..start].trim_end();
    if before.ends_with("->") {
        return Qualifier::Unknown;
    }
    let rest = if let Some(rest) = before.strip_suffix("::") {
        rest
    } else if let Some(rest) = before.strip_suffix("?.") {
        rest
    } else if let Some(rest) = before.strip_suffix('.') {
        if rest.ends_with('.') {
            // `..name` is a range or a spread, not a member access.
            return Qualifier::Bare;
        }
        rest
    } else {
        return Qualifier::Bare;
    };
    let rest = rest.trim_end();
    let segment = rest
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_alphanumeric() || *character == '_')
        .last()
        .map_or("", |(index, _)| &rest[index..]);
    if segment.is_empty() {
        Qualifier::Unknown
    } else {
        Qualifier::Path(segment.to_owned())
    }
}

/// The module name a path segment would use for `file`: its stem, or the directory of a
/// `mod.rs` / `__init__.py` / `index.js`. A crate root (`src/lib.rs`, `src/main.rs`) has none.
pub(super) fn module_name(file: &str) -> Option<String> {
    let path = Path::new(file);
    let stem = path.file_stem()?.to_str()?;
    if !["mod", "lib", "main", "__init__", "index"].contains(&stem) {
        return Some(stem.to_owned());
    }
    let parent = path.parent()?.file_name()?.to_str()?;
    (!parent.is_empty() && parent != "src").then(|| parent.to_owned())
}

/// The module a Rust `use` item imports the name from, when its head shows it plainly:
/// `use crate::g::` or `use crate::g::{other, ` give `g`. A head that leaves the path ambiguous
/// (`use crate::{other::x, `) gives [`Qualifier::Unknown`].
pub(super) fn use_module(head: &str) -> Qualifier {
    let Some(last) = head.rfind("::") else {
        return Qualifier::Unknown;
    };
    let after = head[last + 2..].trim_start();
    let plain = after.is_empty()
        || after.strip_prefix('{').is_some_and(|group| {
            group
                .chars()
                .all(|character| character.is_alphanumeric() || "_, \t\r\n".contains(character))
        });
    if !plain {
        return Qualifier::Unknown;
    }
    match qualifier(head, last + 2) {
        Qualifier::Path(segment) => Qualifier::Path(segment),
        _ => Qualifier::Unknown,
    }
}

/// A glob import that can bring another module's copy into this file under its bare name.
///
/// With `own_module_declares` — a kept copy is an item of this file's own module — Rust
/// `use super::*` / `use self::*` (the test-module idiom) bring in nothing that could shadow
/// it and do not count. Without it, `use super::*` in a child module's file imports the parent,
/// which may be the candidate's module, and counts like any other glob. Python
/// `from x import *` always counts. JavaScript has no bare-name glob.
pub(super) fn imports_a_glob(path: &str, code: &str, own_module_declares: bool) -> bool {
    if is_rust(path) {
        return code.match_indices("::*").any(|(index, _)| {
            let segment = code[..index]
                .trim_end()
                .rsplit(|character: char| !(character.is_alphanumeric() || character == '_'))
                .next()
                .unwrap_or_default();
            !own_module_declares || (segment != "super" && segment != "self")
        });
    }
    if indentation_scoped(path) {
        return code.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("from ")
                && line
                    .split_once(" import ")
                    .is_some_and(|(_, names)| names.trim_start().starts_with('*'))
        });
    }
    false
}

/// The head of the Rust `use` item the offset sits in (`use crate::g::{`), if it sits in one.
///
/// A name inside a grouped import (`use crate::g::{util, other};`) is preceded by `{` or `,`,
/// not by its path, so the path has to be read from the item's start.
pub(super) fn rust_use_head(code: &str, offset: usize) -> Option<&str> {
    let item_start = code[..offset]
        .rfind([';', '}'])
        .map_or(0, |index| index + 1);
    let mut head = code[item_start..offset].trim_start();
    while let Some(rest) = head.strip_prefix("#[") {
        let close = rest.find(']')?;
        head = rest[close + 1..].trim_start();
    }
    if let Some(rest) = head.strip_prefix("pub") {
        let rest = rest.trim_start();
        head = match rest.strip_prefix('(') {
            Some(inner) => inner[inner.find(')')? + 1..].trim_start(),
            None => rest,
        };
    }
    let after = head.strip_prefix("use")?;
    after
        .starts_with(|character: char| {
            character.is_whitespace() || character == ':' || character == '{'
        })
        .then_some(head)
}

/// Removes the blank-line gap a deleted declaration leaves, on top of
/// [`crate::declaration::removal_span`].
///
/// The gap that stays is the wider of the two the declaration sat between, so Python keeps its
/// two blank lines between top-level definitions and Rust its one. Next to a block's own bracket
/// (`{` above or `}` below), at the top of the file, or at its end, no blank line stays at all.
pub(super) fn tidy_span(path: &str, source: &str, span: (usize, usize)) -> (usize, usize) {
    let (start, end) = span;
    let at_line_start = |offset: usize| offset == 0 || source[..offset].ends_with('\n');
    if !at_line_start(start) || !(end == source.len() || at_line_start(end)) || start >= end {
        return span;
    }
    let included = usize::from(
        source[start..end]
            .lines()
            .last()
            .is_some_and(|line| line.trim().is_empty()),
    );
    let (before, above) = blank_run_before(source, start);
    let after = blank_run_after(source, end);
    let below = after.last().copied().unwrap_or(end);
    let next = source[below..].lines().find(|line| !line.trim().is_empty());
    let previous = source[..above]
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty());
    let closes = next.is_none_or(|line| line.trim_start().starts_with(['}', ')', ']']));
    let opens = previous.is_none_or(|line| {
        let line = line.trim_end();
        line.ends_with(['{', '(', '[']) || (indentation_scoped(path) && line.ends_with(':'))
    });
    if closes {
        return (above, below);
    }
    if opens {
        return (start, below);
    }
    let extra = after.len().min(before.saturating_sub(included));
    let end = if extra == 0 { end } else { after[extra - 1] };
    (start, end)
}

/// How many blank lines end right at `start`, and where the first of them begins.
fn blank_run_before(source: &str, start: usize) -> (usize, usize) {
    let mut count = 0;
    let mut cursor = start;
    while cursor > 0 {
        let line_start = source[..cursor - 1]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        if !source[line_start..cursor].trim().is_empty() {
            break;
        }
        count += 1;
        cursor = line_start;
    }
    (count, cursor)
}

/// The offsets just past each consecutive blank line that starts at `end`.
fn blank_run_after(source: &str, end: usize) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut cursor = end;
    while cursor < source.len() {
        let line_end = source[cursor..]
            .find('\n')
            .map_or(source.len(), |index| cursor + index + 1);
        if !source[cursor..line_end].trim().is_empty() {
            break;
        }
        offsets.push(line_end);
        cursor = line_end;
    }
    offsets
}

#[cfg(test)]
mod tests {
    use super::{
        Qualifier, imports_a_glob, module_name, qualifier, rust_use_head, same_block, tidy_span,
        use_module,
    };

    #[test]
    fn a_use_item_shows_its_module_only_when_the_path_is_plain() {
        assert_eq!(
            use_module("use crate::side_g::"),
            Qualifier::Path("side_g".to_owned())
        );
        assert_eq!(
            use_module("use crate::side_g::{other, "),
            Qualifier::Path("side_g".to_owned())
        );
        assert_eq!(use_module("use crate::{other::x, "), Qualifier::Unknown);
        assert_eq!(use_module("use util"), Qualifier::Unknown);
    }

    fn span_of(source: &str, needle: &str) -> (usize, usize) {
        let start = source.find(needle).expect("needle");
        (start, start + needle.len())
    }

    #[test]
    fn a_path_before_the_name_is_its_qualifier() {
        let code = "util() + crate::side_g::util() + x.util + f().util + 0..util";
        let at = |nth: usize| code.match_indices("util").nth(nth).expect("util").0;
        assert_eq!(qualifier(code, at(0)), Qualifier::Bare);
        assert_eq!(qualifier(code, at(1)), Qualifier::Path("side_g".to_owned()));
        assert_eq!(qualifier(code, at(2)), Qualifier::Path("x".to_owned()));
        assert_eq!(qualifier(code, at(3)), Qualifier::Unknown);
        assert_eq!(qualifier(code, at(4)), Qualifier::Bare);
    }

    #[test]
    fn module_names_follow_the_file_layout() {
        assert_eq!(module_name("src/side_g.rs").as_deref(), Some("side_g"));
        assert_eq!(module_name("src/g/mod.rs").as_deref(), Some("g"));
        assert_eq!(module_name("pkg/__init__.py").as_deref(), Some("pkg"));
        assert_eq!(module_name("src/lib.rs"), None);
    }

    #[test]
    fn only_a_foreign_glob_counts() {
        let tests = "mod tests {\n    use super::*;\n}\n";
        assert!(!imports_a_glob("src/a.rs", tests, true));
        assert!(imports_a_glob("src/a/tests.rs", tests, false));
        assert!(imports_a_glob("src/a.rs", "use crate::g::*;\n", true));
        assert!(imports_a_glob("a.py", "from g import *\n", true));
        assert!(!imports_a_glob("a.py", "from g import util\n", false));
    }

    #[test]
    fn a_grouped_use_item_is_read_from_its_start() {
        let code = "fn a() {}\npub(crate) use crate::g::{\n    util,\n};\n";
        let at = code.find("util").expect("util");
        assert_eq!(
            rust_use_head(code, at).map(|head| head.contains("g::")),
            Some(true)
        );
        let call = "fn a() {\n    util();\n}\n";
        assert_eq!(rust_use_head(call, call.find("util").expect("util")), None);
    }

    #[test]
    fn copies_in_one_block_share_a_scope_and_copies_in_two_do_not() {
        let source = "impl R {\n    fn t() {}\n\n    fn t() {}\n}\n\nimpl Q {\n    fn t() {}\n}\n";
        let starts = source
            .match_indices("fn t() {}")
            .map(|(at, _)| at)
            .collect::<Vec<_>>();
        let decl = |at: usize| (at, at + 9, at);
        assert!(same_block("a.rs", source, decl(starts[0]), decl(starts[1])));
        assert!(!same_block(
            "a.rs",
            source,
            decl(starts[1]),
            decl(starts[2])
        ));
        let python =
            "if a:\n    def f():\n        return 1\nelse:\n    def f():\n        return 1\n";
        let first = python.find("def f").expect("first");
        let second = python.rfind("def f").expect("second");
        let end = python.find("else").expect("else");
        assert!(!same_block(
            "a.py",
            python,
            (first, end, first),
            (second, python.len(), second)
        ));
    }

    #[test]
    fn the_wider_gap_stays_and_a_bracket_or_file_edge_keeps_none() {
        let python =
            "def a():\n    return 0\n\n\ndef b():\n    return 1\n\n\ndef c():\n    return 2\n";
        let (start, _) = span_of(python, "def b():");
        let end = python.find("def c").expect("c") - 1;
        let (from, to) = tidy_span("a.py", python, (start, end));
        let mut left = python.to_owned();
        left.replace_range(from..to, "");
        assert_eq!(left, "def a():\n    return 0\n\n\ndef c():\n    return 2\n");

        let js = "class B {\n    a() {}\n\n    b() {}\n}\n";
        let (start, _) = span_of(js, "    b() {}");
        let end = start + "    b() {}\n".len();
        let (from, to) = tidy_span("a.mjs", js, (start, end));
        let mut left = js.to_owned();
        left.replace_range(from..to, "");
        assert_eq!(left, "class B {\n    a() {}\n}\n");
    }
}
