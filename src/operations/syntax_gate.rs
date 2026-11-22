//! Whether source still parses after an edit.
//!
//! Rust files go through `syn`. Every other language this crate can tokenize is checked for an
//! unterminated literal or comment and for an unmatched `()`, `[]`, or `{}`; Python is also
//! checked for its block structure — an opener without an indented body, an unexpected indent,
//! a dedent onto no enclosing level — and for import statements in another language's syntax.
//! A language with no tokenizer is reported as unchecked; a plan must not claim that check ran.
//!
//! The lexical checks are a floor, not a parser: they can pass a file a compiler rejects. They
//! never fail a file the language accepts, which is what lets [`regression`] refuse an edit on
//! their word.

use blazingly_json::{Value, json};
use weavatrix_parse::{Language, Token, TokenKind, tokenize};

pub(super) enum Syntax {
    Proven,
    Unchecked,
    Refused(Value),
}

/// How thoroughly [`check`] can examine a file of a given path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckKind {
    /// A real parser accepts or rejects the file: Rust, through `syn`.
    Parsed,
    /// The tokenizer checks literals, comments and bracket balance (and, for Python, block
    /// structure). A pass is necessary, not sufficient.
    Lexical,
    /// No check runs; nothing about the file's syntax may be claimed.
    None,
}

/// Which check [`check`] runs for `path`, decided by its extension.
pub(super) fn check_kind(path: &str) -> CheckKind {
    match extension(path) {
        Some(extension) if extension.eq_ignore_ascii_case("rs") => CheckKind::Parsed,
        Some(extension) if Language::from_extension(extension).is_some() => CheckKind::Lexical,
        _ => CheckKind::None,
    }
}

fn extension(path: &str) -> Option<&str> {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
}

/// The file with `source[start..end]` replaced by `content`.
pub(super) fn rewrite(source: &str, start: usize, end: usize, content: &str) -> Option<String> {
    if start > end
        || end > source.len()
        || !source.is_char_boundary(start)
        || !source.is_char_boundary(end)
    {
        return None;
    }
    let mut rewritten = String::with_capacity(source.len() - (end - start) + content.len());
    rewritten.push_str(&source[..start]);
    rewritten.push_str(content);
    rewritten.push_str(&source[end..]);
    Some(rewritten)
}

/// Parses `source` as the language of `path`.
pub(super) fn check(path: &str, source: &str) -> Syntax {
    match diagnose(path, source) {
        Diagnosis::Proven => Syntax::Proven,
        Diagnosis::Unchecked => Syntax::Unchecked,
        Diagnosis::Broken(message) => Syntax::Refused(refusal(path, &message)),
    }
}

/// An `INVALID_PLAN` refusal when the edit breaks a file that parsed before it.
///
/// `Some` only when `before` passes [`check`] and `after` does not; the refusal names the file
/// and carries `path` and `message` fields for a caller that lists several. A file that was
/// already broken, or that no check covers, is not this edit's regression and gives `None` —
/// a caller must not read that `None` as proof the result parses.
pub(super) fn regression(path: &str, before: &str, after: &str) -> Option<Value> {
    if !matches!(diagnose(path, before), Diagnosis::Proven) {
        return None;
    }
    let Diagnosis::Broken(message) = diagnose(path, after) else {
        return None;
    };
    let mut answer = refusal(path, &message);
    if let Some(object) = answer.as_object_mut() {
        object.insert("path".to_owned(), path.into());
        object.insert("message".to_owned(), message.into());
    }
    Some(answer)
}

enum Diagnosis {
    Proven,
    Unchecked,
    Broken(String),
}

fn diagnose(path: &str, source: &str) -> Diagnosis {
    match check_kind(path) {
        CheckKind::None => Diagnosis::Unchecked,
        CheckKind::Parsed => rust_file(source),
        CheckKind::Lexical => {
            let Some(language) = extension(path).and_then(Language::from_extension) else {
                return Diagnosis::Unchecked;
            };
            match lexical_error(source, language) {
                Some(message) => Diagnosis::Broken(message),
                None => Diagnosis::Proven,
            }
        }
    }
}

