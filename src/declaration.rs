//! The full source range of a declaration.
//!
//! Neither source of truth carries it. The graph records only the identifier — `one`, three
//! characters — and the parser's declaration span stops at the name, covering `pub fn one`. An
//! edit that means "replace this function" needs where the body ends, and getting that wrong
//! writes over whatever follows.
//!
//! So the end is found by matching the declaration's opening brace, over the tokenizer rather
//! than the raw text: a `}` inside a string literal or a comment is not a closing brace, and
//! counting characters would treat it as one. Only a brace outside every `(...)` and `[...]`
//! opens the body — a destructured parameter `({ a }) {` does not — and in TypeScript a brace
//! right after `:` is a type literal (`function f(): { x: number } {`), not the body.
//!
//! Python has no braces: its body is the indented suite after the signature's `:`, found over
//! the tokenizer so a docstring, a bracketed continuation or a comment at any indentation never
//! ends it early.
//!
//! What sits *above* a declaration matters as much as its end. Deleting `fn one` but leaving its
//! `#[inline]`, or moving a method without its `@decorator`, writes code that either does not
//! compile or silently decorates the next item. [`DeclarationRange::leading`] is where that
//! attached trivia begins.
//!
//! In JavaScript, TypeScript, Go and Swift a line break can end a field, a constant or a
//! bodyless signature that has no `;`; the next member's braces are not its body. Rust is
//! measured over tokens whose misread literals (`b"\""`, `br"\"`) a second lexer put right, so
//! a later `}` or `#[test]` is never hidden inside a phantom string.

mod lexed;
mod statement;

use lexed::{Lexed, lexed};
use weavatrix_parse::{Language, Token, TokenKind};

/// A declaration located in one file, in byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclarationRange {
    /// First byte of the attached leading trivia: decorators (`@x`, multi-line `@x(\n...\n)`),
    /// Rust outer attributes `#[...]`, C# `[Attr]` and C++ `[[attr]]`, Java/Kotlin/TS
    /// annotations, doc comments (`///`, `/** */`) and contiguous `//` or `#` comment lines
    /// directly above with no blank line between. `leading <= start`; equal to `start` when
    /// nothing is attached.
    ///
    /// An attribute or a Rust doc comment stays attached across a blank line, because the
    /// language attaches it to the next item regardless; a plain comment does not. A Python
    /// decorator or comment is attached only at the declaration's own indentation. A Rust inner
    /// attribute or doc (`#![...]`, `//!`), a shebang and a Python encoding line
    /// (`# -*- coding: utf-8 -*-`, which decides how the whole file is read) are never attached.
    pub leading: usize,
    /// First byte of the declaration, including modifiers like `pub`, `export`, `public static`
    /// or `async`, but not decorators or comments.
    pub start: usize,
    /// One past the last byte: the closing brace, or the terminating `;` (an initializer's
    /// `;` after its braces too). Where a line break ends a statement, the last token before
    /// it; a list member's `,`; the last token before the bracket that closes the scope around a
    /// one-line container's last member (`class A { x = 1 }`). For a Python block, one past the
    /// newline that ends its last body line.
    pub end: usize,
    /// Whether the end was matched to a body, or is only the signature line.
    ///
    /// `body_lines` does not widen past an unproven end. An edit may still be planned against
    /// that line; the plan is then partial, because the signature line is not a proven body.
    pub end_proven: bool,
}

/// The 1-based line range the declaration named `name` occupies, body included.
///
/// The graph records a symbol's span as its declaration line alone, so a caller that asks it
/// "where does `run` reference this?" is told line 3 while the call sits on line 4. Anything
/// looking for a reference *inside* a symbol has to widen that span to the body, which is what
/// this does — and it refuses to widen past an end it could not prove, since guessing there
/// would sweep in whatever follows the function.
#[must_use]
pub fn body_lines(source: &str, path: &str, name: &str, line: u32) -> (u32, u32) {
    let Some(range) = locate(source, path, name, line).filter(|range| range.end_proven) else {
        return (line, line);
    };
    let line_of = |offset: usize| {
        u32::try_from(source[..offset.min(source.len())].matches('\n').count() + 1)
            .unwrap_or(u32::MAX)
    };
    let start = line_of(range.start);
    (start, line_of(range.end).max(start))
}

/// Finds the declaration named `name` whose signature begins on `line`.
///
/// The line disambiguates same-named declarations in one file, which is why it is required
/// rather than taking the first match. When the parser records no declaration of that name on
/// `line`, one of its declarations of that name is taken only when its signature reaches
/// `line` — `pub fn` above, `j()` on the graph's line — and no other one's does. Otherwise the
/// range starts at the code on `line` that names it, or nowhere: a `const fn new` the parser
/// does not record under its name is never measured as the `fn new` of another `impl`.
///
/// A proven range never ends before the name it was measured for. A parser declaration whose
/// name span holds a `,` outside every bracket, or that measures to an end before its own name,
/// is not one declaration: an enum body `ALPHA, BETA, GAMMA` recorded once, as `GAMMA` on
/// `ALPHA`'s line. Measuring from its start measures `ALPHA`, or all three, so it is never
/// taken; neither is the code on `line` when what starts there ends before the name.
#[must_use]
pub fn locate(source: &str, path: &str, name: &str, line: u32) -> Option<DeclarationRange> {
    let language = language_of(path);
    let lexed = language.map(|language| lexed(source, language));
    // The declaration measured from `start`, unless its proven end falls short of `name_end`.
    let measure_to = |start: usize, name_end: usize| {
        let measured = measure(source, language, lexed.as_ref(), start);
        (!measured.range.end_proven || measured.range.end >= name_end).then_some(measured)
    };
    let declarations = weavatrix_parse::extract_path(path, source)
        .map(|facts| facts.declarations)
        .unwrap_or_default();
    let named = declarations.iter().filter(|candidate| {
        candidate.name == name
            && lexed.as_ref().is_none_or(|lexed| {
                !names_a_list(
                    source,
                    &lexed.tokens,
                    candidate.span.start,
                    candidate.span.end,
                )
            })
    });
    if let Some(on_line) = named
        .clone()
        .filter(|candidate| candidate.span.line == line)
        .find_map(|candidate| measure_to(candidate.span.start, candidate.span.end))
    {
        return Some(on_line.range);
    }
    let mut reaching = named
        .filter_map(|candidate| measure_to(candidate.span.start, candidate.span.end))
        .filter(|measured| measured.reaches(source, line));
    if let (Some(only), None) = (reaching.next(), reaching.next()) {
        return Some(only.range);
    }
    let tokens = lexed.as_ref().map(|lexed| lexed.tokens.as_slice());
    let (start, name_end) = line_names(source, language.zip(tokens), line, name)?;
    measure_to(start, name_end).map(|measured| measured.range)
}

