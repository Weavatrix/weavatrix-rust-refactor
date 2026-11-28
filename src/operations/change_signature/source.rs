//! A file read and tokenized once, with the positional lookups argument surgery needs.

use super::super::signature::{List, is_code, split};
use crate::evidence::read_source;
use std::path::Path;
use weavatrix_parse::{Language, Token, TokenKind, tokenize};

/// The language families whose call sites this engine rewrites.
///
/// Each one has argument surgery whose every case is either proven or refused: positional
/// JavaScript/TypeScript, Python with keyword arguments by name, and Rust with `self` counted
/// the way the call syntax passes it. Anything else is `NOT_SUPPORTED` rather than guessed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Family {
    Script,
    Python,
    Rust,
}

impl Family {
    pub(super) fn of(path: &str) -> Option<Self> {
        let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
        match extension.as_str() {
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => Some(Self::Script),
            "py" | "pyi" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            _ => None,
        }
    }

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Script => "JavaScript/TypeScript",
            Self::Python => "Python",
            Self::Rust => "Rust",
        }
    }

    fn language(self, path: &str) -> Language {
        let extension = path
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        match self {
            Self::Script => {
                Language::from_extension(&extension).unwrap_or(if extension.contains('t') {
                    Language::TypeScript
                } else {
                    Language::JavaScript
                })
            }
            Self::Python => Language::Python,
            Self::Rust => Language::Rust,
        }
    }
}

/// One file's text and code tokens (comments and whitespace dropped, offsets kept).
pub(super) struct Source {
    pub text: String,
    pub path: String,
    pub family: Family,
    language: Language,
    pub code: Vec<Token>,
    line_starts: Vec<usize>,
    /// For each code token, the innermost bracket still open before it.
    open_before: Vec<Option<usize>>,
}

/// Operators the tokenizer splits into single characters, longest first. `>>` and `<<` stay
/// split, because a generic list closes on each `>` separately.
const OPERATORS: [&str; 31] = [
    "...", "===", "!==", "**=", "&&=", "||=", "??=", "<<=", ">>=", "::", "=>", "?.", "==", "!=",
    "<=", ">=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "&&", "||", "??", "->", "++", "--",
    ":=",
];

/// The code tokens with adjacent operator characters glued back into one token (`::`, `=>`,
/// `?.`, `+=`), and a Rust lifetime (`'a`) kept as one token.
fn glued(text: &str, family: Family, tokens: &[Token]) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.kind != TokenKind::Punctuation {
            out.push(token.clone());
            index += 1;
            continue;
        }
        let mut width = 1;
        for length in [3_usize, 2] {
            let Some(run) = tokens.get(index..index + length) else {
                continue;
            };
            let adjacent = run
                .windows(2)
                .all(|pair| pair[0].end == pair[1].start && pair[1].kind == TokenKind::Punctuation);
            let joined = run.iter().map(|part| part.text(text)).collect::<String>();
            if adjacent && OPERATORS.contains(&joined.as_str()) {
                width = length;
                break;
            }
        }
        if width == 1
            && family == Family::Rust
            && token.text(text) == "'"
            && tokens
                .get(index + 1)
                .is_some_and(|next| next.kind == TokenKind::Identifier && next.start == token.end)
        {
            width = 2;
        }
        let last = &tokens[index + width - 1];
        out.push(Token {
            kind: token.kind,
            start: token.start,
            end: last.end,
            line: token.line,
            column: token.column,
        });
        index += width;
    }
    out
}

/// For each token, the innermost `(`, `[` or `{` still open before it.
fn open_brackets(text: &str, code: &[Token]) -> Vec<Option<usize>> {
    let mut stack: Vec<usize> = Vec::new();
    let mut found = Vec::with_capacity(code.len());
    for (index, token) in code.iter().enumerate() {
        found.push(stack.last().copied());
        match token.text(text) {
            "(" | "[" | "{" => stack.push(index),
            ")" | "]" | "}" => {
                stack.pop();
            }
            _ => {}
        }
    }
    found
}