/// `syn` runs on a thread of its own: its spans live in a thread-local source map that only
/// a finished thread frees, and a long-running server checks every file it ever plans.
fn rust_file(source: &str) -> Diagnosis {
    let parsed = crate::lexical::on_fresh_thread(|| {
        syn::parse_file(source).map(drop).map_err(|error| {
            let text = error.to_string();
            let start = error.span().start();
            let first = text.lines().next().unwrap_or("the file does not parse");
            if start.line > 0 {
                format!("line {}: {first}", start.line)
            } else {
                first.to_owned()
            }
        })
    });
    match parsed {
        Some(Ok(())) => Diagnosis::Proven,
        Some(Err(message)) => Diagnosis::Broken(brief(&message)),
        None => Diagnosis::Unchecked,
    }
}

fn refusal(path: &str, message: &str) -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": format!("{path}: the edit does not parse: {message}"),
    })
}

fn brief(line: &str) -> String {
    let mut short = line.chars().take(180).collect::<String>();
    if line.chars().count() > 180 {
        short.push('…');
    }
    short
}

fn lexical_error(source: &str, language: Language) -> Option<String> {
    let tokens = tokenize(source, language);
    if let Some(token) = tokens
        .iter()
        .find(|token| token.kind == TokenKind::Unterminated)
    {
        return Some(format!(
            "line {}: unterminated literal or comment",
            token.line
        ));
    }
    let mut stack = Vec::<&str>::new();
    for token in &tokens {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        let text = token.text(source);
        match text {
            "(" | "[" | "{" => stack.push(closer(text)),
            ")" | "]" | "}" if stack.pop() != Some(text) => {
                return Some(format!("line {}: unmatched '{text}'", token.line));
            }
            _ => {}
        }
    }
    if let Some(open) = stack.last() {
        return Some(format!("unclosed delimiter, expected {open}"));
    }
    if language == Language::Python {
        return python_structure(source, &tokens);
    }
    None
}

fn closer(open: &str) -> &'static str {
    match open {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        _ => "",
    }
}

// ---------------------------------------------------------------------------------------------
// Python block structure
// ---------------------------------------------------------------------------------------------

/// One logical Python line: physical lines joined by brackets, backslashes or literals.
struct LogicalLine {
    /// 1-based line of its first token.
    line: u32,
    /// Indentation of its first physical line, tabs to the next multiple of eight.
    indent: usize,
    /// Its last code token is a `:` outside every bracket.
    opens_block: bool,
    /// The first and second code tokens, for statement-shape checks.
    head: Option<(usize, Option<usize>)>,
}

/// The indentation and import-shape error of a lexically sound Python file, if any.
///
/// Comment-only and blank rows are ignored wherever they sit, and a row that continues a
/// bracket, a backslash or a multi-line string is part of the line it continues — exactly the
/// rows Python's own tokenizer does not treat as indentation.
fn python_structure(source: &str, tokens: &[Token]) -> Option<String> {
    let lines = logical_lines(source, tokens);
    let mut levels = vec![0_usize];
    let mut opener: Option<u32> = None;
    for line in &lines {
        let current = levels.last().copied().unwrap_or(0);
        if let Some(open_line) = opener {
            if line.indent <= current {
                return Some(format!(
                    "line {}: expected an indented block after line {open_line}",
                    line.line
                ));
            }
            levels.push(line.indent);
        } else if line.indent > current {
            return Some(format!("line {}: unexpected indent", line.line));
        } else if line.indent < current {
            while levels.last().is_some_and(|level| *level > line.indent) {
                levels.pop();
            }
            if levels.last() != Some(&line.indent) {
                return Some(format!(
                    "line {}: unindent does not match any outer indentation level",
                    line.line
                ));
            }
        }
        if let Some(message) = import_shape(source, tokens, line) {
            return Some(message);
        }
        opener = line.opens_block.then_some(line.line);
    }
    opener.map(|open_line| format!("expected an indented block after line {open_line}"))
}