/// The range of the declaration that begins at byte `start`, which the caller located itself,
/// or `None` when `start` is not a character boundary inside `source`.
///
/// [`locate`] starts where the parser's span does, widened over the qualifiers it leaves out
/// (`pub(crate) extern "C"` before `fn`). A caller that knows a start of its own passes it
/// here, so the end and the attached leading trivia are measured from there.
#[must_use]
pub fn range_from(source: &str, path: &str, start: usize) -> Option<DeclarationRange> {
    (start <= source.len() && source.is_char_boundary(start)).then(|| range_at(source, path, start))
}

/// The byte range of a declaration's body *contents*, or `None` when it is not proven.
///
/// For a brace language this is everything strictly between the body's `{` and its matching
/// `}`. For Python it is the suite after the signature's `:` — from the byte after the colon
/// through `range.end`, so a one-line body (`def f(): return 1`) is covered too. A declaration
/// without a body (`fn f();`, `const X = 1;`), an unproven end, or a range that no longer
/// matches the source gives `None`: replacing "the body" there would replace something else.
#[must_use]
pub fn body_range(source: &str, path: &str, range: &DeclarationRange) -> Option<(usize, usize)> {
    if !range.end_proven || range.end > source.len() || range.start >= range.end {
        return None;
    }
    let language = language_of(path);
    let lexed = language.map(|language| lexed(source, language));
    if lexed.as_ref().is_some_and(|lexed| !lexed.trusted) {
        return None;
    }
    let tokens = lexed.as_ref().map(|lexed| lexed.tokens.as_slice());
    if language == Some(Language::Python) {
        let block = python_block(source, tokens?, range.start)?;
        return (block.end == range.end).then_some((block.colon + 1, block.end));
    }
    if language.is_some_and(|language| language.syntax().significant_indentation) {
        return None;
    }
    let bounds = language
        .zip(tokens)
        .and_then(|(language, tokens)| declaration_bounds(source, tokens, language, range.start))
        .or_else(|| raw_brace_bounds(source, range.start))?;
    let (open, close) = (bounds.open?, bounds.close?);
    (bounds.end == range.end && source.as_bytes().get(close) == Some(&b'}') && open < close)
        .then_some((open + 1, close))
}

/// The bytes to remove when the declaration is deleted outright, or `None` when its end is not
/// proven.
///
/// The span runs from the attached leading trivia ([`DeclarationRange::leading`]: attributes,
/// decorators, doc comments) through the end, widened to whole lines: back over the indentation
/// before `leading`, and forward over trailing spaces and the newline when nothing else follows
/// on that line. When the removed lines sit between two blank lines (or at the top of the file
/// above a blank line), one blank line goes too, so a deletion leaves no double gap. Line
/// endings are kept whole, so a CRLF file never keeps a stray `\r`.
///
/// A span never reaches above its own leading line, only below it, so the spans of two
/// adjacent declarations never overlap and several deletions in one file compose. The price is
/// that deleting the last item of a file can leave one trailing blank line.
///
/// A declaration that shares a line with other code (`fn a() {} fn b() {}`) is not widened to
/// whole lines, which would delete its neighbour: the span is the declaration plus the blanks
/// separating it from that code, and the line break stays. The blanks between two items on one
/// line go with the first of them: after code that may end a declaration (`}` or `;`), a span
/// starts at its own leading byte, so the spans of `a` and `b` never share a byte. Deleting
/// only the last item of such a line can leave a trailing blank on it.
///
/// Deleting from `start` instead leaves `#[test]` or `@decorator` stranded on the next item,
/// and deleting a declaration whose end is only the signature line leaves its body behind —
/// both write code that does not parse, which is why an unproven end gives `None`.
#[must_use]
pub fn removal_span(source: &str, range: &DeclarationRange) -> Option<(usize, usize)> {
    if !range.end_proven
        || range.end > source.len()
        || range.leading > range.start
        || range.start >= range.end
        || !source.is_char_boundary(range.leading)
        || !source.is_char_boundary(range.end)
    {
        return None;
    }
    let line_start = source[..range.leading]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let before = &source[line_start..range.leading];
    let rest = &source[range.end..];
    let line_break = rest.find('\n');
    let rest_of_line = &rest[..line_break.unwrap_or(rest.len())];
    // A Python block already ends past its last newline.
    let block_end = source[..range.end].ends_with('\n');
    let shared_start = !before.trim().is_empty();
    let shared_end = !block_end && !rest_of_line.trim().is_empty();
    // Code before the declaration on its first line stays, with the line break; the blanks
    // between that code and the declaration go, unless that code may be a declaration whose own
    // span takes them. Code after it on its last line stays, with the indentation; the blanks
    // before that code go. A Python block is never preceded on its line by another declaration.
    let code_before = before.trim_end();
    let neighbour_takes_blanks = !block_end && code_before.ends_with(['}', ';']);
    let start = match (shared_start, shared_end) {
        (true, _) if neighbour_takes_blanks => range.leading,
        (true, _) => line_start + code_before.len(),
        (false, true) => range.leading,
        (false, false) => line_start,
    };
    let mut end = if block_end && shared_start {
        // The line break belongs to the code that stays before the declaration.
        let kept = &source[..range.end];
        let kept = kept.strip_suffix('\n').unwrap_or(kept);
        kept.strip_suffix('\r').unwrap_or(kept).len()
    } else if block_end {
        range.end
    } else if shared_end {
        range.end + (rest_of_line.len() - rest_of_line.trim_start().len())
    } else if shared_start {
        range.end + rest_of_line.trim_end_matches('\r').len()
    } else {
        line_break.map_or(source.len(), |index| range.end + index + 1)
    };
    let whole_lines = start == line_start && (end == source.len() || source[..end].ends_with('\n'));
    if whole_lines {
        let previous_blank = start == 0
            || source[..start - 1]
                .rsplit('\n')
                .next()
                .is_some_and(|line| line.trim().is_empty());
        let next = &source[end..];
        if previous_blank
            && let Some(index) = next
                .find('\n')
                .filter(|index| next[..*index].trim().is_empty())
        {
            end += index + 1;
        }
    }
    Some((start, end))
}

fn language_of(path: &str) -> Option<Language> {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(Language::from_extension)
}

/// The declaration named on `line`, even when the parser did not record it.
///
/// The graph already names the line. A missing parser record starts the range there, and the end
/// is still matched, so a brace-less or partially parsed declaration is edited instead of refused.
fn fallback_start(source: &str, line: u32) -> Option<usize> {
    let index = usize::try_from(line.saturating_sub(1)).ok()?;
    let mut offset = 0_usize;
    for (number, row) in source.split('\n').enumerate() {
        if number == index {
            return Some(offset);
        }
        offset = offset.saturating_add(row.len()).saturating_add(1);
    }
    None
}

