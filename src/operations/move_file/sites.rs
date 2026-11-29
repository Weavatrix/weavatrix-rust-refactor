//! Every place a JavaScript or TypeScript file names another file by a path.
//!
//! An import parser sees `import`, `export ... from`, `import()` and `require()`. A file move
//! breaks more than that: `require.resolve('./x')`, `new URL('./x', import.meta.url)`,
//! `import.meta.resolve('./x')`, and the module paths test runners take (`vi.mock('./x')`,
//! `jest.requireActual('./x')`). This walks the token stream once and classifies every string
//! literal by the call or keyword it is the first argument of, keeping its exact byte range so
//! the path can be replaced without touching the quotes or anything around it.
//!
//! Everything a move could break but nobody can rewrite is reported too: a computed argument
//! (`import(name)`, a template with `${}`, a concatenation), and the expressions that resolve
//! against the file's own location (`__dirname`, `__filename`, `import.meta.url`,
//! `import.meta.dirname`, `import.meta.filename`). A string literal in no recognized position
//! is classified [`Kind::Text`], so a caller can still notice a path that names the moved file.
//!
//! Comments hold paths too: a `JSDoc` type import (`@type {import('./core').V}`), which
//! `tsc --checkJs` resolves, and a triple-slash `<reference path="..." />`.
//!
//! The tokenizer reads a quote glued to a word (`Don't` in JSX text) or a `/` in `</p>` as the
//! start of a literal that swallows the code after it. A `'...'` or `"..."` literal cannot cross
//! a line and a regular expression cannot either, so the file is lexed again after such a stray
//! quote or slash, as `bulk_replace` does. Past [`MAX_RELEX`] of them the rest of the file is
//! unproven ([`Sites::unlexed_from`]).

use weavatrix_parse::{Language, Token, TokenKind, tokenize};

/// How many stray quotes one file is lexed again after before the rest of it is unproven.
const MAX_RELEX: usize = 64;

/// How far back a type-argument list before a call is followed (`vi.importActual<T>(...)`).
const MAX_TYPE_ARGUMENT_TOKENS: usize = 128;

/// Words after which a JavaScript literal may follow with no space: `return"x"`, `case'a'`.
const WORDS_BEFORE_A_LITERAL: [&str; 20] = [
    "return",
    "case",
    "typeof",
    "in",
    "of",
    "from",
    "import",
    "export",
    "delete",
    "void",
    "throw",
    "new",
    "else",
    "do",
    "yield",
    "await",
    "instanceof",
    "default",
    "extends",
    "satisfies",
];

/// What a literal is the path of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// `import ... from`, `export ... from`, `import '...'`, `import('...')`.
    Import,
    /// `require('...')`, `require.resolve('...')`.
    Require,
    /// A test runner's module path: `vi.mock`, `jest.mock`, `vi.importActual`, ...
    Mock,
    /// `import.meta.resolve('...')`.
    MetaResolve,
    /// `new URL('...', import.meta.url)`.
    Url,
    /// `import('...')` inside a comment: a `JSDoc` type import.
    DocImport,
    /// `/// <reference path="..." />`.
    Reference,
    /// Any other string literal.
    Text,
}

impl Kind {
    /// A stable lower-case name for reports.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Require => "require",
            Self::Mock => "mock",
            Self::MetaResolve => "import.meta.resolve",
            Self::Url => "url",
            Self::DocImport => "jsdoc import",
            Self::Reference => "reference path",
            Self::Text => "string",
        }
    }

    /// Whether the path resolves like a module specifier: the extension may be omitted, `.js`
    /// may name a `.ts` file, and a directory names its `index` file. A URL names exactly one
    /// file.
    pub(super) const fn module(self) -> bool {
        matches!(
            self,
            Self::Import | Self::Require | Self::Mock | Self::MetaResolve | Self::DocImport
        )
    }
}