fn logical_lines(source: &str, tokens: &[Token]) -> Vec<LogicalLine> {
    let mut lines = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let row_start = tokens[index].start;
        let mut grouping = 0_u32;
        let mut first = None;
        let mut second = None;
        let mut last = None;
        let mut continued = false;
        let mut cursor = index;
        while let Some(token) = tokens.get(cursor) {
            cursor += 1;
            match token.kind {
                TokenKind::Newline if grouping == 0 && !continued => break,
                TokenKind::Whitespace
                | TokenKind::Indent
                | TokenKind::Newline
                | TokenKind::LineComment => {
                    continued = continued && token.kind != TokenKind::Newline;
                }
                _ => {
                    let at = cursor - 1;
                    let text = token.text(source);
                    if token.kind == TokenKind::Punctuation && text == "\\" {
                        continued = true;
                        continue;
                    }
                    continued = false;
                    if token.kind == TokenKind::Punctuation {
                        match text {
                            "(" | "[" | "{" => grouping += 1,
                            ")" | "]" | "}" => grouping = grouping.saturating_sub(1),
                            _ => {}
                        }
                    }
                    if first.is_none() {
                        first = Some(at);
                    } else if second.is_none() {
                        second = Some(at);
                    }
                    last = Some((at, grouping));
                }
            }
        }
        if let Some(head) = first {
            let opens_block = last.is_some_and(|(at, depth)| {
                depth == 0
                    && tokens[at].kind == TokenKind::Punctuation
                    && tokens[at].text(source) == ":"
            });
            lines.push(LogicalLine {
                line: tokens[head].line,
                indent: python_indent(&source[row_start..tokens[head].start]),
                opens_block,
                head: Some((head, second)),
            });
        }
        index = cursor;
    }
    lines
}

/// Python's indentation width: a tab advances to the next multiple of eight.
fn python_indent(prefix: &str) -> usize {
    let mut column = 0;
    for character in prefix.chars() {
        match character {
            ' ' => column += 1,
            '\t' => column = (column / 8 + 1) * 8,
            '\u{c}' => column = 0,
            _ => break,
        }
    }
    column
}

