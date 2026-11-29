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

use weavatrix_parse::{Language, Token, TokenKind, tokenize};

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
            Self::Text => "string",
        }
    }

    /// Whether the path resolves like a module specifier: the extension may be omitted, `.js`
    /// may name a `.ts` file, and a directory names its `index` file. A URL names exactly one
    /// file.
    pub(super) const fn module(self) -> bool {
        matches!(
            self,
            Self::Import | Self::Require | Self::Mock | Self::MetaResolve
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
    let tokens = tokenize(source, language)
        .into_iter()
        .filter(|token| !token.is_trivia())
        .collect::<Vec<_>>();
    let stream = Stream {
        source,
        tokens: &tokens,
    };
    let mut sites = Sites::default();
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
    sites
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

    /// The callee whose argument list opens at `open`, when it takes a path.
    fn callee(&self, open: usize) -> Option<Kind> {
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
}