impl Source {
    /// Reads and tokenizes a repository file of a supported family.
    pub(super) fn open(root: &Path, path: &str) -> Option<Self> {
        let family = Family::of(path)?;
        let text = read_source(root, path)?;
        Some(Self::new(text, path, family))
    }

    pub(super) fn new(text: String, path: &str, family: Family) -> Self {
        let language = family.language(path);
        let code = glued(
            &text,
            family,
            &tokenize(&text, language)
                .into_iter()
                .filter(is_code)
                .collect::<Vec<_>>(),
        );
        let mut line_starts = vec![0];
        line_starts.extend(
            text.bytes()
                .enumerate()
                .filter(|(_, byte)| *byte == b'\n')
                .map(|(index, _)| index + 1),
        );
        let open_before = open_brackets(&text, &code);
        Self {
            text,
            path: path.to_owned(),
            family,
            language,
            code,
            line_starts,
            open_before,
        }
    }

    /// The same language over a fragment of this file, for code inside a template literal or
    /// an f-string, which the tokenizer keeps as one literal token.
    pub(super) fn fragment(&self, start: usize, end: usize) -> Option<Self> {
        let text = self.text.get(start..end)?.to_owned();
        let code = glued(
            &text,
            self.family,
            &tokenize(&text, self.language)
                .into_iter()
                .filter(is_code)
                .collect::<Vec<_>>(),
        );
        let open_before = open_brackets(&text, &code);
        Some(Self {
            text,
            path: self.path.clone(),
            family: self.family,
            language: self.language,
            code,
            line_starts: vec![0],
            open_before,
        })
    }

    /// The innermost bracket still open at code token `index`.
    pub(super) fn enclosing(&self, index: usize) -> Option<usize> {
        self.open_before.get(index).copied().flatten()
    }

    /// The byte offset of a 1-based line and 1-based byte column.
    pub(super) fn offset(&self, line: u32, column: u32) -> Option<usize> {
        let start = *self
            .line_starts
            .get(usize::try_from(line).ok()?.checked_sub(1)?)?;
        let offset = start + usize::try_from(column).ok()?.checked_sub(1)?;
        (offset <= self.text.len()).then_some(offset)
    }

    /// The 1-based line of a byte offset.
    pub(super) fn line_of(&self, offset: usize) -> u32 {
        let index = self.line_starts.partition_point(|start| *start <= offset);
        u32::try_from(index.max(1)).unwrap_or(u32::MAX)
    }

    /// The first byte of the line holding `offset`.
    pub(super) fn line_start(&self, offset: usize) -> usize {
        let index = self.line_starts.partition_point(|start| *start <= offset);
        self.line_starts
            .get(index.saturating_sub(1))
            .copied()
            .unwrap_or(0)
    }

    /// The index of the code token that starts exactly at `offset`.
    pub(super) fn at(&self, offset: usize) -> Option<usize> {
        let index = self.code.partition_point(|token| token.start < offset);
        self.code
            .get(index)
            .is_some_and(|token| token.start == offset)
            .then_some(index)
    }

    /// The index of the code token whose bytes contain `offset`.
    pub(super) fn containing(&self, offset: usize) -> Option<usize> {
        let index = self.code.partition_point(|token| token.end <= offset);
        self.code
            .get(index)
            .is_some_and(|token| token.start <= offset)
            .then_some(index)
    }

    /// The text of code token `index`, or `""` past either end.
    pub(super) fn text_of(&self, index: usize) -> &str {
        self.code
            .get(index)
            .map_or("", |token| token.text(&self.text))
    }

    /// Whether code token `index` exists and reads exactly `text`.
    pub(super) fn is(&self, index: usize, text: &str) -> bool {
        self.code
            .get(index)
            .is_some_and(|token| token.text(&self.text) == text)
    }

    pub(super) fn is_identifier(&self, index: usize) -> bool {
        self.code
            .get(index)
            .is_some_and(|token| token.kind == TokenKind::Identifier)
    }