/// `import { x } from './a'` and other import statements no Python accepts.
fn import_shape(source: &str, tokens: &[Token], line: &LogicalLine) -> Option<String> {
    let (head, second) = line.head?;
    let keyword = tokens[head].text(source);
    if tokens[head].kind != TokenKind::Identifier || !matches!(keyword, "import" | "from") {
        return None;
    }
    let Some(next) = second.map(|index| &tokens[index]) else {
        return Some(format!("line {}: '{keyword}' names no module", line.line));
    };
    let fits = match keyword {
        "import" => next.kind == TokenKind::Identifier,
        _ => next.kind == TokenKind::Identifier || next.text(source) == ".",
    };
    (!fits).then(|| {
        format!(
            "line {}: '{keyword}' is followed by '{}', which is not a module name",
            line.line,
            next.text(source)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{CheckKind, Syntax, check, check_kind, regression};

    fn refused(path: &str, source: &str) -> Option<String> {
        match check(path, source) {
            Syntax::Refused(value) => Some(
                value
                    .get("reason")
                    .and_then(|reason| reason.as_str())
                    .unwrap_or_default()
                    .to_owned(),
            ),
            Syntax::Proven => None,
            Syntax::Unchecked => Some("unchecked".to_owned()),
        }
    }

    /// Valid Python that a naive indentation check gets wrong.
    const VALID: &str = concat!(
        r#"#!/usr/bin/env python3
"""Module docstring.

  Indented text inside a docstring
not indented
"""
import os
from typing import (
    Any,
    Dict,
)
from . import sibling

CONSTANT = {
    "a": 1,
        "b": 2,
}

x = 1 + \
        2

@decorator
@other(
    arg=1,
)
class Foo(Base):
    """Doc."""

    attr: int = 0

    def method(self, a,
               b) -> Dict[str, Any]:
        if a: return b
        for i in range(3):
            # comment at its own indentation
# comment at column zero
                # comment deeper still
            if i:
                continue
            else:
                pass
        try:
            pass
        except Exception as e:  # trailing comment:
            raise
        finally:
            pass
        while False: pass
        with open("x") as f, \
             open("y") as g:
            pass
        s = """multi
line: with a colon
"""
        t = f"{a:>{b}}"
        d = {k: v for k, v in []}
        l = lambda: 0
        y = x[1:2]
        return [
            i
            for i in range(10)
        ]

    async def other(self):
        match self.attr:
            case 1:
                pass
            case _:
                pass

def tabs():
"#,
        "\treturn 1\n",
        r#"
if __name__ == "__main__":
    Foo()
"#
    );

    #[test]
    fn valid_python_passes_the_structure_check() {
        assert_eq!(refused("pkg/mod.py", VALID), None);
        assert_eq!(refused("pkg/mod.py", ""), None);
        assert_eq!(refused("pkg/mod.py", "# only a comment\n"), None);
        assert_eq!(refused("pkg/mod.py", "x = 1"), None, "no trailing newline");
        assert_eq!(
            refused("pkg/mod.py", "class A:\r\n    pass\r\n"),
            None,
            "CRLF line endings"
        );
    }

    #[test]
    fn a_deleted_def_line_leaves_an_unexpected_indent() {
        // The audit's delete_closure output: only `def users(x):` was removed.
        let broken = "import os\n\n    return x\n\ndef other():\n    pass\n";
        let reason = refused("app.py", broken).expect("refused");
        assert!(reason.contains("line 3: unexpected indent"), "{reason}");
    }

    #[test]
    fn an_opener_without_a_body_is_refused() {
        let reason = refused("app.py", "def one():\n\ndef two():\n    pass\n").expect("refused");
        assert!(
            reason.contains("expected an indented block after line 1"),
            "{reason}"
        );
        let reason = refused("app.py", "class A:\n    def m(self):\n").expect("refused");
        assert!(
            reason.contains("expected an indented block after line 2"),
            "{reason}"
        );
    }

    #[test]
    fn a_dedent_onto_no_enclosing_level_is_refused() {
        let broken = "def one():\n        x = 1\n    return x\n";
        let reason = refused("app.py", broken).expect("refused");
        assert!(
            reason.contains("line 3: unindent does not match"),
            "{reason}"
        );
    }

    #[test]
    fn a_javascript_import_in_python_is_refused() {
        // move_symbol wrote this into a Python file.
        let broken = "import { resolveTarget } from './toplevel.py';\n";
        let reason = refused("caller.py", broken).expect("refused");
        assert!(reason.contains("'import' is followed by '{'"), "{reason}");
        assert_eq!(refused("caller.py", "from .core import (a, b)\n"), None);
    }

    #[test]
    fn brackets_and_literals_are_still_checked() {
        let reason = refused("a.ts", "function f() {\n").expect("refused");
        assert!(reason.contains("unclosed delimiter"), "{reason}");
        let reason = refused("a.go", "func f() { s := \"x }\n").expect("refused");
        assert!(reason.contains("line 1"), "{reason}");
    }

    #[test]
    fn rust_is_parsed_and_its_error_names_the_line() {
        assert_eq!(refused("src/lib.rs", "pub fn one() -> u32 { 1 }\n"), None);
        let reason = refused("src/lib.rs", "pub fn one() -> u32 {\n    1 +\n}\n").expect("refused");
        assert!(
            reason.starts_with("src/lib.rs: the edit does not parse: line"),
            "{reason}"
        );
    }

    #[test]
    fn the_check_kind_follows_the_extension() {
        assert_eq!(check_kind("src/lib.rs"), CheckKind::Parsed);
        assert_eq!(check_kind("src/LIB.RS"), CheckKind::Parsed);
        assert_eq!(check_kind("app.py"), CheckKind::Lexical);
        assert_eq!(check_kind("a.ts"), CheckKind::Lexical);
        assert_eq!(check_kind("Main.kt"), CheckKind::None);
        assert_eq!(check_kind("Makefile"), CheckKind::None);
        assert!(matches!(check("Main.kt", "fun f( {"), Syntax::Unchecked));
    }

    #[test]
    fn a_regression_is_a_file_that_parsed_before_and_not_after() {
        let before = "import os\n\ndef users(x):\n    return x\n";
        let after = "import os\n\n    return x\n";
        let answer = regression("app.py", before, after).expect("regression");
        assert_eq!(
            answer.get("status").and_then(|status| status.as_str()),
            Some("INVALID_PLAN")
        );
        assert_eq!(
            answer.get("path").and_then(|path| path.as_str()),
            Some("app.py")
        );
        assert!(
            answer
                .get("message")
                .and_then(|message| message.as_str())
                .is_some_and(|message| message.contains("unexpected indent"))
        );
        assert!(regression("app.py", before, before).is_none(), "no change");
        assert!(
            regression("app.py", after, after).is_none(),
            "already broken"
        );
        assert!(
            regression("Main.kt", "fun f() {}", "fun f( {").is_none(),
            "unchecked"
        );
        assert!(regression("src/lib.rs", "fn f() {}\n", "fn f( {}\n").is_some());
    }
}
