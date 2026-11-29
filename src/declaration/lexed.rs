//! Tokens a declaration is measured over, with the Rust literals the tokenizer misreads put
//! right.
//!
//! The tokenizer scans `b"..."` as a raw string, so `b"\""` ends at the escaped quote, and it
//! scans `br"..."` and `cr"..."` as a name followed by an escaped string, so `br"\"` runs on to
//! the next quote of the file. Everything after such a literal is then read inside out: a `}` in
//! a later string closes a body, and a later `#[test]` sits inside a phantom string where no
//! attribute scan sees it.
//!
//! `proc_macro2` lexes Rust exactly, but lexing the whole file again for every declaration made
//! callers that locate every function of a file quadratic. So it runs only when the tokens hold
//! a literal of a kind the tokenizer can misread, and once per file: each thread keeps the
//! answer for the few files it was last asked about. Every literal it finds is then replaced,
//! byte for byte, by a plain string of the same length with the same line breaks, and that text
//! is tokenized again. Offsets, lines, comments and every other token stay where they were, and
//! no literal can hide code any more.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::str::FromStr;
use weavatrix_parse::{Language, Token, TokenKind, tokenize};

/// Tokens a declaration's extent can be measured over.
pub(super) struct Lexed {
    pub(super) tokens: Vec<Token>,
    /// False when the file holds a literal the tokenizer can misread and the second lexer could
    /// not lex the file either: an end measured over these tokens is not proven.
    pub(super) trusted: bool,
}

/// Literal byte ranges of one file, or `None` when it does not lex.
type Literals = Option<Rc<[(usize, usize)]>>;

/// How many files' literals each thread remembers.
const REMEMBERED: usize = 4;

thread_local! {
    static LITERALS: RefCell<Vec<(String, Literals)>> = const { RefCell::new(Vec::new()) };
    static LEXES: Cell<usize> = const { Cell::new(0) };
}

/// The tokens of `source` in `language`, a Rust file's misread literals corrected.
pub(super) fn lexed(source: &str, language: Language) -> Lexed {
    let tokens = tokenize(source, language);
    if language != Language::Rust || !misreadable(source, &tokens) {
        return Lexed {
            tokens,
            trusted: true,
        };
    }
    match rust_literals(source) {
        Some(literals) => Lexed {
            tokens: tokenize(&neutralised(source, &literals), language),
            trusted: true,
        },
        None => Lexed {
            tokens,
            trusted: false,
        },
    }
}

/// How many times this thread has run the second lexer.
#[cfg(test)]
pub(super) fn lexes() -> usize {
    LEXES.with(Cell::get)
}

/// Whether the tokens hold a literal the tokenizer can misread: a byte string with an escape in
/// it (scanned raw, so `\"` ends it), a literal glued to a prefix it scans as a name (`br"`,
/// `cr"`, `br#"`, `c"`, `b'`), or a literal or comment the file ends inside.
///
/// Plain strings, raw strings and character literals are scanned exactly, so a file holding
/// only those is never lexed twice.
fn misreadable(source: &str, tokens: &[Token]) -> bool {
    tokens
        .iter()
        .enumerate()
        .any(|(index, token)| match token.kind {
            TokenKind::Unterminated => true,
            TokenKind::String => {
                let text = token.text(source);
                text.starts_with('b') && text.contains('\\')
            }
            TokenKind::Identifier => tokens.get(index + 1).is_some_and(|next| {
                next.start == token.end
                    && (matches!(next.kind, TokenKind::String | TokenKind::Unterminated)
                        || next.text(source) == "#")
            }),
            _ => false,
        })
}

/// The byte range of every literal of a Rust file other than a number, or `None` when the file
/// does not lex. Remembered per thread for the last few files.
fn rust_literals(source: &str) -> Literals {
    let remembered = LITERALS.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(text, _)| text == source)
            .map(|(_, literals)| literals.clone())
    });
    if let Some(literals) = remembered {
        return literals;
    }
    LEXES.with(|count| count.set(count.get() + 1));
    let literals = crate::lexical::on_fresh_thread(|| lex_literals(source))
        .flatten()
        .map(Rc::from);
    LITERALS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.insert(0, (source.to_owned(), literals.clone()));
        cache.truncate(REMEMBERED);
    });
    literals
}