/// A range whose end is matched, or the signature line when matching cannot see a body.
fn range_at(source: &str, path: &str, parsed_start: usize) -> DeclarationRange {
    let language = language_of(path);
    let lexed = language.map(|language| lexed(source, language));
    measure(source, language, lexed.as_ref(), parsed_start).range
}

/// A measured declaration and where its signature ends.
struct Measured {
    range: DeclarationRange,
    /// The body's opening `{` or Python's `:`, or the end when there is no body.
    header_end: usize,
}

impl Measured {
    /// Whether `line` lies between the declaration's attached trivia and the line its body
    /// opens on: the lines a graph may name it by. A container never reaches its members' lines.
    fn reaches(&self, source: &str, line: u32) -> bool {
        let line_of = |offset: usize| {
            u32::try_from(source[..offset.min(source.len())].matches('\n').count() + 1)
                .unwrap_or(u32::MAX)
        };
        (line_of(self.range.leading)..=line_of(self.header_end)).contains(&line)
    }
}

fn measure(
    source: &str,
    language: Option<Language>,
    lexed: Option<&Lexed>,
    parsed_start: usize,
) -> Measured {
    let tokens = lexed.map(|lexed| lexed.tokens.as_slice());
    let (start, leading) = match (language, tokens) {
        (Some(language), Some(tokens)) => {
            let start = with_modifiers(source, tokens, language, parsed_start);
            (start, attached_leading(source, tokens, language, start))
        }
        _ => (parsed_start, parsed_start),
    };
    // Tokens a second lexer could not put right prove no end.
    let matched = matched_end(source, language, tokens, start)
        .filter(|_| lexed.is_none_or(|lexed| lexed.trusted));
    if let Some((end, open)) = matched {
        return Measured {
            range: DeclarationRange {
                leading,
                start,
                end,
                end_proven: true,
            },
            header_end: open.unwrap_or(end),
        };
    }
    let end = signature_line_end(source, start).unwrap_or_else(|| declaration_floor(source, start));
    Measured {
        range: DeclarationRange {
            leading,
            start,
            end,
            end_proven: false,
        },
        header_end: end,
    }
}

fn declaration_floor(source: &str, start: usize) -> usize {
    source
        .get(start..)
        .map_or(start, |rest| start + rest.find('\n').unwrap_or(rest.len()))
}

/// Whether the parser's span `start..end` — a declaration's modifiers and name — holds a `,`
/// outside every bracket, so it spans a list of members rather than one declaration.
fn names_a_list(source: &str, tokens: &[Token], start: usize, end: usize) -> bool {
    let first = tokens.partition_point(|token| token.end <= start);
    let mut depth = 0_u32;
    for token in tokens[first..].iter().take_while(|token| token.start < end) {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        match token.text(source) {
            "(" | "[" | "{" | "<" => depth += 1,
            ")" | "]" | "}" | ">" => depth = depth.saturating_sub(1),
            "," if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

/// Where the declaration named `name` on `line` starts, when the parser recorded none there.
///
/// The code that names it starts after whatever ends the statement before it on that line (`;`,
/// `{`, `}`), not at the line's first byte: `fn keep() {} const fn gone() {}` is two items, and
/// measuring `gone` from the line start would measure `keep`. Indentation is never part of it,
/// and neither is a Rust attribute in front of it, which is attached trivia. A language without
/// a tokenizer starts at the first code of the line that holds the word.
///
/// Returns the start and the end of the name, which a proven range must reach.
fn line_names(
    source: &str,
    lexed: Option<(Language, &[Token])>,
    line: u32,
    name: &str,
) -> Option<(usize, usize)> {
    let offset = fallback_start(source, line)?;
    let row = source[offset..].split('\n').next().unwrap_or("");
    if let Some((language, tokens)) = lexed
        && let Some(index) = tokens.iter().position(|token| {
            token.line == line && token.kind == TokenKind::Identifier && token.text(source) == name
        })
    {
        return Some((
            statement_start(source, tokens, language, index),
            tokens[index].end,
        ));
    }
    let start = offset + (row.len() - row.trim_start().len());
    contains_word(row, name).then_some((start, start))
}

/// The first token of the statement on the line of token `index`, which names the declaration.
fn statement_start(source: &str, tokens: &[Token], language: Language, index: usize) -> usize {
    let mut first = index;
    let mut cursor = index;
    while let Some(previous) = cursor.checked_sub(1) {
        let token = &tokens[previous];
        let text = token.text(source);
        match token.kind {
            TokenKind::Whitespace | TokenKind::Indent => {}
            TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment => break,
            TokenKind::Punctuation if matches!(text, ";" | "{" | "}") => break,
            // Before the name, a Rust `]` only ever closes an attribute.
            TokenKind::Punctuation if language == Language::Rust && text == "]" => break,
            _ => first = previous,
        }
        cursor = previous;
    }
    tokens[first].start
}

fn contains_word(line: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut from = 0_usize;
    while let Some(found) = line[from..].find(name) {
        let start = from + found;
        let end = start + name.len();
        from = start + 1;
        let before = line[..start].chars().next_back();
        let after = line.get(end..).and_then(|rest| rest.chars().next());
        let boundary = |character: Option<char>| {
            character.is_none_or(|character| !character.is_alphanumeric() && character != '_')
        };
        if boundary(before) && boundary(after) {
            return true;
        }
    }
    false
}

/// A body end that was actually matched, and where the body opens (the `{`, or Python's `:`).
/// The signature line is not a match.
fn matched_end(
    source: &str,
    language: Option<Language>,
    tokens: Option<&[Token]>,
    start: usize,
) -> Option<(usize, Option<usize>)> {
    match (language, tokens) {
        (Some(Language::Python), Some(tokens)) => {
            python_block(source, tokens, start).map(|block| (block.end, Some(block.colon)))
        }
        (Some(language), _) if language.syntax().significant_indentation => {
            indent_block_end(source, start).map(|end| (end, None))
        }
        (Some(language), Some(tokens)) => declaration_bounds(source, tokens, language, start)
            .or_else(|| raw_brace_bounds(source, start))
            .map(|bounds| (bounds.end, bounds.open)),
        _ => raw_brace_bounds(source, start).map(|bounds| (bounds.end, bounds.open)),
    }
}

/// The exclusive end of an indented body by indentation alone, for YAML and prose, which have
/// no `:`-terminated signatures for [`python_block`] to anchor on.
fn indent_block_end(source: &str, start: usize) -> Option<usize> {
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let base = indent_width(source[line_start..].split('\n').next().unwrap_or(""));
    let mut offset = signature_line_end(source, start)?;
    if source.as_bytes().get(offset) == Some(&b'\n') {
        offset += 1;
    }
    let mut end = None;
    while offset < source.len() {
        let row = source[offset..].split('\n').next().unwrap_or("");
        let next = offset + row.len() + usize::from(offset + row.len() < source.len());
        if row.trim().is_empty() {
            offset = next;
            continue;
        }
        if indent_width(row) > base {
            end = Some(next.min(source.len()));
            offset = next;
            continue;
        }
        break;
    }
    end
}

fn signature_line_end(source: &str, start: usize) -> Option<usize> {
    let rest = source.get(start..)?;
    Some(start + rest.find('\n').unwrap_or(rest.len()))
}

/// Where a declaration's body opens and closes, if it has one, and where the declaration ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bounds {
    /// The body's opening `{`; `None` for a declaration ended by `;`, `,` or a line break.
    open: Option<usize>,
    /// The `}` matching `open`. An initializer ends after it: `const X = { ... };`.
    close: Option<usize>,
    end: usize,
}

/// Matches `{` `}` over the raw text, skipping strings and comments.
fn raw_brace_bounds(source: &str, start: usize) -> Option<Bounds> {
    let text = source.get(start..)?;
    let mut depth = 0_i32;
    let mut grouping = 0_i32;
    let mut open = None;
    let mut chars = text.char_indices().peekable();
    while let Some((offset, character)) = chars.next() {
        match character {
            '/' if chars.peek().is_some_and(|(_, next)| *next == '/') => {
                chars.next();
                while chars.peek().is_some_and(|(_, next)| *next != '\n') {
                    chars.next();
                }
            }
            '/' if chars.peek().is_some_and(|(_, next)| *next == '*') => {
                chars.next();
                while let Some((_, current)) = chars.next() {
                    if current == '*' && chars.peek().is_some_and(|(_, next)| *next == '/') {
                        chars.next();
                        break;
                    }
                }
            }
            '"' | '\'' | '`' => skip_raw_string(&mut chars, character),
            '(' | '[' if open.is_none() => grouping += 1,
            ')' | ']' if open.is_none() => grouping = (grouping - 1).max(0),
            '{' if open.is_some() => depth += 1,
            '{' if grouping == 0 => {
                depth = 1;
                open = Some(start + offset);
            }
            '}' if open.is_some() => {
                depth -= 1;
                if depth == 0 {
                    return Some(Bounds {
                        open,
                        close: Some(start + offset),
                        end: start + offset + character.len_utf8(),
                    });
                }
            }
            ';' if open.is_none() && grouping == 0 => {
                return Some(Bounds {
                    open: None,
                    close: None,
                    end: start + offset + character.len_utf8(),
                });
            }
            _ => {}
        }
    }
    None
}

fn skip_raw_string(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>, quote: char) {
    let mut escaped = false;
    for (_, character) in chars.by_ref() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if character == quote {
            break;
        }
    }
}

/// The offset one past whatever ends the declaration starting at `start`, and its body brace.
///
/// A braced declaration ends at the brace matching its body's; a declaration without a body
/// ends at a `;` outside every bracket. An initializer's braces (`= { a: 1 }`, Rust's
/// `= Foo { a: 1 }`) are its body, and the `;` after them still ends it. Where a line break can
/// end a statement it ends a declaration that has no body ([`statement`]), and a `,` ends a list
/// member (`A = 1,`, an enum constant `ALPHA,`). An arrow function's body completes its
/// initializer: no line after it continues the expression. A closing bracket that no bracket of
/// the declaration opened closes the
/// scope around it, so the declaration ends before it. Returns `None` when nothing ends it — a
/// file that ends mid-declaration — so the caller knows the end is unproven rather than being
/// handed a plausible guess.
fn declaration_bounds(
    source: &str,
    tokens: &[Token],
    language: Language,
    start: usize,
) -> Option<Bounds> {
    let first = tokens.partition_point(|token| token.end <= start);
    let mut matcher = Matcher::new(source, tokens, language, first);
    for index in first..tokens.len() {
        if let Some(bounds) = matcher.step(index) {
            return Some(bounds);
        }
    }
    matcher.at_end_of_file()
}

/// Whether an `=` begins an initializer that runs on past its braces to its `;`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Initializer {
    /// Not in this declaration: a C++ `template<typename T = int>` is no initializer.
    Never,
    /// Possible, and not seen yet.
    Possible,
    /// Seen before any body opened.
    Assigned,
}

