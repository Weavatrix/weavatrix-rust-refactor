//! JSX in JavaScript and TypeScript files.
//!
//! The tokenizer knows no JSX. Text between tags is read as code there, so a URL
//! (`see http://x`), a glob (`copies src/* into dist`) or prose (`a // b`) in it opens a comment
//! that hides the expression after it, or, left unclosed, every later line of the file; an
//! apostrophe (`it's`) opens a string. This reader walks a script the tokenizer's way until a `<`
//! opens an element where an expression may start, reads the element by JSX's rules, and resumes
//! the tokenizer after it:
//!
//! * text children and quoted attribute values are text ([`Kind::Markup`]): a quote, `//` or
//!   `/*` in them opens nothing;
//! * tag names, attribute names and TypeScript type arguments (`<Select<Item> />`) are code;
//! * a `{...}` expression container (a child, an attribute value, a spread) is code, read again
//!   the same way: comments exist only there, and it may hold elements of its own.
//!
//! A `<` that may open an element but does not read as one is type syntax when it has that
//! shape (`<T,>`, `<T = U>`, `<const T,>`, `<T extends U>`, `<T>(x: T) => T`, a call signature
//! `<T>(x: T): T`), and the tokenizer reads on. Anything else is JSX this reader cannot read with
//! certainty: from that `<` on, the file is [`Kind::Unread`], which every caller treats as code —
//! never as a comment or a string a scan may skip. So is markup nested deeper than
//! [`MAX_DEPTH`], and any `<` that fails as an element once the file's step budget is spent.
//!
//! An element with children ends in a closing tag that names it, so an element whose name no
//! `</name` after it spells fails at once, before its children are read: a TypeScript function
//! type (`type F = <T>(v: T) => T`) costs no read of the file after it. Every other failed try
//! spends the budget by what it reads, text and the paren scan of a signature included, so
//! failing `<`s cannot make the read quadratic.

use super::{Kind, Region, emit_string, is_comment_start, naive_close, push, template_fields};
use std::collections::BTreeMap;
use weavatrix_parse::{Language, TokenKind, Tokenizer};

/// How deep elements and expression containers may nest before the reader stops trusting
/// itself. Real markup stays far below; the bound keeps a pathological file off the stack.
const MAX_DEPTH: u32 = 96;

/// Keywords after which an expression, and so an element, may start.
const OPERAND_KEYWORDS: [&str; 14] = [
    "return", "yield", "await", "case", "default", "else", "do", "in", "of", "typeof", "void",
    "delete", "throw", "new",
];

/// Whether a file with this extension may hold JSX: `.jsx`, `.tsx`, and the JavaScript
/// extensions, where React projects write it too. A `.ts` file cannot: `<T>value` there is a
/// type assertion.
pub(super) fn allowed(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "jsx" | "tsx" | "js" | "mjs" | "cjs"
    )
}

/// The regions of a script file that may hold JSX, sorted.
pub(super) fn regions(source: &str, language: Language) -> Vec<Region> {
    read(source, language).0
}

/// Where a script file's JSX is: the tags (`<Name attr={x}>`, `</Name>`, `<a />`, each from its
/// `<` to the end of its `>`) and the expression containers (`{...}`, each from its `{` to the
/// end of its `}`) the reader read with certainty, each list sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    pub tags: Vec<(usize, usize)>,
    pub containers: Vec<(usize, usize)>,
}

/// The JSX [`Layout`] of a script file that may hold JSX.
pub(super) fn layout(source: &str, language: Language) -> Layout {
    read(source, language).1
}

/// Reads a script file for its regions and its JSX layout.
fn read(source: &str, language: Language) -> (Vec<Region>, Layout) {
    let mut reader = Reader {
        source,
        language,
        out: Vec::new(),
        budget: source.len().saturating_mul(4).saturating_add(4096),
        closers: closers(source),
        layout: Layout::default(),
    };
    if let Err(from) = reader.code(0, 0, false) {
        reader.out.retain(|region| region.end <= from);
        push(&mut reader.out, from, source.len(), Kind::Unread);
        reader.layout.tags.retain(|(_, end)| *end <= from);
        reader.layout.containers.retain(|(_, end)| *end <= from);
    }
    reader.out.sort_unstable_by_key(|region| region.start);
    reader.layout.tags.sort_unstable();
    reader.layout.containers.sort_unstable();
    (reader.out, reader.layout)
}

/// What a `<` that may open an element turned out to be.
enum Opening {
    /// An element, ending at this offset.
    Element(usize),
    /// Type syntax: the tokenizer reads on.
    TypeSyntax,
    /// Neither, with certainty.
    Unread,
}

