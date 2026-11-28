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

use weavatrix_parse::{Language, Token, TokenKind, tokenize};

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
    /// attribute or doc (`#![...]`, `//!`) and a shebang are never attached.
    pub leading: usize,
    /// First byte of the declaration, including modifiers like `pub`, `export`, `public static`
    /// or `async`, but not decorators or comments.
    pub start: usize,
    /// One past the last byte: the closing brace, or the terminating `;`. For a Python block,
    /// one past the newline that ends its last body line.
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
/// `line`, its one declaration of that name is taken only if it is the only one; with two
/// `fn new` in one file and neither on `line`, the range starts on `line` itself or not at all,
/// never at whichever `new` came first.
#[must_use]
pub fn locate(source: &str, path: &str, name: &str, line: u32) -> Option<DeclarationRange> {
    let parsed = weavatrix_parse::extract_path(path, source).and_then(|facts| {
        let mut named = facts
            .declarations
            .iter()
            .filter(|candidate| candidate.name == name);
        let on_line = named.clone().find(|candidate| candidate.span.line == line);
        let only = match (named.next(), named.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        };
        on_line.or(only).map(|candidate| candidate.span.start)
    });
    let start = parsed.or_else(|| line_names(source, line, name))?;
    Some(range_at(source, path, start))
}

/// The range of the declaration that begins at byte `start`, which the caller located itself,
/// or `None` when `start` is not a character boundary inside `source`.
///
/// [`locate`] starts where the parser's span does. A caller that knows the parser left a
/// modifier out (Rust `extern "C"` or `const unsafe` before `fn`) passes the widened start here,
/// so the end and the attached leading trivia are measured from the declaration's real first
/// byte rather than from the middle of its signature.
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
    let tokens = language.map(|language| tokenize(source, language));
    if language == Some(Language::Python) {
        let block = python_block(source, tokens.as_deref()?, range.start)?;
        return (block.end == range.end).then_some((block.colon + 1, block.end));
    }
    if language.is_some_and(|language| language.syntax().significant_indentation) {
        return None;
    }
    let bounds = language
        .zip(tokens.as_deref())
        .and_then(|(language, tokens)| declaration_bounds(source, tokens, language, range.start))
        .or_else(|| raw_brace_bounds(source, range.start))?;
    let open = bounds.open?;
    let close = bounds.end.checked_sub(1)?;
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
/// separating it from that code, and the line break stays.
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
    // between that code and the declaration go. Code after it on its last line stays, with the
    // indentation; the blanks before that code go.
    let start = match (shared_start, shared_end) {
        (true, _) => line_start + before.trim_end().len(),
        (false, true) => range.leading,
        (false, false) => line_start,
    };
    let mut end = if block_end && shared_start {
        // The line break belongs to the code that stays before the declaration.
        let kept = &source[..range.end];
        let kept = kept.strip_suffix('\n').unwrap_or(kept);
        kept.strip_suffix('\r').unwrap_or(kept).len()
    } else if block_end || (shared_start && shared_end) {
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
    let tokens = language.map(|language| tokenize(source, language));
    let (start, leading) = match (language, tokens.as_deref()) {
        (Some(language), Some(tokens)) => {
            let start = with_modifiers(source, tokens, language, parsed_start);
            (start, attached_leading(source, tokens, language, start))
        }
        _ => (parsed_start, parsed_start),
    };
    let matched = matched_end(source, language, tokens.as_deref(), start).filter(|end| {
        language != Some(Language::Rust) || rust_lexer_agrees(source, path, start, *end)
    });
    if let Some(end) = matched {
        return DeclarationRange {
            leading,
            start,
            end,
            end_proven: true,
        };
    }
    let end = signature_line_end(source, start).unwrap_or_else(|| declaration_floor(source, start));
    DeclarationRange {
        leading,
        start,
        end,
        end_proven: false,
    }
}

fn declaration_floor(source: &str, start: usize) -> usize {
    source
        .get(start..)
        .map_or(start, |rest| start + rest.find('\n').unwrap_or(rest.len()))
}