/// The state of [`declaration_bounds`] between tokens.
struct Matcher<'a> {
    source: &'a str,
    tokens: &'a [Token],
    language: Language,
    initializer: Initializer,
    /// A list member, which a `,` ends.
    member: bool,
    /// A type alias, whose `=` leads a type rather than an expression.
    type_alias: bool,
    grouping: u32,
    angle: u32,
    type_literal: u32,
    /// Open `?` of conditional expressions in an initializer, outside every bracket.
    ternary: u32,
    /// The `:` that last closed one of them: a `{` right after it is an object, not a type.
    ternary_colon: Option<usize>,
    /// The body is an arrow function's (`= () => { ... }`): once it closes, nothing on the next
    /// line continues the initializer, since an arrow function is never an operand.
    arrow_body: bool,
    depth: u32,
    open: Option<usize>,
    close: Option<usize>,
    /// The previous code token.
    previous: Option<&'a Token>,
    /// The previous token that is neither layout nor a comment, literals included, and whether
    /// it is a `>` that closed a type argument list.
    last: Option<(&'a Token, bool)>,
}

impl<'a> Matcher<'a> {
    fn new(source: &'a str, tokens: &'a [Token], language: Language, first: usize) -> Self {
        let line_breaks = statement::line_break_ends(language);
        let initialised = line_breaks
            || (language == Language::Rust && statement::rust_value_item(source, tokens, first));
        Self {
            source,
            tokens,
            language,
            initializer: if initialised {
                Initializer::Possible
            } else {
                Initializer::Never
            },
            member: if line_breaks {
                statement::member_led(source, tokens, first)
            } else {
                statement::bare_member(source, tokens, first)
            },
            type_alias: line_breaks && statement::type_alias(source, tokens, first),
            grouping: 0,
            angle: 0,
            type_literal: 0,
            ternary: 0,
            ternary_colon: None,
            arrow_body: false,
            depth: 0,
            open: None,
            close: None,
            previous: None,
            last: None,
        }
    }

    /// TypeScript or JavaScript: `<...>` and `: { ... }` are types.
    fn typed(&self) -> bool {
        matches!(self.language, Language::TypeScript | Language::JavaScript)
    }

    fn assigned(&self) -> bool {
        self.initializer == Initializer::Assigned
    }

    /// Whether the code being matched is an expression: an initializer after `=`, which a type
    /// alias's `=` does not begin, and which an arrow function's closed body completes.
    fn expression(&self) -> bool {
        self.assigned() && !self.type_alias && !(self.arrow_body && self.close.is_some())
    }