/// What the last significant token was, for deciding whether a `<` may open an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Before {
    /// Nothing, an operator, an opening bracket or a keyword that takes an operand: an
    /// expression may start here.
    Operand,
    /// Something that ends a value: a `<` after it compares or opens type arguments.
    Value,
}

struct Reader<'s> {
    source: &'s str,
    language: Language,
    out: Vec<Region>,
    /// Steps left for reading elements. Every element attempt spends one per token or tag part
    /// it reads and one per byte of text, and a signature's paren scan one per byte, so a file
    /// whose `<`s keep failing as JSX cannot make the read quadratic: once the budget is gone,
    /// an element that does not read is unread rather than tried again as something else.
    budget: usize,
    /// Every name a closing tag spells (empty for `</>`), with the offset of the last one.
    closers: BTreeMap<&'s str, usize>,
    /// The tags and containers read so far; an element that does not read takes its own back.
    layout: Layout,
}

impl Reader<'_> {
    /// Spends one step of the element budget; `false` once it is gone.
    fn spend(&mut self) -> bool {
        self.spend_many(1)
    }

    /// Spends `steps` steps of the element budget; `false` once it is gone.
    fn spend_many(&mut self, steps: usize) -> bool {
        self.budget = self.budget.saturating_sub(steps);
        self.budget > 0
    }

    /// Reads script code from `from`. In an expression container (`container`) it stops at the
    /// `}` that closes the container and returns that brace's offset; at the top level it reads
    /// to the end of the file and returns its length.
    ///
    /// `Err` carries an offset from which nothing is certain: at the top level, the `<` of an
    /// element that does not read; in a container, anything that keeps the container from
    /// closing.
    fn code(&mut self, from: usize, depth: u32, container: bool) -> Result<usize, usize> {
        let source = self.source;
        let mut resume = from;
        let mut braces = 0_u32;
        let mut before = Before::Operand;
        'read: loop {
            let fragment = source.get(resume..).unwrap_or_default();
            let base = resume;
            let mut previous: Option<(usize, &str)> = None;
            for token in Tokenizer::new(fragment, self.language) {
                let (start, end) = (base + token.start, base + token.end);
                let text = token.text(fragment);
                if container && !self.spend() {
                    return Err(start);
                }
                if token.kind != TokenKind::Punctuation {
                    if let Some(next) =
                        self.trivia_or_literal(&token, text, start, end, container)?
                    {
                        before = next;
                        previous = None;
                    }
                    continue;
                }
                match text {
                    "{" => braces += 1,
                    "}" if braces == 0 && container => return Ok(start),
                    "}" => braces = braces.saturating_sub(1),
                    "<" if before == Before::Operand && opens_element(source, end) => {
                        match self.opening(start, end, depth) {
                            Opening::Element(after) => {
                                resume = after;
                                before = Before::Value;
                                continue 'read;
                            }
                            Opening::TypeSyntax => {}
                            Opening::Unread => return Err(start),
                        }
                    }
                    _ => {}
                }
                before = after_punctuation(text, previous, start);
                previous = Some((end, text));
            }
            break;
        }
        if container {
            Err(source.len())
        } else {
            Ok(source.len())
        }
    }

    /// Records a token other than punctuation. `Ok(None)` for trivia, which leaves what came
    /// before as it was; otherwise what the token leaves before the next one. `Err` for a
    /// literal or comment a container never sees the end of.
    fn trivia_or_literal(
        &mut self,
        token: &weavatrix_parse::Token,
        text: &str,
        start: usize,
        end: usize,
        container: bool,
    ) -> Result<Option<Before>, usize> {
        match token.kind {
            TokenKind::Whitespace | TokenKind::Newline | TokenKind::Indent => Ok(None),
            TokenKind::LineComment | TokenKind::BlockComment => {
                push(&mut self.out, start, end, Kind::Comment);
                Ok(None)
            }
            TokenKind::Unterminated if container => Err(start),
            TokenKind::Unterminated if is_comment_start(text, self.language) => {
                push(&mut self.out, start, end, Kind::Comment);
                Ok(None)
            }
            TokenKind::String | TokenKind::Unterminated => {
                self.literal(start, end);
                Ok(Some(Before::Value))
            }
            TokenKind::Regex => {
                push(&mut self.out, start, end, Kind::Text);
                Ok(Some(Before::Value))
            }
            TokenKind::Identifier if OPERAND_KEYWORDS.contains(&text) => Ok(Some(Before::Operand)),
            _ => Ok(Some(Before::Value)),
        }
    }

    /// Reads what the `<` at `start` opens, where an element may start.
    fn opening(&mut self, start: usize, end: usize, depth: u32) -> Opening {
        let source = self.source;
        if type_parameters(source, end) {
            return Opening::TypeSyntax;
        }
        let mark = self.out.len();
        let tags = self.layout.tags.len();
        let containers = self.layout.containers.len();
        if let Some(after) = self.element(start, depth + 1) {
            return Opening::Element(after);
        }
        self.out.truncate(mark);
        self.layout.tags.truncate(tags);
        self.layout.containers.truncate(containers);
        if self.budget == 0 {
            return Opening::Unread;
        }
        let (signature, scanned) = generic_signature(source, start, self.budget);
        if self.spend_many(scanned) && signature {
            Opening::TypeSyntax
        } else {
            Opening::Unread
        }
    }

    /// A string, template or unterminated literal token: text, with a template's `${...}`
    /// fields as interpolated code.
    fn literal(&mut self, start: usize, end: usize) {
        let fields = if self.source[start..end].starts_with('`') {
            template_fields(self.source, start, end)
        } else {
            Vec::new()
        };
        emit_string(
            &mut self.out,
            self.source,
            start,
            end,
            0,
            &fields,
            Some(self.language),
        );
    }

    /// Reads the element whose `<` is at `at`; the offset after it, or `None` when it does not
    /// read as one.
    fn element(&mut self, at: usize, depth: u32) -> Option<usize> {
        if depth > MAX_DEPTH {
            return None;
        }
        let source = self.source;
        let bytes = source.as_bytes();
        let open = at + 1;
        if bytes.get(open) == Some(&b'>') {
            self.layout.tags.push((at, open + 1));
            return self.children(open + 1, "", depth);
        }
        let name_end = name_end(source, open)?;
        let name = &source[open..name_end];
        let mut index = type_arguments(source, name_end)?;
        loop {
            if !self.spend() {
                return None;
            }
            index = self.tag_trivia(index)?;
            match *bytes.get(index)? {
                b'/' => {
                    let closed = bytes.get(index + 1) == Some(&b'>');
                    if closed {
                        self.layout.tags.push((at, index + 2));
                    }
                    return closed.then_some(index + 2);
                }
                b'>' => {
                    self.layout.tags.push((at, index + 1));
                    return self.children(index + 1, name, depth);
                }
                b'{' => index = self.container(index, depth)?,
                _ => index = self.attribute(index, depth)?,
            }
        }
    }

    /// Whitespace and comments inside a tag, from `from`; the offset after them.
    fn tag_trivia(&mut self, from: usize) -> Option<usize> {
        let source = self.source;
        let bytes = source.as_bytes();
        let mut index = from;
        loop {
            while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                index += 1;
            }
            let rest = &bytes[index.min(bytes.len())..];
            if rest.starts_with(b"//") {
                let end = source[index..]
                    .find('\n')
                    .map_or(source.len(), |offset| index + offset);
                push(&mut self.out, index, end, Kind::Comment);
                index = end;
            } else if rest.starts_with(b"/*") {
                let end = index + 2 + source[index + 2..].find("*/")? + 2;
                push(&mut self.out, index, end, Kind::Comment);
                index = end;
            } else {
                return Some(index);
            }
        }
    }

    /// One attribute from its name at `from`: `name`, `name="text"`, `name='text'`,
    /// `name={code}` or `name=<element />`.
    fn attribute(&mut self, from: usize, depth: u32) -> Option<usize> {
        let source = self.source;
        let bytes = source.as_bytes();
        let mut index = skip_whitespace(bytes, name_end(source, from)?);
        if bytes.get(index) != Some(&b'=') {
            return Some(index);
        }
        index = skip_whitespace(bytes, index + 1);
        match *bytes.get(index)? {
            quote @ (b'"' | b'\'') => {
                let close = index + 1 + source[index + 1..].find(char::from(quote))?;
                if !self.spend_many(close - index) {
                    return None;
                }
                push(&mut self.out, index, close + 1, Kind::Markup);
                Some(close + 1)
            }
            b'{' => self.container(index, depth),
            b'<' => self.element(index, depth + 1),
            _ => None,
        }
    }

    /// The children of an element named `name` (empty for a fragment), from `from` to the end
    /// of its closing tag. `None` at once when no closing tag after `from` names it.
    fn children(&mut self, from: usize, name: &str, depth: u32) -> Option<usize> {
        if self.closers.get(name).is_none_or(|last| *last < from) {
            return None;
        }
        let source = self.source;
        let bytes = source.as_bytes();
        let mut index = from;
        loop {
            if !self.spend() {
                return None;
            }
            match *bytes.get(index)? {
                b'<' if bytes.get(index + 1) == Some(&b'/') => {
                    let after = closing_tag(source, index + 2, name)?;
                    self.layout.tags.push((index, after));
                    return Some(after);
                }
                b'<' => index = self.element(index, depth + 1)?,
                b'{' => index = self.container(index, depth + 1)?,
                _ => {
                    let end = source[index..]
                        .find(['<', '{'])
                        .map_or(source.len(), |offset| index + offset);
                    if !self.spend_many(end - index) {
                        return None;
                    }
                    push(&mut self.out, index, end, Kind::Markup);
                    index = end;
                }
            }
        }
    }

    /// The expression container whose `{` is at `at`; the offset after its `}`.
    fn container(&mut self, at: usize, depth: u32) -> Option<usize> {
        if depth > MAX_DEPTH {
            return None;
        }
        let after = self.code(at + 1, depth, true).ok().map(|close| close + 1)?;
        self.layout.containers.push((at, after));
        Some(after)
    }
}

