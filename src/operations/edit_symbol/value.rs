//! A variable or field whose edit only swaps one literal for another of the same kind.
//!
//! A variable or field is compared whole, value included, because what a TypeScript `const` or a
//! Rust `const` is initialised with is part of its type or reaches array lengths. That makes
//! `count: number = 0` becoming `count: number = 5` a `SIGNATURE_CHANGED`, which is not one: the
//! text callers read (the name and the type written before `=`) is the same, and so is the shape
//! of the value, only its numbers or strings differ.
//!
//! This is deliberately narrow. It holds only in JavaScript, Python and TypeScript, only for a
//! field, variable or constant, only when the text before the first `=` is the same, and only when
//! the two values have the same tokens once every number is read as any other number and every
//! string as any other string. A TypeScript declaration with no written type keeps the whole
//! comparison: its literal is its type (`const limit = 3` is the type `3`). Rust keeps it too.

use weavatrix_parse::{DeclarationKind, Language, Token, TokenKind, tokenize};

/// Whether `before` and `after`, the text of one variable or field, differ only in literals of the
/// same kind in the value after the first `=`.
pub(super) fn only_literals_change(
    language: Option<Language>,
    kind: Option<DeclarationKind>,
    before: &str,
    after: &str,
) -> bool {
    let Some(language @ (Language::JavaScript | Language::TypeScript | Language::Python)) =
        language
    else {
        return false;
    };
    if !matches!(
        kind,
        Some(DeclarationKind::Field | DeclarationKind::Variable | DeclarationKind::Constant)
    ) {
        return false;
    }
    let (Some(old), Some(new)) = (split(before, language), split(after, language)) else {
        return false;
    };
    // Without a written type a TypeScript literal is the declaration's type.
    if language == Language::TypeScript && !old.typed {
        return false;
    }
    old.head == new.head && old.value == new.value
}

/// The text of a declaration before its first `=` and the shape of its value.
struct Parts {
    head: Vec<String>,
    /// Whether the head writes a type (`: number`).
    typed: bool,
    value: Vec<String>,
}

fn split(text: &str, language: Language) -> Option<Parts> {
    let tokens = tokenize(text, language)
        .into_iter()
        .filter(|token| {
            !matches!(
                token.kind,
                TokenKind::Whitespace
                    | TokenKind::Newline
                    | TokenKind::Indent
                    | TokenKind::LineComment
                    | TokenKind::BlockComment
            )
        })
        .collect::<Vec<_>>();
    let assign = assignment(text, &tokens)?;
    let head = tokens.get(..assign)?;
    let mut value = tokens.get(assign + 1..)?;
    while value.last().is_some_and(|last| last.text(text) == ";") {
        value = value.split_last().map(|(_, rest)| rest)?;
    }
    if value.is_empty()
        || value
            .iter()
            .any(|token| token.kind == TokenKind::Unterminated)
    {
        return None;
    }
    Some(Parts {
        typed: head.iter().any(|token| token.text(text) == ":"),
        head: head
            .iter()
            .map(|token| token.text(text).to_owned())
            .collect(),
        value: value.iter().map(|token| shape(text, token)).collect(),
    })
}

/// The index of the first `=` that assigns: outside brackets, and neither part of `==`, `=>`,
/// `<=`, `>=`, `!=` nor of a compound assignment.
fn assignment(text: &str, tokens: &[Token]) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate() {
        match token.text(text) {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            "=" if depth == 0 => {
                let touches = |other: Option<&Token>, before: bool| {
                    other.is_some_and(|other| {
                        (if before {
                            other.end == token.start
                        } else {
                            other.start == token.end
                        }) && other.kind == TokenKind::Punctuation
                    })
                };
                let previous = index.checked_sub(1).and_then(|at| tokens.get(at));
                if touches(previous, true) || touches(tokens.get(index + 1), false) {
                    return None;
                }
                return Some(index);
            }
            _ => {}
        }
    }
    None
}

/// What a value token stands for: every number the same, every string the same.
fn shape(text: &str, token: &Token) -> String {
    match token.kind {
        TokenKind::Number => "#number".to_owned(),
        TokenKind::String => "#string".to_owned(),
        _ => token.text(text).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::only_literals_change;
    use weavatrix_parse::{DeclarationKind, Language};

    fn change(language: Language, before: &str, after: &str) -> bool {
        only_literals_change(Some(language), Some(DeclarationKind::Field), before, after)
    }

    #[test]
    fn a_number_for_a_number_is_a_value_change() {
        assert!(change(
            Language::TypeScript,
            "count: number = 0",
            "count: number = 5"
        ));
        assert!(change(
            Language::JavaScript,
            "static count = 0;",
            "static count = 7;"
        ));
        assert!(change(
            Language::JavaScript,
            "mask = 1 << 4",
            "mask = 1 << 5"
        ));
        assert!(change(Language::Python, "y = 0", "y = 1"));
        assert!(change(Language::Python, "name = 'a'", "name = \"b\""));
    }

    #[test]
    fn a_different_kind_of_value_or_head_is_a_signature_change() {
        assert!(!change(Language::JavaScript, "x = 0", "x = 'a'"));
        assert!(!change(Language::JavaScript, "x = 0", "x = () => 0"));
        assert!(!change(Language::JavaScript, "x = 0", "x = y"));
        assert!(!change(Language::JavaScript, "x = 0", "y = 0"));
        assert!(!change(
            Language::TypeScript,
            "x: number = 0",
            "x: string = 0"
        ));
        assert!(!change(
            Language::TypeScript,
            "x: number = 0",
            "readonly x: number = 0"
        ));
        assert!(!change(Language::JavaScript, "x = [1, 2]", "x = [1, 2, 3]"));
        assert!(!change(Language::JavaScript, "x = f(1)", "x = g(1)"));
    }

    #[test]
    fn a_typescript_literal_with_no_written_type_is_its_type() {
        assert!(!change(Language::TypeScript, "limit = 3", "limit = 4"));
        assert!(!change(
            Language::TypeScript,
            "const limit = 3",
            "const limit = 4"
        ));
    }

    #[test]
    fn rust_and_unassigned_declarations_are_compared_whole() {
        assert!(!change(
            Language::Rust,
            "const LIMIT: u32 = 3;",
            "const LIMIT: u32 = 4;"
        ));
        assert!(!change(Language::JavaScript, "count", "count"));
        assert!(!only_literals_change(
            Some(Language::JavaScript),
            Some(DeclarationKind::Class),
            "class A { x = 1 }",
            "class A { x = 2 }"
        ));
    }
}
