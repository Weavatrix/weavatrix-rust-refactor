//! The attributes, decorators and comments a declaration or a replacement opens with, told apart.
//!
//! Attributes and decorators change what a declaration *is*: `#[cfg(test)]` decides whether it
//! exists, `#[derive(Debug)]` what it implements, `#[test]` whether it runs, and
//! `@functools.lru_cache` what calling it does. Comments only describe it. So a replacement
//! replaces only the kind of trivia it brings: content that opens with a doc comment replaces the
//! old comments and keeps the old attributes, and content that opens with attributes replaces the
//! old attributes and keeps the old comments.

use weavatrix_parse::{Language, Token, TokenKind, tokenize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// `#[...]`, `@decorator(...)`, C# `[Attr]`, C++ `[[attr]]`.
    Attribute,
    /// A doc or plain comment.
    Comment,
}

/// One attribute, decorator or comment, in byte offsets of the text it was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Item {
    pub start: usize,
    pub end: usize,
    pub kind: Kind,
}

/// The trivia items `text` opens with, and the offset of the first token that is none of them
/// (`text.len()` when the text is nothing but trivia).
pub(super) fn leading_items(text: &str, language: Language) -> (Vec<Item>, usize) {
    let tokens = tokenize(text, language);
    let mut items = Vec::new();
    let mut index = 0;
    loop {
        while tokens.get(index).is_some_and(is_layout) {
            index += 1;
        }
        let Some(token) = tokens.get(index) else {
            return (items, text.len());
        };
        let Some((last, kind)) = item_at(text, &tokens, index, language) else {
            return (items, token.start);
        };
        let end = tokens.get(last).map_or(token.end, |last| last.end);
        items.push(Item {
            start: token.start,
            end,
            kind,
        });
        index = last + 1;
    }
}

/// The text of each item of `kind`.
pub(super) fn texts<'a>(text: &'a str, items: &[Item], kind: Kind) -> Vec<&'a str> {
    items
        .iter()
        .filter(|item| item.kind == kind)
        .filter_map(|item| text.get(item.start..item.end))
        .collect()
}

fn is_layout(token: &Token) -> bool {
    matches!(
        token.kind,
        TokenKind::Whitespace | TokenKind::Newline | TokenKind::Indent
    )
}

/// The index of the last token of the item that starts at token `index`, and its kind.
fn item_at(
    text: &str,
    tokens: &[Token],
    index: usize,
    language: Language,
) -> Option<(usize, Kind)> {
    let token = tokens.get(index)?;
    let word = token.text(text);
    match token.kind {
        TokenKind::LineComment | TokenKind::BlockComment => {
            let inner =
                language == Language::Rust && (word.starts_with("//!") || word.starts_with("/*!"));
            (!inner && !word.starts_with("#!")).then_some((index, Kind::Comment))
        }
        TokenKind::Punctuation if word == "#" && language == Language::Rust => {
            let open = next_code(tokens, index)?;
            if tokens.get(open)?.text(text) != "[" {
                return None;
            }
            Some((closing(text, tokens, open, "[", "]")?, Kind::Attribute))
        }
        TokenKind::Punctuation
            if word == "["
                && matches!(language, Language::CSharp | Language::C | Language::Cpp) =>
        {
            Some((closing(text, tokens, index, "[", "]")?, Kind::Attribute))
        }
        TokenKind::Punctuation if word == "@" && decorated(language) => {
            Some((decorator_end(text, tokens, index)?, Kind::Attribute))
        }
        _ => None,
    }
}

fn decorated(language: Language) -> bool {
    matches!(
        language,
        Language::Python
            | Language::JavaScript
            | Language::TypeScript
            | Language::Java
            | Language::Swift
    )
}

/// The next token after `index` that is not layout.
fn next_code(tokens: &[Token], index: usize) -> Option<usize> {
    (index + 1..tokens.len()).find(|&next| tokens.get(next).is_some_and(|token| !is_layout(token)))
}

/// The token closing the group `open` opens.
fn closing(text: &str, tokens: &[Token], open: usize, left: &str, right: &str) -> Option<usize> {
    let mut depth = 0_u32;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        let word = token.text(text);
        if word == left {
            depth += 1;
        } else if word == right {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// The last token of `@name.path(...)`: the dotted name, then an argument list if one follows.
fn decorator_end(text: &str, tokens: &[Token], at: usize) -> Option<usize> {
    let mut last = at + 1;
    if tokens.get(last)?.kind != TokenKind::Identifier {
        return None;
    }
    while tokens
        .get(last + 1)
        .is_some_and(|dot| dot.text(text) == ".")
        && tokens
            .get(last + 2)
            .is_some_and(|name| name.kind == TokenKind::Identifier)
    {
        last += 2;
    }
    if tokens
        .get(last + 1)
        .is_some_and(|open| open.text(text) == "(")
    {
        return closing(text, tokens, last + 1, "(", ")");
    }
    Some(last)
}

#[cfg(test)]
mod tests {
    use super::{Kind, leading_items, texts};
    use weavatrix_parse::Language;

    #[test]
    fn rust_attributes_and_comments_are_told_apart() {
        let text = "#[cfg(test)]\n/// Doc.\n#[derive(Debug, Clone)]\n// note\npub fn f() {}";
        let (items, rest) = leading_items(text, Language::Rust);
        assert_eq!(&text[rest..], "pub fn f() {}");
        assert_eq!(
            texts(text, &items, Kind::Attribute),
            ["#[cfg(test)]", "#[derive(Debug, Clone)]"]
        );
        assert_eq!(texts(text, &items, Kind::Comment), ["/// Doc.", "// note"]);
    }

    #[test]
    fn python_decorators_with_arguments_are_one_item() {
        let text =
            "# Doubles x.\n@functools.lru_cache(\n    maxsize=None,\n)\ndef f(x):\n    pass\n";
        let (items, rest) = leading_items(text, Language::Python);
        assert!(text[rest..].starts_with("def f"));
        assert_eq!(
            texts(text, &items, Kind::Attribute),
            ["@functools.lru_cache(\n    maxsize=None,\n)"]
        );
        assert_eq!(texts(text, &items, Kind::Comment), ["# Doubles x."]);
    }

    #[test]
    fn an_inner_attribute_is_not_leading_trivia() {
        let (items, rest) = leading_items("#![allow(x)]\nfn f() {}", Language::Rust);
        assert!(items.is_empty());
        assert_eq!(rest, 0);
    }
}