/// What a punctuation token leaves before the next one: a closing bracket and a postfix `++` or
/// `--` end a value; anything else expects an operand.
fn after_punctuation(text: &str, previous: Option<(usize, &str)>, start: usize) -> Before {
    let postfix = matches!(text, "+" | "-")
        && previous.is_some_and(|(end, previous)| end == start && previous == text);
    if postfix || matches!(text, ")" | "]" | "}") {
        Before::Value
    } else {
        Before::Operand
    }
}

fn is_name_start(character: char) -> bool {
    character.is_alphabetic() || character == '_' || character == '$'
}

/// Whether the text after a `<` can begin an element: a name, or `>` for a fragment.
fn opens_element(source: &str, after: usize) -> bool {
    source
        .get(after..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|next| next == '>' || is_name_start(next))
}

/// The end of a JSX name starting at `from`: an identifier that may also hold `-` (custom
/// elements, `aria-label`), `.` (`Widget.Item`) and `:` (`svg:rect`, `xlink:href`).
fn name_end(source: &str, from: usize) -> Option<usize> {
    let rest = source.get(from..)?;
    if !rest.chars().next().is_some_and(is_name_start) {
        return None;
    }
    let length = rest
        .char_indices()
        .find(|&(_, character)| {
            !(character.is_alphanumeric() || matches!(character, '_' | '$' | '-' | '.' | ':'))
        })
        .map_or(rest.len(), |(index, _)| index);
    Some(from + length)
}