/// One string literal and where its text sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Literal {
    pub(super) kind: Kind,
    /// The text between the quotes, as written.
    pub(super) value: String,
    /// Byte offset of that text; it runs to `start + value.len()`.
    pub(super) start: usize,
    /// The literal is the whole argument and spells its value exactly: no `${}`, no escape, no
    /// line break, and no `+` joining it to anything else.
    pub(super) fixed: bool,
}

/// A path-taking call whose argument is not a literal at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Computed {
    pub(super) kind: Kind,
    /// Byte range of the opening parenthesis.
    pub(super) start: usize,
    pub(super) end: usize,
}

/// An expression whose value is the file's own location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Location {
    pub(super) text: &'static str,
    pub(super) start: usize,
    pub(super) end: usize,
}

/// What one file says about paths.
#[derive(Debug, Default)]
pub(super) struct Sites {
    pub(super) literals: Vec<Literal>,
    pub(super) computed: Vec<Computed>,
    pub(super) locations: Vec<Location>,
    /// From this byte offset on, where strings and comments are is unproven: the file has more
    /// stray quotes than [`MAX_RELEX`].
    pub(super) unlexed_from: Option<usize>,
}

/// Test-runner functions whose first argument is a module path.
const MOCKS: [&str; 13] = [
    "mock",
    "doMock",
    "unmock",
    "doUnmock",
    "dontMock",
    "importActual",
    "importMock",
    "requireActual",
    "requireMock",
    "setMock",
    "createMockFromModule",
    "genMockFromModule",
    "deepUnmock",
];

/// Objects that carry [`MOCKS`].
const RUNNERS: [&str; 3] = ["vi", "jest", "vitest"];

/// Reads every path site of a JavaScript or TypeScript file.
pub(super) fn scan(path: &str, source: &str) -> Sites {
    let language = if is_typescript(path) {
        Language::TypeScript
    } else {
        Language::JavaScript
    };
    let (lexed, unlexed_from) = lex(source, language);
    let mut sites = Sites {
        unlexed_from,
        ..Sites::default()
    };
    for comment in lexed
        .iter()
        .filter(|token| matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
    {
        sites.literals.extend(comment_literals(source, comment));
    }
    let tokens = lexed
        .into_iter()
        .filter(|token| !token.is_trivia())
        .collect::<Vec<_>>();
    let stream = Stream {
        source,
        tokens: &tokens,
    };
    let mut bases = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::String {
            let (kind, base) = stream.classify(index);
            bases.extend(base);
            if let Some(literal) = stream.literal(index, kind) {
                sites.literals.push(literal);
            }
        } else if stream.punct(index, "(")
            && let Some(kind) = stream.callee(index)
            && !stream.literal_argument(index)
        {
            sites.computed.push(Computed {
                kind,
                start: token.start,
                end: token.end,
            });
        }
    }
    sites.locations = stream.locations(&bases);
    sites.literals.sort_by_key(|literal| literal.start);
    sites
}

/// Every token of `source`, the file lexed again after each stray quote or slash (dropped), and
/// where the lexing stopped being trusted when there were more than [`MAX_RELEX`].
fn lex(source: &str, language: Language) -> (Vec<Token>, Option<usize>) {
    let mut tokens = Vec::new();
    let mut base = 0;
    for _ in 0..=MAX_RELEX {
        let rest = source.get(base..).unwrap_or_default();
        let part = tokenize(rest, language);
        let stray = part
            .iter()
            .position(|token| misread(source, base + token.start, base + token.end, token.kind));
        let cut = stray.unwrap_or(part.len());
        tokens.extend(part.iter().take(cut).cloned().map(|mut token| {
            token.start += base;
            token.end += base;
            token
        }));
        let Some(stray) = stray else {
            return (tokens, None);
        };
        // The quote or slash opens no literal; what follows it is lexed again as code. Both are
        // one byte, so the next offset is a character boundary.
        base += part.get(stray).map_or(rest.len(), |token| token.start) + 1;
    }
    (tokens, Some(base))
}