    /// The `(`, `[` or `{` that the closing bracket at `close` matches.
    pub(super) fn opening(&self, close: usize) -> Option<usize> {
        let (open, shut) = match self.text_of(close) {
            ")" => ("(", ")"),
            "]" => ("[", "]"),
            "}" => ("{", "}"),
            _ => return None,
        };
        let mut depth = 0_i32;
        for index in (0..=close).rev() {
            let text = self.text_of(index);
            if text == shut {
                depth += 1;
            } else if text == open {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
        }
        None
    }

    /// The bracket that closes the one opened at `open`.
    pub(super) fn closing(&self, open: usize) -> Option<usize> {
        let (start, shut) = match self.text_of(open) {
            "(" => ("(", ")"),
            "[" => ("[", "]"),
            "{" => ("{", "}"),
            _ => return None,
        };
        let mut depth = 0_i32;
        for index in open..self.code.len() {
            let text = self.text_of(index);
            if text == start {
                depth += 1;
            } else if text == shut {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
        }
        None
    }

    /// Whether the statement ends before code token `at`: a `;`, a closing `}`, the end of the
    /// file, or (JavaScript) the next declarator after `,`; or a new line that does not continue
    /// the expression (`.m()`, `(..)`, `[..]`, an operator on the next line continues it).
    pub(super) fn ends_statement(&self, at: usize) -> bool {
        let Some(token) = self.code.get(at) else {
            return true;
        };
        let text = token.text(&self.text);
        if text == ";" || text == "}" || (text == "," && self.family == Family::Script) {
            return true;
        }
        let previous_end = at
            .checked_sub(1)
            .and_then(|previous| self.code.get(previous))
            .map_or(0, |previous| {
                previous.end.saturating_sub(1).max(previous.start)
            });
        if self.line_of(previous_end) == self.line_of(token.start) {
            return false;
        }
        let first = text.chars().next().unwrap_or(' ');
        (first.is_alphanumeric() || matches!(first, '_' | '$' | '@' | '#'))
            && !matches!(
                text,
                "as" | "in" | "instanceof" | "and" | "or" | "if" | "else" | "is" | "not" | "of"
            )
    }

    /// Past a generic argument list starting at `at` (`<T, U>`, or Rust's `::<T>`), if any.
    pub(super) fn past_generics(&self, mut at: usize) -> Option<usize> {
        if self.family == Family::Rust && self.is(at, "::") && self.is(at + 1, "<") {
            at += 1;
        }
        if !self.is(at, "<") {
            return Some(at);
        }
        let mut depth = 0_i32;
        for index in at..self.code.len().min(at + 200) {
            match self.text_of(index) {
                "<" => depth += 1,
                ">" => depth -= 1,
                ">>" => depth -= 2,
                ">>>" => depth -= 3,
                ";" | "{" | "}" | "=>" => return None,
                _ => {}
            }
            if depth <= 0 {
                return (depth == 0).then_some(index + 1);
            }
        }
        None
    }

    /// The argument or parameter list right after the name at `name`: generics are stepped
    /// over and an optional call `name?.(...)` is read as a call. `None` when no `(` follows.
    pub(super) fn list_after(&self, name: usize) -> Option<List> {
        let mut at = self.past_generics(name + 1)?;
        if self.is(at, "?.") {
            at += 1;
        } else if self.is(at, "?") && self.is(at + 1, ".") {
            at += 2;
        }
        if !self.is(at, "(") {
            return None;
        }
        split(&self.text, &self.code, at)
    }

    /// Whether a `(` (after optional generics) follows the name at `name`.
    pub(super) fn opens_call(&self, name: usize) -> bool {
        let Some(mut at) = self.past_generics(name + 1) else {
            return false;
        };
        if self.is(at, "?.") {
            at += 1;
        } else if self.is(at, "?") && self.is(at + 1, ".") {
            at += 2;
        }
        self.is(at, "(")
    }

    /// A list parsed from a fragment, moved to this file's offsets.
    pub(super) fn shifted(list: List, base: usize) -> List {
        List {
            open: list.open + base,
            close: list.close + base,
            items: list
                .items
                .into_iter()
                .map(|mut item| {
                    item.start += base;
                    item.end += base;
                    item
                })
                .collect(),
        }
    }
}
