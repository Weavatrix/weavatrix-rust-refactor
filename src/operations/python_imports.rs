//! Python `import` and `from ... import` statements, read strictly.
//!
//! A statement starts only where Python starts one: at the first code token of a logical line,
//! or after a `;` outside brackets. `raise E from err` and `yield from g` are therefore never
//! imports. A statement ends with its logical line — a newline outside brackets that no
//! backslash continues — or at a `;`. A token the grammar does not allow where it stands makes
//! the statement skipped with a reason; the reader never guesses where a statement ends, which
//! is how the old reader took the next line's `CWD` for an imported name and deleted it.
//!
//! `from __future__ import ...` is a compiler directive, not a binding: it is read and kept. A
//! statement whose line carries `# noqa` (bare or naming F401) or a pylint `unused-import`
//! disable is kept on purpose; its bindings are reported, never removed.

use super::organize_imports::{Binding, Fuel, Import, Unnamed};
use weavatrix_parse::{Token, TokenKind};

const PY_BARE: &str = "a bare import names a module that may exist for its side effects, so it \
     was not removed";
const PY_NOQA: &str = "a `# noqa` or `unused-import` comment marks the import as kept on \
     purpose, so it was not removed";
const PY_GLOB: &str = "a star import has no single name an occurrence count can prove";
const UNREAD: &str = "the import statement is not in a shape this reader understands, so it was \
     left in place";

pub(super) fn python_imports(source: &str, tokens: &[Token], fuel: &mut Fuel) -> Vec<Import> {
    let mut found = Vec::new();
    let mut index = 0;
    let mut depth = 0_usize;
    let mut at_start = true;
    let mut continued = false;
    while index < tokens.len() && fuel.step() {
        let token = &tokens[index];
        match token.kind {
            TokenKind::Newline => {
                at_start |= depth == 0 && !continued;
                continued = false;
                index += 1;
                continue;
            }
            TokenKind::Whitespace
            | TokenKind::Indent
            | TokenKind::LineComment
            | TokenKind::BlockComment => {
                index += 1;
                continue;
            }
            _ => {}
        }
        let text = token.text(source);
        if at_start
            && depth == 0
            && token.kind == TokenKind::Identifier
            && matches!(text, "import" | "from")
        {
            let (statement, next, semicolon) = statement(source, tokens, index, fuel);
            found.push(statement);
            index = next.max(index + 1);
            at_start = semicolon;
            continue;
        }
        continued = token.kind == TokenKind::Punctuation && text == "\\";
        at_start = false;
        if token.kind == TokenKind::Punctuation {
            match text {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                ";" if depth == 0 => at_start = true,
                _ => {}
            }
        }
        index += 1;
    }
    found
}

/// Walks the code tokens of one statement.
struct Cursor<'a> {
    source: &'a str,
    tokens: &'a [Token],
    at: usize,
    /// Inside a parenthesised name list, where newlines do not end the statement.
    grouped: bool,
}

impl<'a> Cursor<'a> {
    /// The index of the statement's next code token, or `None` at its end.
    fn peek(&mut self, fuel: &mut Fuel) -> Option<usize> {
        while fuel.step() {
            let token = self.tokens.get(self.at)?;
            match token.kind {
                TokenKind::Whitespace
                | TokenKind::Indent
                | TokenKind::LineComment
                | TokenKind::BlockComment => self.at += 1,
                TokenKind::Newline if self.grouped => self.at += 1,
                TokenKind::Newline => return None,
                TokenKind::Punctuation
                    if token.text(self.source) == "\\"
                        && self
                            .tokens
                            .get(self.at + 1)
                            .is_some_and(|next| next.kind == TokenKind::Newline) =>
                {
                    self.at += 2;
                }
                _ => return Some(self.at),
            }
        }
        None
    }

    /// The next code token's index, consumed.
    fn next(&mut self, fuel: &mut Fuel) -> Option<usize> {
        let index = self.peek(fuel)?;
        self.at = index + 1;
        Some(index)
    }