fn lex_literals(source: &str) -> Option<Vec<(usize, usize)>> {
    let stream = proc_macro2::TokenStream::from_str(source).ok()?;
    let mut literals = Vec::new();
    collect_literals(stream, source, &mut literals);
    literals.sort_unstable();
    Some(literals)
}

fn collect_literals(
    stream: proc_macro2::TokenStream,
    source: &str,
    literals: &mut Vec<(usize, usize)>,
) {
    for tree in stream {
        match tree {
            proc_macro2::TokenTree::Group(group) => {
                collect_literals(group.stream(), source, literals);
            }
            proc_macro2::TokenTree::Literal(literal) => {
                let range = literal.span().byte_range();
                let text = literal.to_string();
                // A doc comment comes back as the literal of a `#[doc = "..."]` the source does
                // not spell; a number has nothing in it to misread.
                if source.get(range.clone()) == Some(text.as_str())
                    && !text.starts_with(|character: char| character.is_ascii_digit())
                {
                    literals.push((range.start, range.end));
                }
            }
            proc_macro2::TokenTree::Ident(_) | proc_macro2::TokenTree::Punct(_) => {}
        }
    }
}

/// `source` with every literal replaced by a plain string of the same byte length and the same
/// line breaks: `b"\""` becomes `"  "`, which the tokenizer cannot misread.
fn neutralised(source: &str, literals: &[(usize, usize)]) -> String {
    let mut text = String::with_capacity(source.len());
    let mut cursor = 0;
    for &(start, end) in literals {
        // A literal opens and closes with an ASCII quote, `#` or prefix letter.
        let Some(inner) = source
            .get(start..end)
            .filter(|literal| start >= cursor && literal.len() >= 2)
            .and_then(|literal| literal.get(1..literal.len() - 1))
        else {
            continue;
        };
        text.push_str(&source[cursor..start]);
        text.push('"');
        for character in inner.chars() {
            if matches!(character, '\n' | '\r') {
                text.push(character);
            } else {
                text.extend(std::iter::repeat_n(' ', character.len_utf8()));
            }
        }
        text.push('"');
        cursor = end;
    }
    text.push_str(&source[cursor..]);
    text
}

#[cfg(test)]
mod tests {
    use super::{lexed, neutralised};
    use weavatrix_parse::{Language, TokenKind};

    #[test]
    fn a_neutralised_literal_keeps_its_length_and_line_breaks() {
        let source = "let a = b\"\\\"\"; let b = br\"x\ny\"; let c = 'é';";
        let a = source.find("b\"").expect("a");
        let b = source.find("br").expect("b");
        let c = source.find('\'').expect("c");
        let text = neutralised(source, &[(a, a + 5), (b, b + 7), (c, c + 4)]);
        assert_eq!(text, "let a = \"   \"; let b = \"   \n \"; let c = \"  \";");
    }

    #[test]
    fn only_a_file_with_a_misreadable_literal_is_lexed_again() {
        let plain = "fn a() -> &'static str {\n    let _c = '\"';\n    r#\"}\"#\n}\n";
        let before = super::lexes();
        let tokens = lexed(plain, Language::Rust);
        assert!(tokens.trusted);
        assert_eq!(super::lexes(), before, "nothing in it to misread");
        let misread = "fn a() -> u8 {\n    b\"\\\"\"[0]\n}\nfn b() {\n    let s = \"}\";\n}\n";
        let tokens = lexed(misread, Language::Rust);
        assert!(tokens.trusted);
        assert_eq!(super::lexes(), before + 1);
        assert!(
            tokens
                .tokens
                .iter()
                .all(|token| token.kind != TokenKind::Unterminated),
            "the phantom string is gone"
        );
        let again = lexed(misread, Language::Rust);
        assert_eq!(again.tokens.len(), tokens.tokens.len());
        assert_eq!(super::lexes(), before + 1, "the same file is lexed once");
    }

    #[test]
    fn a_misreadable_file_the_second_lexer_rejects_is_not_trusted() {
        let broken = "fn a() -> u8 {\n    b\"\\\"\"[0]\n\nfn b() {}\n";
        assert!(!lexed(broken, Language::Rust).trusted);
    }
}
