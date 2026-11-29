//! Where a declaration ends when a line break, a `,` or an initializer's `;` can end it.
//!
//! JavaScript and TypeScript (automatic semicolon insertion), Go (its lexer's semicolon rule)
//! and Swift need no `;` after a field, a constant, a type alias or a bodyless signature. A
//! matcher that only knows `;` and braces runs on past such a declaration and takes the next
//! member's `{ ... }` for its body: replacing the field then deletes that member, and the file
//! still parses.
//!
//! A line break ends the declaration when the last token before it can end a statement (a name,
//! a literal, a closing bracket) and the first token after it cannot continue one (an operator,
//! `.`, `{`, `extends`). Go needs only the first half: its lexer inserts the semicolon whatever
//! comes next.

use weavatrix_parse::{Language, Token, TokenKind};

/// Whether a line break can end a declaration in `language`.
pub(super) fn line_break_ends(language: Language) -> bool {
    matches!(
        language,
        Language::JavaScript | Language::TypeScript | Language::Go | Language::Swift
    )
}

/// Words that leave a statement open at the end of a line: they join it to what follows.
const JOINING_WORDS: [&str; 14] = [
    "extends",
    "implements",
    "instanceof",
    "in",
    "as",
    "satisfies",
    "keyof",
    "typeof",
    "new",
    "infer",
    "is",
    "asserts",
    "unique",
    "where",
];

/// Words that continue the statement of the line above when a line starts with them.
const CONTINUING_WORDS: [&str; 7] = [
    "extends",
    "implements",
    "as",
    "satisfies",
    "instanceof",
    "in",
    "where",
];

/// Go keywords after which its lexer inserts no semicolon.
const GO_OPEN_KEYWORDS: [&str; 21] = [
    "func",
    "var",
    "const",
    "type",
    "struct",
    "interface",
    "map",
    "chan",
    "package",
    "import",
    "go",
    "defer",
    "if",
    "else",
    "for",
    "switch",
    "case",
    "default",
    "select",
    "range",
    "goto",
];

/// Whether a statement can end with `last`. `closed_angle` says `last` is a `>` that closed a
/// type argument list rather than comparing.
pub(super) fn can_end(source: &str, last: &Token, closed_angle: bool, language: Language) -> bool {
    let text = last.text(source);
    match last.kind {
        TokenKind::Identifier if language == Language::Go => !GO_OPEN_KEYWORDS.contains(&text),
        TokenKind::Identifier => !JOINING_WORDS.contains(&text),
        TokenKind::Number | TokenKind::String | TokenKind::Regex => true,
        TokenKind::Punctuation => match text {
            ")" | "]" | "}" => true,
            // `Map<K, V>`, and Swift's `Array<Int>`, whose generics are not tracked.
            ">" => closed_angle || language == Language::Swift,
            // A non-null assertion `x!`, an implicitly unwrapped `String!`.
            "!" => language != Language::Go,
            // An optional `Int?`.
            "?" => language == Language::Swift,
            _ => false,
        },
        _ => false,
    }
}

/// Whether the code from token `from` on continues the statement of the line before it rather
/// than beginning a new one.
pub(super) fn continues(source: &str, tokens: &[Token], from: usize, language: Language) -> bool {
    if language == Language::Go {
        return false;
    }
    let Some((index, next)) = tokens
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, token)| !is_trivia(token))
    else {
        return false;
    };
    let text = next.text(source);
    match next.kind {
        TokenKind::Identifier => CONTINUING_WORDS.contains(&text),
        TokenKind::Punctuation => {
            let glued = tokens
                .get(index + 1)
                .filter(|after| after.start == next.end)
                .map(|after| after.text(source));
            match text {
                // `{` opens a body written on the next line.
                "{" | "." | "?" | ":" | "=" | "," | ";" | "*" | "/" | "%" | "&" | "|" | "^"
                | "<" | ">" => true,
                // `++` and `--` begin a new statement.
                "+" | "-" => glued != Some(text),
                "!" => glued == Some("="),
                // A call or an index on the next line continues an expression in JavaScript; a
                // Swift statement may begin with either.
                "(" | "[" => language != Language::Swift,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Whether the declaration starting at token `first` is a member of a list — a field, an enum
/// member, an interface member — rather than a statement a keyword leads, so a `,` after it
/// ends it. `A = 1,` and `foo(): void,` are members; `const a = 1, b = 2` and
/// `class A implements B, C` are not.
pub(super) fn member_led(source: &str, tokens: &[Token], first: usize) -> bool {
    let mut significant = tokens.iter().skip(first).filter(|token| !is_trivia(token));
    let mut head = significant.next();
    if head.is_some_and(|token| token.text(source) == "readonly") {
        head = significant.next();
    }
    let Some(head) = head else {
        return false;
    };
    match head.kind {
        TokenKind::Punctuation => head.text(source) == "#",
        TokenKind::String => true,
        TokenKind::Identifier => significant.next().is_some_and(|next| {
            next.kind == TokenKind::Punctuation && !matches!(next.text(source), "*" | "[" | "{")
        }),
        _ => false,
    }
}

/// Whether the Rust item starting at token `first` is a `const` or `static` value, whose
/// initializer's braces (`Foo { a: 1 }`) are an expression the `;` after them still belongs to.
pub(super) fn rust_value_item(source: &str, tokens: &[Token], first: usize) -> bool {
    let mut words = tokens
        .iter()
        .skip(first)
        .filter(|token| !is_trivia(token))
        .map(|token| token.text(source));
    let mut word = words.next();
    if word == Some("pub") {
        word = words.next();
        if word == Some("(") {
            for inside in words.by_ref() {
                if inside == ")" {
                    break;
                }
            }
            word = words.next();
        }
    }
    match word {
        Some("static") => true,
        Some("const") => !matches!(words.next(), Some("fn" | "unsafe" | "async" | "extern")),
        _ => false,
    }
}

/// Whether the `=` at token `index` assigns, rather than being part of `==`, `=>`, `>=`, `!=`.
pub(super) fn is_assignment(source: &str, tokens: &[Token], index: usize) -> bool {
    let token = &tokens[index];
    let glued = |other: Option<&Token>, set: &[&str]| {
        other.is_some_and(|other| {
            other.kind == TokenKind::Punctuation
                && (other.end == token.start || other.start == token.end)
                && set.contains(&other.text(source))
        })
    };
    let before = index.checked_sub(1).and_then(|before| tokens.get(before));
    !glued(
        before,
        &[
            "=", "!", "<", ">", "+", "-", "*", "/", "%", "&", "|", "^", "?", ":",
        ],
    ) && !glued(tokens.get(index + 1), &["=", ">"])
}

fn is_trivia(token: &Token) -> bool {
    matches!(
        token.kind,
        TokenKind::Whitespace
            | TokenKind::Newline
            | TokenKind::Indent
            | TokenKind::LineComment
            | TokenKind::BlockComment
    )
}