    fn text(&self, index: usize) -> &'a str {
        self.tokens
            .get(index)
            .map_or("", |token| token.text(self.source))
    }

    fn is_name(&self, index: usize) -> bool {
        self.tokens.get(index).is_some_and(|token| {
            token.kind == TokenKind::Identifier
                && !matches!(token.text(self.source), "as" | "import" | "from")
        })
    }

    fn token(&self, index: usize) -> Option<&'a Token> {
        self.tokens.get(index)
    }

    /// A dotted name starting at `first`, already consumed; returns the index of its last part.
    fn dotted(&mut self, first: usize, fuel: &mut Fuel) -> Result<usize, ()> {
        let mut last = first;
        while let Some(dot) = self.peek(fuel) {
            if self.text(dot) != "." {
                break;
            }
            self.at = dot + 1;
            let part = self.next(fuel).ok_or(())?;
            if !self.is_name(part) {
                return Err(());
            }
            last = part;
        }
        Ok(last)
    }

    /// One `name [as alias]` element of a from-import list, starting at `first`.
    fn element(&mut self, first: usize, fuel: &mut Fuel) -> Result<Binding, ()> {
        if !self.is_name(first) {
            return Err(());
        }
        let name = self.token(first).ok_or(())?;
        let mut local = name;
        if self.peek(fuel).is_some_and(|next| self.text(next) == "as") {
            self.at += 1;
            let alias = self.next(fuel).ok_or(())?;
            if !self.is_name(alias) {
                return Err(());
            }
            local = self.token(alias).ok_or(())?;
        }
        Ok(Binding {
            local: local.text(self.source).to_owned(),
            start: name.start,
            end: local.end,
            hold: None,
        })
    }
}

/// Reads the statement whose keyword is at `index`: the statement, the index to resume from,
/// and whether a `;` ended it (so the next token starts a statement too).
fn statement(
    source: &str,
    tokens: &[Token],
    index: usize,
    fuel: &mut Fuel,
) -> (Import, usize, bool) {
    let keyword = &tokens[index];
    let mut statement = Import::at(keyword.start, keyword.end);
    let mut cursor = Cursor {
        source,
        tokens,
        at: index + 1,
        grouped: false,
    };
    let read = if keyword.text(source) == "from" {
        from_import(&mut cursor, &mut statement, fuel)
    } else {
        plain_import(&mut cursor, &mut statement, fuel)
    };
    let ending = cursor.peek(fuel);
    if read.is_ok() && kept_on_purpose(source, tokens, index, statement.end, fuel) {
        for binding in &mut statement.named {
            binding.hold = binding.hold.or(Some(PY_NOQA));
        }
    }
    match (read, ending) {
        (Ok(()), None) => (statement, cursor.at, false),
        (Ok(()), Some(semicolon)) if cursor.text(semicolon) == ";" => {
            (statement, semicolon + 1, true)
        }
        _ => {
            statement.named.clear();
            statement.unnamed.clear();
            statement.skip = Some(UNREAD.to_owned());
            (statement, line_end(source, tokens, index, fuel), false)
        }
    }
}

/// `import a.b [as c], d`.
fn plain_import(
    cursor: &mut Cursor<'_>,
    statement: &mut Import,
    fuel: &mut Fuel,
) -> Result<(), ()> {
    loop {
        let first = cursor.next(fuel).ok_or(())?;
        if !cursor.is_name(first) {
            return Err(());
        }
        let last = cursor.dotted(first, fuel)?;
        let start = cursor.token(first).ok_or(())?.start;
        let binding = if cursor
            .peek(fuel)
            .is_some_and(|next| cursor.text(next) == "as")
        {
            cursor.at += 1;
            let alias = cursor.next(fuel).ok_or(())?;
            if !cursor.is_name(alias) {
                return Err(());
            }
            let alias = cursor.token(alias).ok_or(())?;
            Binding {
                local: alias.text(cursor.source).to_owned(),
                start,
                end: alias.end,
                hold: None,
            }
        } else {
            Binding {
                local: cursor.text(first).to_owned(),
                start,
                end: cursor.token(last).ok_or(())?.end,
                hold: Some(PY_BARE),
            }
        };
        statement.end = binding.end;
        statement.named.push(binding);
        match cursor.peek(fuel) {
            Some(comma) if cursor.text(comma) == "," => cursor.at = comma + 1,
            _ => return Ok(()),
        }
    }
}