fn line_names(source: &str, line: u32, name: &str) -> Option<usize> {
    let offset = fallback_start(source, line)?;
    let row = source[offset..].split('\n').next().unwrap_or("");
    contains_word(row, name).then_some(offset)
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

/// A body end that was actually matched. The signature line is not a match.
fn matched_end(
    source: &str,
    language: Option<Language>,
    tokens: Option<&[Token]>,
    start: usize,
) -> Option<usize> {
    match (language, tokens) {
        (Some(Language::Python), Some(tokens)) => {
            python_block(source, tokens, start).map(|block| block.end)
        }
        (Some(language), _) if language.syntax().significant_indentation => {
            indent_block_end(source, start)
        }
        (Some(language), Some(tokens)) => declaration_bounds(source, tokens, language, start)
            .or_else(|| raw_brace_bounds(source, start))
            .map(|bounds| bounds.end),
        _ => raw_brace_bounds(source, start).map(|bounds| bounds.end),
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

/// Where a declaration's body opens, if it has one, and where the declaration ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bounds {
    /// The body's opening `{`; `None` for a declaration ended by `;`.
    open: Option<usize>,
    end: usize,
}

/// Whether a second, independent lexer puts a Rust declaration's end where the tokenizer did.
///
/// The tokenizer mis-scans some literals — `b"\""` and `br"\"` open a phantom string that runs to
/// the next quote — and a `}` inside a *later* string literal then closes the body: the range
/// covers half of the next function while claiming a proven end. [`crate::lexical::code_only`]
/// lexes Rust with `proc_macro2`, so matching the braces again over its text, with every literal
/// and comment blanked, catches that. When the two disagree neither is trusted and the end stays
/// unproven.
fn rust_lexer_agrees(source: &str, path: &str, start: usize, end: usize) -> bool {
    let code = crate::lexical::code_only(path, source);
    code.len() == source.len() && blanked_brace_end(&code, start) == Some(end)
}

/// The end of the declaration starting at `start` in text whose literals and comments are
/// blanked: the brace matching the first `{` outside every `(...)` and `[...]`, or a `;` outside
/// them before any body opens.
fn blanked_brace_end(code: &str, start: usize) -> Option<usize> {
    let mut grouping = 0_u32;
    let mut depth = 0_u32;
    for (offset, character) in code.get(start..)?.char_indices() {
        let at = start + offset;
        match character {
            '{' if depth > 0 || grouping == 0 => depth += 1,
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            '(' | '[' if depth == 0 => grouping += 1,
            ')' | ']' if depth == 0 => grouping = grouping.saturating_sub(1),
            ';' if depth == 0 && grouping == 0 => return Some(at + 1),
            _ => {}
        }
    }
    None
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
                        end: start + offset + character.len_utf8(),
                    });
                }
            }
            ';' if open.is_none() && grouping == 0 => {
                return Some(Bounds {
                    open: None,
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
/// ends at a `;` outside every bracket. Returns `None` when neither is found — a file that ends
/// mid-declaration — so the caller knows the end is unproven rather than being handed a
/// plausible guess.
fn declaration_bounds(
    source: &str,
    tokens: &[Token],
    language: Language,
    start: usize,
) -> Option<Bounds> {
    let typed = matches!(language, Language::TypeScript | Language::JavaScript);
    let mut grouping = 0_u32;
    let mut angle = 0_u32;
    let mut type_literal = 0_u32;
    let mut depth = 0_u32;
    let mut open = None;
    let mut previous: Option<&Token> = None;
    for token in tokens.iter().skip_while(|token| token.end <= start) {
        if !is_code(token) || is_layout(token) {
            continue;
        }
        let text = token.text(source);
        let follows = previous.map(|previous| previous.text(source));
        let adjacent = previous.is_some_and(|previous| previous.end == token.start);
        previous = Some(token);
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        if let Some(body) = open {
            match text {
                "{" => depth += 1,
                "}" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(Bounds {
                            open: Some(body),
                            end: token.end,
                        });
                    }
                }
                _ => {}
            }
            continue;
        }
        if type_literal > 0 {
            match text {
                "{" => type_literal += 1,
                "}" => type_literal -= 1,
                _ => {}
            }
            continue;
        }
        match text {
            "(" | "[" => grouping += 1,
            ")" | "]" => grouping = grouping.saturating_sub(1),
            "<" if typed && grouping == 0 => angle += 1,
            // `=>` and `->` are arrows, not the end of a type argument list.
            ">" if typed && grouping == 0 && !(adjacent && matches!(follows, Some("=" | "-"))) => {
                angle = angle.saturating_sub(1);
            }
            "{" if grouping == 0 && angle == 0 => {
                if typed && follows == Some(":") {
                    type_literal = 1;
                } else {
                    open = Some(token.start);
                    depth = 1;
                }
            }
            ";" if grouping == 0 && angle == 0 => {
                return Some(Bounds {
                    open: None,
                    end: token.end,
                });
            }
            _ => {}
        }
    }
    None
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

/// `start` widened back over modifiers on the same line that the parser's span left out:
/// `public static` before a Java or C# return type, `private async` before a TypeScript class
/// member, `static inline int` before a C++ function name.
fn with_modifiers(source: &str, tokens: &[Token], language: Language, start: usize) -> usize {
    let Some(mut cursor) = tokens.iter().position(|token| token.start >= start) else {
        return start;
    };
    let words = modifier_words(language);
    let c_like = matches!(language, Language::C | Language::Cpp);
    let mut widened = start;
    loop {
        let mut previous = cursor;
        while previous > 0 && matches!(tokens[previous - 1].kind, TokenKind::Whitespace) {
            previous -= 1;
        }
        let Some(token) = previous.checked_sub(1).map(|index| &tokens[index]) else {
            break;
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
            widened = token.start;
            cursor = previous - 1;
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
            widened = tokens[open].start;
            cursor = open;
            continue;
        }
        break;
    }
    widened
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
    let stop_line = loop {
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
            break Some(ends_on);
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
    // An item that shares its line with code before it is that code's trailing comment.
    if let Some(line) = stop_line {
        while items.last().is_some_and(|item| item.line == line) {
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

/// The declaration that starts at byte `start`, measured as [`locate`] measures the one the
/// parser reports: modifiers, attached leading trivia, and a matched end.
///
/// For a caller that knows the declaration begins before the parser's span — Rust's
/// `pub const unsafe fn` or `extern "C" fn`, whose parser span starts at `fn` — and needs the
/// trivia above that earlier start. `start` past the end of `source` gives an unproven range.
#[must_use]
pub fn range_from(source: &str, path: &str, start: usize) -> DeclarationRange {
    range_at(source, path, start.min(source.len()))
}

#[cfg(test)]
mod tests;