    /// Whether `prior`, the code token before a body's `{`, is the `>` of an arrow `=>`.
    fn after_arrow(&self, prior: Option<&Token>) -> bool {
        self.typed()
            && prior.is_some_and(|prior| {
                let at = self
                    .tokens
                    .partition_point(|token| token.start < prior.start);
                prior.text(self.source) == ">"
                    && at
                        .checked_sub(1)
                        .and_then(|before| self.tokens.get(before))
                        .is_some_and(|before| {
                            before.end == prior.start && before.text(self.source) == "="
                        })
            })
    }

    fn ended(&self, end: usize) -> Bounds {
        Bounds {
            open: self.open,
            close: self.close,
            end,
        }
    }

    fn in_body(&self) -> bool {
        self.open.is_some() && self.close.is_none()
    }

    fn step(&mut self, index: usize) -> Option<Bounds> {
        let token = &self.tokens[index];
        match token.kind {
            TokenKind::Newline => return self.line_break(index),
            TokenKind::Whitespace
            | TokenKind::Indent
            | TokenKind::LineComment
            | TokenKind::BlockComment => return None,
            _ => {}
        }
        let before = self.last.map(|(last, _)| last);
        self.last = Some((token, false));
        if !is_code(token) {
            return None;
        }
        let prior = self.previous;
        self.previous = Some(token);
        if token.kind != TokenKind::Punctuation {
            return None;
        }
        let text = token.text(self.source);
        if self.in_body() {
            return self.body_token(token, text);
        }
        if self.type_literal > 0 {
            match text {
                "{" => self.type_literal += 1,
                "}" => self.type_literal -= 1,
                _ => {}
            }
            return None;
        }
        // A closing bracket no opening one of this declaration matches closes the scope around
        // it: the last member of `class A { x = 1 }` or `struct P { x: u8 }` ends before it.
        let unmatched = match text {
            ")" | "]" => self.grouping == 0,
            "}" => self.grouping == 0 && self.angle == 0,
            _ => false,
        };
        if unmatched && let Some(before) = before {
            return Some(self.ended(before.end));
        }
        self.outer_token(index, text, prior)
    }

    /// A token inside the body: only braces count, until the one that closes it.
    fn body_token(&mut self, token: &Token, text: &str) -> Option<Bounds> {
        match text {
            "{" => self.depth += 1,
            "}" => {
                self.depth -= 1;
                if self.depth == 0 {
                    self.close = Some(token.start);
                    // An initializer goes on to its `;` or line break.
                    if !self.assigned() {
                        return Some(self.ended(token.end));
                    }
                }
            }
            _ => {}
        }
        None
    }

    /// A token outside every body and type literal.
    fn outer_token(&mut self, index: usize, text: &str, prior: Option<&Token>) -> Option<Bounds> {
        let token = &self.tokens[index];
        let follows = prior.map(|prior| prior.text(self.source));
        let adjacent = prior.is_some_and(|prior| prior.end == token.start);
        let after_body = self.close.is_some();
        let flat = self.grouping == 0 && self.angle == 0;
        let typed = self.typed();
        match text {
            "(" | "[" => self.grouping += 1,
            ")" | "]" => self.grouping = self.grouping.saturating_sub(1),
            // After an initializer's body, braces are an expression: `{ a } : { b }`.
            "{" if after_body => self.grouping += 1,
            "}" if after_body => self.grouping = self.grouping.saturating_sub(1),
            // In an expression `<` compares unless it plainly opens type arguments.
            "<" if typed
                && self.grouping == 0
                && (!self.expression()
                    || statement::opens_type_arguments(self.source, self.tokens, index)) =>
            {
                self.angle += 1;
            }
            // `=>` and `->` are arrows, not the end of a type argument list.
            ">" if typed
                && self.grouping == 0
                && !(adjacent && matches!(follows, Some("=" | "-"))) =>
            {
                self.last = Some((token, self.angle > 0));
                self.angle = self.angle.saturating_sub(1);
            }
            "?" if flat && self.expression() && self.conditional(index) => self.ternary += 1,
            ":" if flat && self.ternary > 0 => {
                self.ternary -= 1;
                self.ternary_colon = Some(token.start);
            }
            "{" if flat => {
                // A `{` after `:` is a type literal — a return type `(): { a: number } =>`, an
                // annotation `x: { a: number }` — unless that `:` is a conditional's.
                let branch = prior.is_some_and(|prior| Some(prior.start) == self.ternary_colon);
                if typed && follows == Some(":") && !branch {
                    self.type_literal = 1;
                } else {
                    self.arrow_body = self.after_arrow(prior);
                    self.open = Some(token.start);
                    self.depth = 1;
                }
            }
            ";" if flat => return Some(self.ended(token.end)),
            "," if flat && self.member => return Some(self.ended(token.end)),
            "=" if flat
                && self.initializer == Initializer::Possible
                && !after_body
                && statement::is_assignment(self.source, self.tokens, index) =>
            {
                self.initializer = Initializer::Assigned;
            }
            _ => {}
        }
        None
    }

    /// Whether the `?` at token `index` opens a conditional expression, not `?.` or `??`.
    fn conditional(&self, index: usize) -> bool {
        let token = &self.tokens[index];
        let glued = |other: Option<&Token>| {
            other.is_some_and(|other| {
                (other.end == token.start || other.start == token.end)
                    && matches!(other.text(self.source), "?" | ".")
            })
        };
        !glued(
            index
                .checked_sub(1)
                .and_then(|before| self.tokens.get(before)),
        ) && !glued(self.tokens.get(index + 1))
    }

    /// A line break ends a statement when nothing before it is open, the last token can end one,
    /// and the next line does not continue it.
    fn line_break(&self, index: usize) -> Option<Bounds> {
        let (last, closed_angle) = self.last.filter(|_| self.statement_may_end())?;
        (statement::can_end(self.source, last, closed_angle, self.language)
            && !statement::continues(
                self.source,
                self.tokens,
                index + 1,
                self.language,
                self.expression(),
            ))
        .then(|| self.ended(last.end))
    }

    /// The end of the file ends a statement as a line break with nothing after it would.
    fn at_end_of_file(&self) -> Option<Bounds> {
        let (last, closed_angle) = self.last.filter(|_| self.statement_may_end())?;
        statement::can_end(self.source, last, closed_angle, self.language)
            .then(|| self.ended(last.end))
    }

    /// Whether a line break can end the declaration here: nothing is open.
    fn statement_may_end(&self) -> bool {
        statement::line_break_ends(self.language)
            && !self.in_body()
            && self.grouping == 0
            && self.angle == 0
            && self.type_literal == 0
    }
}

