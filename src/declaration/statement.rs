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
//!
//! What continues depends on what the line break interrupts. Only an expression — an
//! initializer after `=` — goes on into a next line that starts with `(`, `[`, `*`, `<`, `+` or
//! `-`. A type annotation or a bare member name does not: TypeScript ends `items: number[]` at
//! the line break before `[Symbol.iterator]() {`, `name: string` before an index signature
//! `[key: string]: unknown` or a call signature `(x: number): string`, and a JavaScript field
//! `items` before a generator method `*values() {`. Neither does an initializer whose arrow
//! function's body has closed (`handler = () => { ... }`), since an arrow function is never an
//! operand.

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

/// Swift effects a function signature may carry on its own line: `func load(id: Int)` then
/// `throws -> Int {`. `async` also begins `async let`, which is a statement of its own.
const SWIFT_EFFECTS: [&str; 4] = ["throws", "rethrows", "async", "reasync"];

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
/// than beginning a new one. `expression` says the line break interrupts an expression (an
/// initializer after `=`), not a type annotation, a signature or a bare member name.
pub(super) fn continues(
    source: &str,
    tokens: &[Token],
    from: usize,
    language: Language,
    expression: bool,
) -> bool {
    if language == Language::Go {
        return false;
    }
    let mut significant = tokens
        .iter()
        .enumerate()
        .skip(from)
        .filter(|(_, token)| !is_trivia(token));
    let Some((index, next)) = significant.next() else {
        return false;
    };
    let text = next.text(source);
    match next.kind {
        TokenKind::Identifier if language == Language::Swift && SWIFT_EFFECTS.contains(&text) => {
            !(text == "async"
                && significant
                    .next()
                    .is_some_and(|(_, after)| matches!(after.text(source), "let" | "var")))
        }
        TokenKind::Identifier => CONTINUING_WORDS.contains(&text),
        TokenKind::Punctuation => {
            let glued = tokens
                .get(index + 1)
                .filter(|after| after.start == next.end)
                .map(|after| after.text(source));
            match text {
                // `{` opens a body written on the next line.
                "{" | "." | "?" | ":" | "=" | "," | ";" | "/" | "%" | "&" | "|" | "^" | ">" => true,
                // A return type on its own line: Swift's `-> Int`.
                "-" if glued == Some(">") => true,
                // An operand of the expression above; after a type or a member name, a
                // generator method `*values()` or a generic call signature `<T>(x: T): T`.
                "*" | "<" => expression,
                // `++` and `--` begin a new statement.
                "+" | "-" => expression && glued != Some(text),
                "!" => glued == Some("="),
                // A call or an index on the next line continues an expression in JavaScript; a
                // Swift statement may begin with either, and after a type annotation or a member
                // name they begin the next member: an index signature, a computed method.
                "(" | "[" => expression && language != Language::Swift,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Whether the `<` at token `index`, inside an expression, opens a type argument list —
/// `new Map<K, V>()`, `f<T>(x)`, `x as Array<T>` — rather than comparing or shifting.
///
/// It does when it is not part of `<<` or `<=`, its `>` closes it on the same line, and what
/// follows that `>` cannot be an operand (`a < b && c > d` compares). An angle that stays open
/// at a line break would hide every line break after it, so `w < 600`, `1 << 4` and
/// `a < b ? 1 : 2` are operators.
pub(super) fn opens_type_arguments(source: &str, tokens: &[Token], index: usize) -> bool {
    let glued = |other: Option<&Token>, set: &[&str]| {
        other.is_some_and(|other| {
            other.kind == TokenKind::Punctuation
                && (other.end == tokens[index].start || other.start == tokens[index].end)
                && set.contains(&other.text(source))
        })
    };
    let before = index.checked_sub(1).and_then(|before| tokens.get(before));
    if glued(tokens.get(index + 1), &["<", "="]) || glued(before, &["<"]) {
        return false;
    }
    let mut depth = 0_u32;
    for (cursor, token) in tokens.iter().enumerate().skip(index) {
        match token.kind {
            TokenKind::Newline => return false,
            TokenKind::Punctuation => {}
            _ => continue,
        }
        let adjacent_text = |at: Option<usize>| {
            at.and_then(|at| tokens.get(at))
                .filter(|other| other.end == token.start || other.start == token.end)
                .map(|other| other.text(source))
        };
        match token.text(source) {
            "<" => depth += 1,
            // `=>` and `->` are arrows, and `>=` compares.
            ">" if !matches!(adjacent_text(cursor.checked_sub(1)), Some("=" | "-"))
                && adjacent_text(Some(cursor + 1)) != Some("=") =>
            {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return no_operand_after(source, tokens, cursor + 1);
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether the code from token `from` on cannot be an operand of a comparison: the end of the
/// line, a call, a member access, a closing bracket, a separator, an arrow or a logical operator.
fn no_operand_after(source: &str, tokens: &[Token], from: usize) -> bool {
    let Some((index, next)) = tokens
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, token)| token.kind != TokenKind::Whitespace)
    else {
        return true;
    };
    match next.kind {
        TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment => true,
        TokenKind::String => next.text(source).starts_with('`'),
        TokenKind::Punctuation => match next.text(source) {
            "(" | ")" | "]" | "}" | "," | "." | ";" | "?" | ":" | "&" | "|" | "^" | "!" => true,
            "=" => tokens.get(index + 1).is_some_and(|after| {
                after.start == next.end && matches!(after.text(source), ">" | "=")
            }),
            _ => false,
        },
        _ => false,
    }
}

/// Whether the declaration starting at token `first` is a type alias — TypeScript's
/// `type A = B`, Swift's `typealias A = B` — whose `=` leads a type, not an expression.
pub(super) fn type_alias(source: &str, tokens: &[Token], first: usize) -> bool {
    let mut significant = tokens.iter().skip(first).filter(|token| !is_trivia(token));
    let mut word = significant.next();
    while word.is_some_and(|token| matches!(token.text(source), "export" | "declare")) {
        word = significant.next();
    }
    word.is_some_and(|token| matches!(token.text(source), "type" | "typealias"))
        && significant
            .next()
            .is_some_and(|name| name.kind == TokenKind::Identifier)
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

/// Whether the declaration starting at token `first`, in a language where no line break ends
/// one, is a bare name in a list — an enum constant `ALPHA,` or `Green = 2,`, a Rust variant
/// `A = 1,` — which the `,` after it ends. A declaration a keyword or a type leads never is
/// (`int a = 1, b = 2;`), nor a constructor or a variant with arguments.
pub(super) fn bare_member(source: &str, tokens: &[Token], first: usize) -> bool {
    let mut significant = tokens
        .iter()
        .enumerate()
        .skip(first)
        .filter(|(_, token)| !is_trivia(token));
    let Some((_, head)) = significant.next() else {
        return false;
    };
    head.kind == TokenKind::Identifier
        && significant.next().is_some_and(|(index, next)| {
            next.kind == TokenKind::Punctuation
                && match next.text(source) {
                    "," => true,
                    "=" => is_assignment(source, tokens, index),
                    _ => false,
                }
        })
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