/// Whether a comment from the statement's keyword (token `index`) to the end of the line its
/// last byte (`end`) is on marks it as kept on purpose.
fn kept_on_purpose(
    source: &str,
    tokens: &[Token],
    index: usize,
    end: usize,
    fuel: &mut Fuel,
) -> bool {
    let stop = source
        .get(end..)
        .and_then(|rest| rest.find('\n'))
        .map_or(source.len(), |offset| end + offset);
    let mut at = index;
    while let Some(token) = tokens.get(at)
        && token.start < stop
        && fuel.step()
    {
        if token.kind == TokenKind::LineComment && marks_kept(token.text(source)) {
            return true;
        }
        at += 1;
    }
    false
}

/// `# noqa`, `# noqa: F401` (alone or among other codes), or a pylint `unused-import` disable.
fn marks_kept(comment: &str) -> bool {
    let lower = comment.to_ascii_lowercase();
    if lower.contains("unused-import") || lower.contains("f401") {
        return true;
    }
    lower
        .find("noqa")
        .is_some_and(|at| !lower[at + "noqa".len()..].trim_start().starts_with(':'))
}

/// `from [.]module import a [as b], c`, `... import (a, b,)` or `... import *`.
fn from_import(cursor: &mut Cursor<'_>, statement: &mut Import, fuel: &mut Fuel) -> Result<(), ()> {
    let mut relative = false;
    let mut dots = String::new();
    let mut module = String::new();
    loop {
        let next = cursor.next(fuel).ok_or(())?;
        let text = cursor.text(next);
        if !text.is_empty() && text.chars().all(|character| character == '.') {
            relative = true;
            dots.push_str(text);
            continue;
        }
        if text == "import" && relative {
            break;
        }
        if !cursor.is_name(next) {
            return Err(());
        }
        let last = cursor.dotted(next, fuel)?;
        cursor
            .source
            .get(cursor.token(next).ok_or(())?.start..cursor.token(last).ok_or(())?.end)
            .unwrap_or_default()
            .clone_into(&mut module);
        let keyword = cursor.next(fuel).ok_or(())?;
        if cursor.text(keyword) != "import" {
            return Err(());
        }
        break;
    }
    let first = cursor.next(fuel).ok_or(())?;
    match cursor.text(first) {
        "*" => {
            statement.end = cursor.token(first).ok_or(())?.end;
            statement.unnamed.push(Unnamed {
                binding: "*".to_owned(),
                name: None,
                reason: PY_GLOB,
            });
        }
        "(" => {
            cursor.grouped = true;
            parenthesised(cursor, statement, fuel)?;
            cursor.grouped = false;
        }
        _ => {
            let mut next = first;
            loop {
                let binding = cursor.element(next, fuel)?;
                statement.end = binding.end;
                statement.named.push(binding);
                match cursor.peek(fuel) {
                    Some(comma) if cursor.text(comma) == "," => {
                        cursor.at = comma + 1;
                        next = cursor.next(fuel).ok_or(())?;
                    }
                    _ => break,
                }
            }
        }
    }
    if module == "__future__" {
        // A compiler directive: never a candidate, never reported.
        statement.named.clear();
    }
    statement.module = Some(format!("{dots}{module}"));
    Ok(())
}

/// The names of `( a, b as c, )`, the `(` already consumed.
fn parenthesised(
    cursor: &mut Cursor<'_>,
    statement: &mut Import,
    fuel: &mut Fuel,
) -> Result<(), ()> {
    loop {
        let next = cursor.next(fuel).ok_or(())?;
        if cursor.text(next) == ")" {
            if statement.named.is_empty() {
                return Err(());
            }
            statement.end = cursor.token(next).ok_or(())?.end;
            return Ok(());
        }
        let binding = cursor.element(next, fuel)?;
        statement.named.push(binding);
        let after = cursor.peek(fuel).ok_or(())?;
        match cursor.text(after) {
            "," => cursor.at = after + 1,
            ")" => {}
            _ => return Err(()),
        }
    }
}

/// The index of the newline that ends the logical line `index` is on, or the end of the tokens.
fn line_end(source: &str, tokens: &[Token], index: usize, fuel: &mut Fuel) -> usize {
    let mut depth = 0_usize;
    let mut at = index;
    while at < tokens.len() && fuel.step() {
        let token = &tokens[at];
        if token.kind == TokenKind::Newline && depth == 0 {
            return at;
        }
        if token.kind == TokenKind::Punctuation {
            match token.text(source) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        at += 1;
    }
    at
}