/// Whether a token can carry a real brace. Strings and comments cannot.
fn is_code(token: &Token) -> bool {
    !matches!(
        token.kind,
        TokenKind::String
            | TokenKind::LineComment
            | TokenKind::BlockComment
            | TokenKind::Regex
            | TokenKind::Unterminated
    )
}

fn is_layout(token: &Token) -> bool {
    matches!(
        token.kind,
        TokenKind::Whitespace | TokenKind::Newline | TokenKind::Indent
    )
}

// ---------------------------------------------------------------------------------------------
// Python blocks
// ---------------------------------------------------------------------------------------------

/// A Python block: the signature's `:` and one past the newline that ends the last body line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Block {
    colon: usize,
    end: usize,
}

/// The block a Python declaration starting at `start` owns, over the tokenizer.
///
/// The signature may span lines inside brackets or after a backslash; it ends at the first `:`
/// outside every bracket. Code after that colon on the same logical line is a one-line body.
/// Otherwise every following logical line indented deeper than the declaration belongs to it;
/// a row that starts inside a multi-line string or an open bracket, or after a backslash, is a
/// continuation and never ends the block, and a comment-only row at any indentation neither
/// ends nor extends it. An unterminated literal makes the block unprovable.
fn python_block(source: &str, tokens: &[Token], start: usize) -> Option<Block> {
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let base = indent_width(source[line_start..].split('\n').next().unwrap_or(""));
    let first = tokens.iter().position(|token| token.end > start)?;
    // The signature: find its `:` before the logical line ends.
    let mut grouping = 0_u32;
    let mut index = first;
    let colon = loop {
        let token = tokens.get(index)?;
        match token.kind {
            TokenKind::Unterminated => return None,
            TokenKind::Newline if grouping == 0 && !continued(source, tokens, index) => {
                return None;
            }
            TokenKind::Punctuation => match token.text(source) {
                "(" | "[" | "{" => grouping += 1,
                ")" | "]" | "}" => grouping = grouping.saturating_sub(1),
                ":" if grouping == 0 => break index,
                _ => {}
            },
            _ => {}
        }
        index += 1;
    };
    let colon_offset = tokens[colon].start;
    // A one-line body: code after the colon on the same logical line.
    let (line_end, has_code) = logical_line(source, tokens, colon + 1)?;
    if has_code {
        return Some(Block {
            colon: colon_offset,
            end: line_end.1,
        });
    }
    let mut cursor = line_end.0;
    let mut end = None;
    while cursor < tokens.len() {
        let row_start = tokens[cursor].start;
        let mut lead = cursor;
        while tokens
            .get(lead)
            .is_some_and(|token| matches!(token.kind, TokenKind::Indent | TokenKind::Whitespace))
        {
            lead += 1;
        }
        let Some(head) = tokens.get(lead) else {
            break;
        };
        if head.kind == TokenKind::Newline {
            cursor = lead + 1;
            continue;
        }
        let comment_only = head.kind == TokenKind::LineComment
            && tokens
                .get(lead + 1)
                .is_none_or(|next| next.kind == TokenKind::Newline);
        if comment_only {
            cursor = lead + 2;
            continue;
        }
        if indent_width(&source[row_start..head.start]) <= base {
            break;
        }
        let ((next, after), _) = logical_line(source, tokens, lead)?;
        end = Some(after);
        cursor = next;
    }
    end.map(|end| Block {
        colon: colon_offset,
        end,
    })
}

/// Scans the logical line starting at token `from`: the index of the token after its closing
/// newline, the byte offset after that newline (or the end of the file), and whether it holds
/// any code. `None` when an unterminated literal makes the line unprovable.
fn logical_line(source: &str, tokens: &[Token], from: usize) -> Option<((usize, usize), bool)> {
    let mut grouping = 0_u32;
    let mut code = false;
    let mut index = from;
    while let Some(token) = tokens.get(index) {
        match token.kind {
            TokenKind::Unterminated => return None,
            TokenKind::Newline if grouping == 0 && !continued(source, tokens, index) => {
                return Some(((index + 1, token.end), code));
            }
            TokenKind::Whitespace
            | TokenKind::Indent
            | TokenKind::Newline
            | TokenKind::LineComment => {}
            TokenKind::Punctuation => {
                let text = token.text(source);
                match text {
                    "(" | "[" | "{" => grouping += 1,
                    ")" | "]" | "}" => grouping = grouping.saturating_sub(1),
                    _ => {}
                }
                code |= text != "\\";
            }
            _ => code = true,
        }
        index += 1;
    }
    Some(((tokens.len(), source.len()), code))
}

/// Whether the newline token at `index` follows a backslash continuation.
fn continued(source: &str, tokens: &[Token], index: usize) -> bool {
    tokens[..index]
        .iter()
        .rev()
        .find(|token| !matches!(token.kind, TokenKind::Whitespace))
        .is_some_and(|token| token.kind == TokenKind::Punctuation && token.text(source) == "\\")
}

fn indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|character| *character == ' ' || *character == '\t')
        .map(|character| if character == '\t' { 4 } else { 1 })
        .sum()
}

// ---------------------------------------------------------------------------------------------
// Modifiers and attached leading trivia
// ---------------------------------------------------------------------------------------------

/// Modifier keywords a parser span may leave out, by language.
fn modifier_words(language: Language) -> &'static [&'static str] {
    match language {
        Language::Java => &[
            "public",
            "private",
            "protected",
            "static",
            "final",
            "abstract",
            "synchronized",
            "native",
            "default",
            "strictfp",
            "transient",
            "volatile",
            "sealed",
        ],
        Language::CSharp => &[
            "public",
            "private",
            "protected",
            "internal",
            "static",
            "readonly",
            "virtual",
            "override",
            "abstract",
            "sealed",
            "async",
            "extern",
            "unsafe",
            "new",
            "partial",
            "const",
            "volatile",
            "required",
            "file",
        ],
        Language::TypeScript | Language::JavaScript => &[
            "export",
            "default",
            "declare",
            "public",
            "private",
            "protected",
            "static",
            "readonly",
            "async",
            "abstract",
            "override",
            "accessor",
            "get",
            "set",
        ],
        Language::Python => &["async"],
        // `extern` takes its ABI string and `pub` its `(crate)` group: [`rust_qualifier`].
        Language::Rust => &[
            "pub", "const", "async", "unsafe", "extern", "default", "safe",
        ],
        _ => &[],
    }
}

/// Words that end a C or C++ return type walk: they begin a statement, not a declaration.
const C_STATEMENT_WORDS: [&str; 14] = [
    "return",
    "else",
    "case",
    "goto",
    "throw",
    "do",
    "if",
    "while",
    "for",
    "switch",
    "sizeof",
    "new",
    "delete",
    "co_return",
];