/// The offset after TypeScript type arguments right after a tag name (`<Select<Item>`), or
/// `from` itself when there are none.
fn type_arguments(source: &str, from: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(from) != Some(&b'<') {
        return Some(from);
    }
    let mut depth = 0_u32;
    for (offset, byte) in bytes.get(from..)?.iter().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(from + offset + 1);
                }
            }
            b'{' | b'}' | b';' => return None,
            _ => {}
        }
    }
    None
}

fn skip_whitespace(bytes: &[u8], from: usize) -> usize {
    let mut index = from;
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

/// The closing tag after its `</`, which must name `name`; the offset after its `>`.
fn closing_tag(source: &str, from: usize, name: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let start = skip_whitespace(bytes, from);
    let end = if name.is_empty() {
        start
    } else {
        name_end(source, start)?
    };
    if source.get(start..end)? != name {
        return None;
    }
    let close = skip_whitespace(bytes, end);
    (bytes.get(close) == Some(&b'>')).then_some(close + 1)
}

/// The identifier at `from` and the offset after it, or `None` when none starts there.
fn identifier(source: &str, from: usize) -> Option<usize> {
    let rest = source.get(from..)?;
    if !rest.chars().next().is_some_and(is_name_start) {
        return None;
    }
    let length = rest
        .char_indices()
        .find(|&(_, character)| !(character.is_alphanumeric() || matches!(character, '_' | '$')))
        .map_or(rest.len(), |(index, _)| index);
    Some(from + length)
}

/// Every name a closing tag spells — `</name`, `</ name`, or empty for `</>` — with the offset
/// of the last one. An element with children can only close where its name is spelled so.
fn closers(source: &str) -> BTreeMap<&str, usize> {
    let bytes = source.as_bytes();
    let mut last = BTreeMap::new();
    for (at, _) in source.match_indices("</") {
        let start = skip_whitespace(bytes, at + 2);
        let end = if bytes.get(start) == Some(&b'>') {
            start
        } else if let Some(end) = name_end(source, start) {
            end
        } else {
            continue;
        };
        if let Some(name) = source.get(start..end) {
            last.insert(name, at);
        }
    }
    last
}

/// Whether the text after a `<` is a type parameter list as TypeScript reads one in a `.tsx`
/// file before trying JSX: `<T,`, `<T =`, `<T extends U`, each maybe after a `const` modifier.
fn type_parameters(source: &str, after: usize) -> bool {
    let bytes = source.as_bytes();
    let mut first = skip_whitespace(bytes, after);
    if let Some(end) = identifier(source, first)
        && source.get(first..end) == Some("const")
    {
        let next = skip_whitespace(bytes, end);
        if next > end && identifier(source, next).is_some() {
            first = next;
        }
    }
    let Some(name) = identifier(source, first) else {
        return false;
    };
    let next = skip_whitespace(bytes, name);
    match bytes.get(next) {
        Some(b',') => return true,
        // `<T = U>`, not `==` or `=>`.
        Some(b'=') => return !matches!(bytes.get(next + 1), Some(b'=' | b'>')),
        _ => {}
    }
    let Some(rest) = source.get(next..) else {
        return false;
    };
    rest.strip_prefix("extends").is_some_and(|tail| {
        tail.starts_with(|character: char| character.is_whitespace())
            && tail
                .trim_start()
                .starts_with(|character: char| !matches!(character, '=' | '>' | '/'))
    })
}

/// Whether the `<` at `at` opens the type parameters of a function type or a call signature:
/// `<T>(x: T) => T`, `<A, B>(a: A): B`; and how many bytes the scan for the `)` read. The scan
/// reads at most `limit` bytes, and a `)` past them is not found.
fn generic_signature(source: &str, at: usize, limit: usize) -> (bool, usize) {
    let bytes = source.as_bytes();
    let mut index = at + 1;
    loop {
        let Some(name) = identifier(source, skip_whitespace(bytes, index)) else {
            return (false, 0);
        };
        index = skip_whitespace(bytes, name);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b'>') => break,
            _ => return (false, 0),
        }
    }
    let open = skip_whitespace(bytes, index + 1);
    if bytes.get(open) != Some(&b'(') {
        return (false, 0);
    }
    let bound = source
        .len()
        .min(open.saturating_add(1).saturating_add(limit));
    let Some(close) = naive_close(source, open + 1, bound, b'(', b')') else {
        return (false, bound - (open + 1));
    };
    let after = skip_whitespace(bytes, close + 1);
    let rest = bytes.get(after..).unwrap_or_default();
    (
        rest.starts_with(b"=>") || rest.starts_with(b":"),
        close - open,
    )
}