/// Whether the token `start..end` is a literal the tokenizer misread: a quoted string that
/// crosses a line or never closes, a quote glued to a word, or a regular expression that crosses
/// a line or never closes.
fn misread(source: &str, start: usize, end: usize, kind: TokenKind) -> bool {
    let Some(text) = source.get(start..end) else {
        return false;
    };
    match (kind, text.as_bytes().first()) {
        (TokenKind::String | TokenKind::Unterminated, Some(&quote @ (b'\'' | b'"'))) => {
            glued_to_word(source, start) || !closes_on_its_line(text.as_bytes(), quote)
        }
        (TokenKind::Regex | TokenKind::Unterminated, Some(b'/')) if !text.starts_with("/*") => {
            !regex_closes_on_its_line(text.as_bytes())
        }
        _ => false,
    }
}

/// Whether a quoted literal ends at its own closing quote without crossing a line. A backslash
/// before a line end continues the line.
fn closes_on_its_line(text: &[u8], quote: u8) -> bool {
    let mut index = 1;
    while let Some(&byte) = text.get(index) {
        match byte {
            b'\\' => {
                index += if text.get(index + 1..index + 3) == Some(b"\r\n") {
                    3
                } else {
                    2
                };
            }
            b'\n' | b'\r' => return false,
            _ if byte == quote => return index + 1 == text.len(),
            _ => index += 1,
        }
    }
    false
}

/// Whether a regular expression literal closes on its line, flags allowed after it.
fn regex_closes_on_its_line(text: &[u8]) -> bool {
    let mut index = 1;
    let mut class = false;
    while let Some(&byte) = text.get(index) {
        match byte {
            b'\n' | b'\r' => return false,
            b'\\' if matches!(text.get(index + 1), Some(b'\n' | b'\r')) => return false,
            b'\\' => index += 2,
            b'[' => {
                class = true;
                index += 1;
            }
            b']' => {
                class = false;
                index += 1;
            }
            b'/' if !class => {
                return text
                    .get(index + 1..)
                    .is_some_and(|flags| flags.iter().all(u8::is_ascii_alphabetic));
            }
            _ => index += 1,
        }
    }
    false
}

/// Whether the quote at `start` follows a word with no space, which no literal does except
/// after a keyword.
fn glued_to_word(source: &str, start: usize) -> bool {
    let before = source.get(..start).unwrap_or_default();
    let word_start = before
        .char_indices()
        .rev()
        .take_while(|(_, character)| {
            character.is_alphanumeric() || *character == '_' || *character == '$'
        })
        .last()
        .map(|(index, _)| index);
    word_start.is_some_and(|word_start| {
        !WORDS_BEFORE_A_LITERAL.contains(&before.get(word_start..).unwrap_or_default())
    })
}

/// The paths a comment holds: `JSDoc` `import('...')` type imports and a triple-slash
/// `<reference path="..." />`.
fn comment_literals(source: &str, comment: &Token) -> Vec<Literal> {
    let text = comment.text(source);
    let mut found = Vec::new();
    let mut offset = 0;
    while let Some(at) = text.get(offset..).and_then(|rest| rest.find("import(")) {
        let start = offset + at;
        offset = start + "import(".len();
        let glued = text
            .get(..start)
            .and_then(|head| head.chars().next_back())
            .is_some_and(|character| {
                character.is_alphanumeric() || matches!(character, '_' | '$' | '.')
            });
        if !glued && let Some(literal) = quoted(text, offset, Kind::DocImport, comment.start) {
            found.push(literal);
        }
    }
    if comment.kind == TokenKind::LineComment
        && text.starts_with("///")
        && let Some(reference) = text.find("<reference")
        && let Some(path) = text.get(reference..).and_then(|rest| rest.find("path="))
        && let Some(literal) = quoted(
            text,
            reference + path + "path=".len(),
            Kind::Reference,
            comment.start,
        )
    {
        found.push(literal);
    }
    found
}