/// `start` widened back over modifiers that the parser's span left out: `public static` before a
/// Java or C# return type, `private async` before a TypeScript class member, `static inline int`
/// before a C++ function name, `pub(crate) unsafe extern "C"` before a Rust `fn`.
///
/// They are usually on the declaration's own line. Two kinds may sit on lines above it, and
/// leaving them behind attaches them to whatever follows: Rust qualifiers (`unsafe extern "C"`
/// above `fn`), which can only ever qualify the next item, and in C and C++ a return type on its
/// own line (GNU style `static int` above `compute(int x)`) or a `template <...>` header.
fn with_modifiers(source: &str, tokens: &[Token], language: Language, start: usize) -> usize {
    let Some(first) = tokens.iter().position(|token| token.start >= start) else {
        return start;
    };
    let mut cursor = modifiers_on_line(source, tokens, language, first);
    // A C name with its return type on its own line: nothing before it but `*`, `&` or a
    // qualifying `Class::`, no type word followed by a space (`int compute`).
    let bare_name = (cursor..first).all(|index| {
        tokens[index].kind != TokenKind::Identifier
            || tokens
                .get(index + 1)
                .is_some_and(|next| next.kind == TokenKind::Punctuation)
    });
    while let Some(above) = modifiers_above(source, tokens, language, cursor, bare_name) {
        cursor = above;
    }
    if cursor == first {
        start
    } else {
        tokens[cursor].start
    }
}

/// The first token of the modifiers that end on the line above the line token `cursor` starts,
/// when they belong to the declaration there.
fn modifiers_above(
    source: &str,
    tokens: &[Token],
    language: Language,
    cursor: usize,
    bare_name: bool,
) -> Option<usize> {
    let rust = language == Language::Rust;
    if !rust && !matches!(language, Language::C | Language::Cpp) {
        return None;
    }
    let last = line_above(tokens, cursor, rust)?;
    let walked = modifiers_on_line(source, tokens, language, last + 1);
    if walked > last {
        return None;
    }
    // A Rust qualifier at the end of a line can only qualify the item after it.
    if rust {
        return Some(walked);
    }
    // In C and C++ the whole line must be the declaration's: a `template <...>` header, or a
    // return type at the left margin above a name at the left margin. An access specifier or a
    // label (`public:`) ends with `:`, and a macro's last line follows a `\`.
    let at_margin = |index: usize| index == 0 || tokens[index - 1].kind == TokenKind::Newline;
    let first_on_line = tokens[..walked]
        .iter()
        .rev()
        .take_while(|token| token.kind != TokenKind::Newline)
        .all(|token| token.kind == TokenKind::Whitespace);
    if !first_on_line {
        return None;
    }
    if tokens[walked].text(source) == "template" {
        return Some(walked);
    }
    let after_backslash = line_above(tokens, walked, false).is_some_and(|before| {
        tokens[before].kind == TokenKind::Punctuation && tokens[before].text(source) == "\\"
    });
    (bare_name
        && at_margin(walked)
        && at_margin(cursor)
        && tokens[last].text(source) != ":"
        && !after_backslash)
        .then_some(walked)
}

/// The last token of the code on the line above the line token `cursor` starts, when `cursor` is
/// the first code on its line. Only a line directly above counts, unless `blank_lines`.
fn line_above(tokens: &[Token], cursor: usize, blank_lines: bool) -> Option<usize> {
    let mut index = cursor;
    let mut newlines = 0_u32;
    while let Some(previous) = index.checked_sub(1) {
        match tokens[previous].kind {
            TokenKind::Whitespace | TokenKind::Indent => {}
            TokenKind::Newline => newlines += 1,
            _ => break,
        }
        index = previous;
    }
    let last = index.checked_sub(1)?;
    (newlines == 1 || (newlines > 1 && blank_lines)).then_some(last)
}

/// The first token of the modifiers on the line of token `cursor` that end right before it, or
/// `cursor` when there are none.
fn modifiers_on_line(
    source: &str,
    tokens: &[Token],
    language: Language,
    mut cursor: usize,
) -> usize {
    let words = modifier_words(language);
    let c_like = matches!(language, Language::C | Language::Cpp);
    loop {
        let mut previous = cursor;
        while previous > 0 && matches!(tokens[previous - 1].kind, TokenKind::Whitespace) {
            previous -= 1;
        }
        let Some(token) = previous.checked_sub(1).map(|index| &tokens[index]) else {
            break cursor;
        };
        let text = token.text(source);
        let accepted = match token.kind {
            TokenKind::Identifier => {
                words.contains(&text) || (c_like && !C_STATEMENT_WORDS.contains(&text))
            }
            TokenKind::Punctuation => {
                (c_like && matches!(text, "*" | "&" | ":" | "~"))
                    // A generator method: `*items()`, `async *items()`.
                    || (text == "*"
                        && matches!(language, Language::TypeScript | Language::JavaScript))
            }
            _ => false,
        };
        if accepted {
            cursor = previous - 1;
            continue;
        }
        if language == Language::Rust
            && let Some(first) = rust_qualifier(source, tokens, previous - 1)
        {
            cursor = first;
            continue;
        }
        // A type argument list before the return type: `public <T> List<T> f()`.
        if text == ">"
            && (c_like || matches!(language, Language::Java | Language::CSharp))
            && let Some(open) = match_backward(source, tokens, previous - 1, "<", ">")
            && tokens[open..previous]
                .iter()
                .all(|token| token.kind != TokenKind::Newline)
        {
            cursor = open;
            continue;
        }
        break cursor;
    }
}

/// The first token of a Rust qualifier that ends at token `index` and is more than one word:
/// the ABI string of `extern "C"`, or the `pub` of `pub(crate)`, `pub(super)`, `pub(in path)`.
fn rust_qualifier(source: &str, tokens: &[Token], index: usize) -> Option<usize> {
    let token = &tokens[index];
    match token.kind {
        TokenKind::String => {
            let before = previous_significant(tokens, index)?;
            (tokens[before].text(source) == "extern").then_some(index)
        }
        TokenKind::Punctuation if token.text(source) == ")" => {
            let open = match_backward(source, tokens, index, "(", ")")?;
            let a_path = tokens[open + 1..index]
                .iter()
                .all(|inside| match inside.kind {
                    TokenKind::Whitespace | TokenKind::Identifier => true,
                    TokenKind::Punctuation => inside.text(source) == ":",
                    _ => false,
                });
            let public = previous_significant(tokens, open)?;
            (a_path && tokens[public].text(source) == "pub").then_some(public)
        }
        _ => None,
    }
}

/// One item that can sit above a declaration.
#[derive(Debug, Clone, Copy)]
struct Attached {
    start: usize,
    /// An attribute or decorator: the language attaches it even across a blank line.
    attribute: bool,
    /// A blank line separates it from what is below it.
    blank_below: bool,
    line: u32,
}