#[cfg(test)]
mod tests {
    use super::{allowed, closers, generic_signature, type_parameters};

    #[test]
    fn only_script_extensions_that_take_jsx_are_read_for_it() {
        for extension in ["jsx", "tsx", "js", "mjs", "cjs", "TSX"] {
            assert!(allowed(extension), "{extension}");
        }
        for extension in ["ts", "mts", "cts", "vue"] {
            assert!(!allowed(extension), "{extension}");
        }
    }

    #[test]
    fn type_parameter_shapes_are_told_from_elements() {
        assert!(type_parameters("<T,>(x) => x", 1));
        assert!(type_parameters("<T extends object>(x) => x", 1));
        assert!(type_parameters("<T = number>(x: T) => x", 1));
        assert!(type_parameters("<const T,>(x: T) => x", 1));
        assert!(type_parameters("<const T extends string>(x: T) => x", 1));
        assert!(!type_parameters("<T>(x) => x", 1));
        assert!(
            !type_parameters("<const T>(x) => x", 1),
            "TypeScript reads JSX"
        );
        assert!(!type_parameters("<p extends={1}>", 1));
        assert!(!type_parameters("<p a=\"1\">", 1));
        let signature = |text: &str| generic_signature(text, 0, usize::MAX).0;
        assert!(signature("<T>(x: T) => T"));
        assert!(signature("<A, B>(a: A): B"));
        assert!(!signature("<p>(see below) // b"));
        assert!(!signature("<p>text</p>"));
    }

    #[test]
    fn a_signature_scan_reads_no_further_than_its_limit() {
        assert_eq!(generic_signature("<T>(x: T) => T", 0, 100), (true, 5));
        assert_eq!(generic_signature("<T>(x: T) => T", 0, 3), (false, 3));
        assert_eq!(generic_signature("<T>text", 0, 100), (false, 0));
    }

    #[test]
    fn closing_tags_are_indexed_by_name() {
        let found = closers("<a><b.c></ b.c></a> x </> </ > </1");
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            vec![("", 26), ("a", 15), ("b.c", 8)]
        );
    }
}