/// The quoted value at `text[at..]`, after optional spaces, as a literal of `kind`; `base` is
/// the byte offset of `text` in the file.
fn quoted(text: &str, at: usize, kind: Kind, base: usize) -> Option<Literal> {
    let rest = text.get(at..)?;
    let trimmed = rest.trim_start_matches([' ', '\t']);
    let open = at + rest.len() - trimmed.len();
    let quote = trimmed
        .chars()
        .next()
        .filter(|quote| matches!(quote, '\'' | '"' | '`'))?;
    let body = trimmed.get(1..)?;
    let value = body.get(..body.find(quote)?)?;
    if value.contains(['\n', '\r']) {
        return None;
    }
    Some(Literal {
        kind,
        value: value.to_owned(),
        start: base + open + 1,
        fixed: !value.contains('\\') && !value.contains("${"),
    })
}

fn is_typescript(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(
            extension.to_ascii_lowercase().as_str(),
            "ts" | "tsx" | "mts" | "cts"
        )
    })
}

/// The code tokens of one file, trivia removed.
struct Stream<'a> {
    source: &'a str,
    tokens: &'a [Token],
}

impl Stream<'_> {
    fn kind(&self, index: usize) -> Option<TokenKind> {
        self.tokens.get(index).map(|token| token.kind)
    }

    fn text(&self, index: usize) -> &str {
        self.tokens
            .get(index)
            .map_or("", |token| token.text(self.source))
    }

    fn word(&self, index: Option<usize>, word: &str) -> bool {
        index.is_some_and(|index| {
            self.kind(index) == Some(TokenKind::Identifier) && self.text(index) == word
        })
    }

    fn word_in(&self, index: Option<usize>, words: &[&str]) -> bool {
        index.is_some_and(|index| {
            self.kind(index) == Some(TokenKind::Identifier) && words.contains(&self.text(index))
        })
    }

    fn punct(&self, index: usize, mark: &str) -> bool {
        self.kind(index) == Some(TokenKind::Punctuation) && self.text(index) == mark
    }

    fn punct_at(&self, index: Option<usize>, mark: &str) -> bool {
        index.is_some_and(|index| self.punct(index, mark))
    }

    /// The `<` of a type-argument list that closes just before `open`
    /// (`vi.importActual<typeof import('./x')>('./x')`), or `open` when there is none.
    fn before_type_arguments(&self, open: usize) -> usize {
        let Some(mut index) = open.checked_sub(1) else {
            return open;
        };
        if !(self.kind(index) == Some(TokenKind::Punctuation) && self.text(index).starts_with('>'))
        {
            return open;
        }
        let floor = index.saturating_sub(MAX_TYPE_ARGUMENT_TOKENS);
        let mut depth = 0_usize;
        loop {
            if self.kind(index) == Some(TokenKind::Punctuation) {
                let text = self.text(index);
                if text == ";" {
                    return open;
                }
                if text != "=>" {
                    depth += text.matches('>').count();
                    let opens = text.matches('<').count();
                    if opens > depth {
                        return open;
                    }
                    depth -= opens;
                    if depth == 0 {
                        return index;
                    }
                }
            }
            if index <= floor {
                return open;
            }
            index -= 1;
        }
    }

    /// The callee whose argument list opens at `open`, when it takes a path.
    fn callee(&self, open: usize) -> Option<Kind> {
        let open = self.before_type_arguments(open);
        let back = |steps: usize| open.checked_sub(steps);
        let not_member = |steps: usize| !self.punct_at(back(steps), ".");
        if self.word(back(1), "import") && not_member(2) {
            return Some(Kind::Import);
        }
        if self.word(back(1), "require") && not_member(2) {
            return Some(Kind::Require);
        }
        if self.word(back(1), "resolve") && self.punct_at(back(2), ".") {
            if self.word(back(3), "require") && not_member(4) {
                return Some(Kind::Require);
            }
            if self.word(back(3), "meta")
                && self.punct_at(back(4), ".")
                && self.word(back(5), "import")
            {
                return Some(Kind::MetaResolve);
            }
        }
        if self.word_in(back(1), &MOCKS)
            && self.punct_at(back(2), ".")
            && self.word_in(back(3), &RUNNERS)
        {
            return Some(Kind::Mock);
        }
        None
    }

    /// Whether the call opening at `open` takes a string literal, or an `import('...')` whose
    /// literal is a site of its own (`vi.mock(import('./x'))`).
    fn literal_argument(&self, open: usize) -> bool {
        self.kind(open + 1) == Some(TokenKind::String)
            || (self.word(Some(open + 1), "import")
                && self.punct(open + 2, "(")
                && self.kind(open + 3) == Some(TokenKind::String))
    }

    /// What the string literal at `index` is the path of, and the offset of the
    /// `import.meta.url` it is resolved against, for a URL.
    fn classify(&self, index: usize) -> (Kind, Option<usize>) {
        let back = |steps: usize| index.checked_sub(steps);
        if self.word(back(1), "from")
            || (self.word(back(1), "import") && !self.punct_at(back(2), "."))
        {
            return (Kind::Import, None);
        }
        if !self.punct_at(back(1), "(") {
            return (Kind::Text, None);
        }
        if let Some(kind) = back(1).and_then(|open| self.callee(open)) {
            return (kind, None);
        }
        if self.word(back(2), "URL") && self.word(back(3), "new") {
            let base = index + 2;
            if self.punct(index + 1, ",")
                && self.word(Some(base), "import")
                && self.punct(base + 1, ".")
                && self.word(Some(base + 2), "meta")
                && self.punct(base + 3, ".")
                && self.word(Some(base + 4), "url")
            {
                return (Kind::Url, self.tokens.get(base).map(|token| token.start));
            }
        }
        (Kind::Text, None)
    }

    fn literal(&self, index: usize, kind: Kind) -> Option<Literal> {
        let token = self.tokens.get(index)?;
        let raw = token.text(self.source);
        let quote = raw.chars().next()?;
        if !matches!(quote, '\'' | '"' | '`') || raw.len() < 2 || !raw.ends_with(quote) {
            return None;
        }
        let value = raw.get(1..raw.len() - 1)?.to_owned();
        let joined =
            self.punct(index + 1, "+") || index.checked_sub(1).is_some_and(|i| self.punct(i, "+"));
        let computed = joined
            || value.contains('\\')
            || value.contains('\n')
            || (quote == '`' && value.contains("${"));
        Some(Literal {
            kind,
            value,
            start: token.start + 1,
            fixed: !computed,
        })
    }

    /// `__dirname`, `__filename` and `import.meta.{url,dirname,filename}`, except an
    /// `import.meta.url` that is the base of a literal URL (offsets in `bases`).
    fn locations(&self, bases: &[usize]) -> Vec<Location> {
        let mut found = Vec::new();
        for (index, token) in self.tokens.iter().enumerate() {
            let member = index.checked_sub(1).is_some_and(|i| self.punct(i, "."));
            let start = token.start;
            if !member {
                for name in ["__dirname", "__filename"] {
                    if self.word(Some(index), name) {
                        found.push(Location {
                            text: name,
                            start,
                            end: token.end,
                        });
                    }
                }
            }
            if member
                || !self.word(Some(index), "import")
                || !self.punct(index + 1, ".")
                || !self.word(Some(index + 2), "meta")
                || !self.punct(index + 3, ".")
                || bases.contains(&start)
            {
                continue;
            }
            let property = match self.text(index + 4) {
                "url" => "import.meta.url",
                "dirname" => "import.meta.dirname",
                "filename" => "import.meta.filename",
                _ => continue,
            };
            if let Some(last) = self.tokens.get(index + 4) {
                found.push(Location {
                    text: property,
                    start,
                    end: last.end,
                });
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, scan};

    fn kinds(source: &str) -> Vec<(Kind, String, bool)> {
        scan("a.mjs", source)
            .literals
            .into_iter()
            .map(|literal| (literal.kind, literal.value, literal.fixed))
            .collect()
    }

    #[test]
    fn every_path_position_is_classified() {
        let source = "import a from './a.js'\nimport './side.js'\nexport * from \"./star.js\"\n\
                      const b = require('./b.cjs')\nconst c = require.resolve('./c.js')\n\
                      const d = await import('./d.js')\nvi.mock('./e.js')\n\
                      jest.requireActual('./f.js')\nconst g = import.meta.resolve('./g.js')\n\
                      const h = new URL('./h.txt', import.meta.url)\nconst i = './i.js'\n\
                      const j = new URL('./j.txt', base)\n";
        assert_eq!(
            kinds(source)
                .into_iter()
                .map(|(kind, value, _)| (kind, value))
                .collect::<Vec<_>>(),
            [
                (Kind::Import, "./a.js"),
                (Kind::Import, "./side.js"),
                (Kind::Import, "./star.js"),
                (Kind::Require, "./b.cjs"),
                (Kind::Require, "./c.js"),
                (Kind::Import, "./d.js"),
                (Kind::Mock, "./e.js"),
                (Kind::Mock, "./f.js"),
                (Kind::MetaResolve, "./g.js"),
                (Kind::Url, "./h.txt"),
                (Kind::Text, "./i.js"),
                (Kind::Text, "./j.txt"),
            ]
            .map(|(kind, value)| (kind, value.to_owned()))
            .to_vec()
        );
    }

    #[test]
    fn computed_paths_are_not_fixed() {
        let found = kinds("import(`./locales/${name}.js`)\nrequire('./a' + name)\n");
        assert!(found.iter().all(|(_, _, fixed)| !fixed), "{found:?}");
        let sites = scan(
            "a.mjs",
            "import(name)\nrequire(path)\nvi.mock(import('./x.js'))\n",
        );
        assert_eq!(sites.computed.len(), 2, "{:?}", sites.computed);
    }

    #[test]
    fn location_expressions_are_found_except_a_literal_url_base() {
        let sites = scan(
            "a.mjs",
            "const a = __dirname\nconst b = new URL('./x', import.meta.url)\nconst c = import.meta.url\nconst d = obj.__dirname\n",
        );
        let texts = sites
            .locations
            .iter()
            .map(|location| location.text)
            .collect::<Vec<_>>();
        assert_eq!(texts, ["__dirname", "import.meta.url"]);
    }

    #[test]
    fn a_stray_quote_in_jsx_text_does_not_hide_a_later_import() {
        let found = scan(
            "a.jsx",
            "export const N = () => <p>Don't panic</p>\nexport const C = lazy(() => import('./Core'))\n",
        );
        assert!(
            found
                .literals
                .iter()
                .any(|literal| literal.kind == Kind::Import && literal.value == "./Core"),
            "{found:?}"
        );
        assert_eq!(found.unlexed_from, None);
    }

    #[test]
    fn a_runner_call_with_type_arguments_takes_a_module_path() {
        let found = kinds(
            "const a = await vi.importActual<typeof import('./dep')>('./dep')\n\
             const b = jest.requireActual<Map<string, Array<number>>>('./x')\n",
        );
        assert_eq!(
            found
                .into_iter()
                .map(|(kind, value, _)| (kind, value))
                .collect::<Vec<_>>(),
            [
                (Kind::Import, "./dep"),
                (Kind::Mock, "./dep"),
                (Kind::Mock, "./x")
            ]
            .map(|(kind, value)| (kind, value.to_owned()))
            .to_vec()
        );
    }

    #[test]
    fn comments_hold_type_imports_and_reference_paths() {
        let found = kinds(
            "/// <reference path=\"./globals.d.ts\" />\n/** @type {import('./core').V} */\nexport const a = 1 // reimport('./no')\n",
        );
        assert_eq!(
            found
                .into_iter()
                .map(|(kind, value, _)| (kind, value))
                .collect::<Vec<_>>(),
            [
                (Kind::Reference, "./globals.d.ts"),
                (Kind::DocImport, "./core")
            ]
            .map(|(kind, value)| (kind, value.to_owned()))
            .to_vec()
        );
    }
}