/// Where the trivia attached above the declaration at `start` begins.
fn attached_leading(source: &str, tokens: &[Token], language: Language, start: usize) -> usize {
    let Some(first) = tokens.iter().position(|token| token.start >= start) else {
        return start;
    };
    let declaration_indent = indent_before(source, start);
    let mut cursor = first;
    let mut items: Vec<Attached> = Vec::new();
    let stop = loop {
        let mut newlines = 0;
        while cursor > 0 && is_layout(&tokens[cursor - 1]) {
            if tokens[cursor - 1].kind == TokenKind::Newline {
                newlines += 1;
            }
            cursor -= 1;
        }
        let Some(index) = cursor.checked_sub(1) else {
            break None;
        };
        let Some((item_start, attribute)) = recognise_item(source, tokens, index, language) else {
            let token = &tokens[index];
            let ends_on =
                token.line + u32::try_from(token.text(source).matches('\n').count()).unwrap_or(0);
            let ends_statement = token.kind == TokenKind::Punctuation
                && matches!(token.text(source), ";" | "}" | "{");
            break Some((ends_on, ends_statement));
        };
        let item = &tokens[item_start];
        if language == Language::Python && indent_before(source, item.start) != declaration_indent {
            // A comment at another indentation belongs to the code around it, and a
            // decorator at another indentation is not this declaration's.
            break None;
        }
        items.push(Attached {
            start: item.start,
            attribute,
            blank_below: newlines >= 2,
            line: item.line,
        });
        cursor = item_start;
    };
    // A comment that shares its line with code before it is that code's trailing comment. An
    // attribute or decorator after code that ends a statement (`fn a() {} #[cfg(test)] fn b`)
    // still applies to the declaration after it; after anything else it is part of that code
    // (`#define X a[1]`).
    if let Some((line, ends_statement)) = stop {
        while items
            .last()
            .is_some_and(|item| item.line == line && !(item.attribute && ends_statement))
        {
            items.pop();
        }
    }
    // Everything up to the topmost attribute is attached; above it, only comments with no
    // blank line between them and what they sit on.
    let (mut leading, next) = match items.iter().rposition(|item| item.attribute) {
        Some(top) => (items[top].start, top + 1),
        None => (start, 0),
    };
    for item in &items[next..] {
        if item.blank_below {
            break;
        }
        leading = item.start;
    }
    leading
}

/// Whether `comment` is a Python encoding declaration (PEP 263): `# -*- coding: utf-8 -*-`,
/// `# vim: set fileencoding=latin-1 :`. It counts only on the first two lines of a file.
pub(crate) fn encoding_declaration(comment: &str) -> bool {
    comment.trim_start().starts_with('#')
        && comment.match_indices("coding").any(|(at, _)| {
            comment[at + "coding".len()..]
                .strip_prefix([':', '='])
                .is_some_and(|value| {
                    value
                        .trim_start_matches([' ', '\t'])
                        .starts_with(|character: char| {
                            character.is_ascii_alphanumeric()
                                || matches!(character, '-' | '_' | '.')
                        })
                })
        })
}

/// The indentation width of the line `offset` is on, up to `offset`.
fn indent_before(source: &str, offset: usize) -> usize {
    let line_start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    indent_width(&source[line_start..offset])
}

/// The token index an attachable item at token `index` starts at, and whether it is an
/// attribute, or `None` when that token ends something else.
fn recognise_item(
    source: &str,
    tokens: &[Token],
    index: usize,
    language: Language,
) -> Option<(usize, bool)> {
    let token = &tokens[index];
    let text = token.text(source);
    let decorated = matches!(
        language,
        Language::Python
            | Language::JavaScript
            | Language::TypeScript
            | Language::Java
            | Language::Swift
    );
    match token.kind {
        TokenKind::LineComment | TokenKind::BlockComment => {
            if language == Language::Rust && (text.starts_with("//!") || text.starts_with("/*!")) {
                return None;
            }
            if text.starts_with("#!") {
                return None;
            }
            // A Python encoding declaration (PEP 263) decides how the whole file is read.
            if language == Language::Python && token.line <= 2 && encoding_declaration(text) {
                return None;
            }
            let doc = language == Language::Rust
                && ((text.starts_with("///") && !text.starts_with("////"))
                    || (text.starts_with("/**") && !text.starts_with("/***") && text != "/**/"));
            Some((index, doc))
        }
        TokenKind::Punctuation
            if text == "]"
                && matches!(
                    language,
                    Language::Rust | Language::CSharp | Language::C | Language::Cpp
                ) =>
        {
            let open = match_backward(source, tokens, index, "[", "]")?;
            if language != Language::Rust {
                return Some((open, true));
            }
            let hash = previous_significant(tokens, open)?;
            (tokens[hash].text(source) == "#").then_some((hash, true))
        }
        TokenKind::Punctuation if text == ")" && decorated => {
            let open = match_backward(source, tokens, index, "(", ")")?;
            let name = dotted_name_start(source, tokens, open)?;
            let at = previous_significant(tokens, name)?;
            (tokens[at].text(source) == "@").then_some((at, true))
        }
        TokenKind::Identifier if decorated => {
            let name = dotted_name_start(source, tokens, index + 1)?;
            let at = previous_significant(tokens, name)?;
            (tokens[at].text(source) == "@").then_some((at, true))
        }
        _ => None,
    }
}

/// The previous token before `index` on the same line, skipping spaces.
fn previous_significant(tokens: &[Token], index: usize) -> Option<usize> {
    let mut cursor = index;
    while cursor > 0 {
        cursor -= 1;
        match tokens[cursor].kind {
            TokenKind::Whitespace => {}
            TokenKind::Newline | TokenKind::Indent => return None,
            _ => return Some(cursor),
        }
    }
    None
}

/// The first token of a dotted name `a.b.c` that ends right before token `end`.
fn dotted_name_start(source: &str, tokens: &[Token], end: usize) -> Option<usize> {
    let mut name = previous_significant(tokens, end)?;
    if tokens[name].kind != TokenKind::Identifier {
        return None;
    }
    while let Some(dot) = previous_significant(tokens, name) {
        if tokens[dot].text(source) != "." {
            break;
        }
        let before = previous_significant(tokens, dot)?;
        if tokens[before].kind != TokenKind::Identifier {
            return None;
        }
        name = before;
    }
    Some(name)
}

/// The index of the `open` token matching the `close` token at `index`, over code tokens.
fn match_backward(
    source: &str,
    tokens: &[Token],
    index: usize,
    open: &str,
    close: &str,
) -> Option<usize> {
    let mut depth = 0_u32;
    for cursor in (0..=index).rev() {
        let token = &tokens[cursor];
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        let text = token.text(source);
        if text == close {
            depth += 1;
        } else if text == open {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(cursor);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
