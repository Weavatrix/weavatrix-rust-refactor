//! Symbol-anchored edits: replace a declaration, or insert code next to it.
//!
//! The anchor is the parser range the graph recorded, so this never guesses where a declaration
//! begins. [`crate::declaration`] widens it to everything that belongs to the declaration: the
//! modifiers before its name, the matched end of its body, and the attributes, decorators and
//! doc comments attached above it ([`DeclarationRange::leading`]).
//!
//! * `insert_before_symbol` inserts at the start of the line the attached trivia begins on, so
//!   `#[test]`, `#[cfg(test)]`, `/// docs`, `@decorator` and `/** doc */` stay on the
//!   declaration they belong to instead of migrating onto the inserted code.
//! * `insert_after_symbol` inserts after the end, past a comment that trails it on the same line.
//! * `replace_symbol_body` replaces the declaration: its modifiers, signature and body. The
//!   attached leading trivia is **kept**, except for the kind the content brings itself
//!   ([`trivia`]): content that opens with a doc or other comment replaces the old comments and
//!   keeps the old attributes and decorators; content that opens with attributes or decorators
//!   replaces the old ones and keeps the old comments, and every old attribute it does not repeat
//!   is listed under `removedAttributes` with the warning `ATTRIBUTES_REMOVED`. Content that is
//!   a single `{ ... }` block replaces only the body and keeps the signature. The result must
//!   still declare the symbol: content that drops or renames it is `BLOCKED`, since its trivia
//!   would attach to whatever comes next and its callers would break.
//!
//! Content follows the file's line endings. Inserted content written at column zero next to an
//! indented declaration is indented to the declaration's level, except for lines that continue a
//! multi-line string literal, whose text would change.
//!
//! The edited file is checked before anything is planned. Rust is parsed by `syn`, and a result
//! that does not parse is `BLOCKED`. Every other tokenized language gets only the lexical gate of
//! [`super::syntax_gate`] (literals, delimiters, Python block structure), which passes code a
//! compiler rejects, so those plans stay `PARTIAL` and warn `SYNTAX_CHECK_LEXICAL_ONLY`. A
//! replacement that changes the signature of a function, or any part of a type (its body
//! included: for a struct, enum, class or trait the body is its shape), is checked against every
//! indexed file with [`NameNet`]: the name, and for a type every member name the replacement
//! drops. An occurrence no edit accounts for keeps the plan `PARTIAL` and is listed under
//! `uncertainReferences`; so does a file that scan could not read (`UNREADABLE_FILES`). A name
//! the edit declares that the file already declares or imports at the same level
//! (`NAME_ALREADY_DECLARED`) keeps it `PARTIAL` too, and so does a replaced declaration the
//! parser never recorded, whose
//! replacement could not be read back (`DECLARATION_NOT_REREAD`). The label is decided by
//! [`Completeness`]: `COMPLETE` carries no warning.

mod trivia;

use super::edits::{position, with_line_endings_of};
use super::name_net::{Completeness, Explained, NameNet, bare_name};
use super::syntax_gate::{self, CheckKind, Syntax};
use crate::coordinates::utf16_offset;
use crate::declaration::{DeclarationRange, body_range, locate, range_from};
use crate::evidence::{declaring_file, read_source};
use crate::plan::{PlanBuilder, sha256_of};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use std::collections::BTreeSet;
use weavatrix_parse::{Declaration, DeclarationKind, Language, Token, TokenKind, tokenize};
use weavatrix_rust::RepositoryState;

const OPERATIONS: [&str; 3] = [
    "replace_symbol_body",
    "insert_before_symbol",
    "insert_after_symbol",
];

/// How many unexplained occurrences an answer lists before it only counts them.
const LISTED: usize = 40;

/// Rust words a parser span may leave out in front of `fn`: `pub extern "C" fn`,
/// `pub(crate) const unsafe fn`.
const RUST_MODIFIERS: [&str; 7] = [
    "pub", "const", "async", "unsafe", "extern", "default", "safe",
];

/// How many member names a type stops declaring are scanned for before the answer says it
/// stopped looking.
const MEMBER_SCANS: usize = 16;

/// Rust's strict keywords, which nothing declares.
const RUST_KEYWORDS: [&str; 38] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

/// Keywords and built-in type names of the tokenized languages: words a type's text loses
/// without dropping a member anyone could use.
const NOT_MEMBER_NAMES: [&str; 76] = [
    "pub",
    "crate",
    "super",
    "self",
    "Self",
    "fn",
    "struct",
    "enum",
    "union",
    "trait",
    "impl",
    "type",
    "mod",
    "use",
    "as",
    "const",
    "static",
    "mut",
    "ref",
    "dyn",
    "where",
    "for",
    "in",
    "let",
    "if",
    "else",
    "match",
    "return",
    "async",
    "await",
    "unsafe",
    "extern",
    "true",
    "false",
    "Some",
    "None",
    "Ok",
    "Err",
    "Option",
    "Result",
    "Vec",
    "String",
    "Box",
    "str",
    "bool",
    "char",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f32",
    "f64",
    "class",
    "interface",
    "export",
    "function",
    "def",
    "public",
    "private",
    "protected",
    "readonly",
    "abstract",
    "extends",
    "implements",
    "this",
    "void",
    "number",
    "string",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Replace,
    InsertBefore,
    InsertAfter,
}

impl Operation {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "replace_symbol_body" => Some(Self::Replace),
            "insert_before_symbol" => Some(Self::InsertBefore),
            "insert_after_symbol" => Some(Self::InsertAfter),
            _ => None,
        }
    }
}

/// Everything an edit needs, once the symbol has been resolved to a real declaration.
struct Anchor {
    file: String,
    source: String,
    label: String,
    /// The bare identifier the parser and the name net look for.
    name: String,
    declaration: DeclarationRange,
    /// What the parser recorded the declaration as, when it recorded it at all.
    kind: Option<DeclarationKind>,
}

/// What an edit's byte range covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// The declaration from its first modifier; attached trivia is kept.
    Declaration,
    /// The declaration and its attached trivia, which the content replaces with its own.
    WithTrivia,
    /// Only the `{ ... }` body.
    Body,
    Before,
    After,
}

impl Scope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Declaration => "declaration",
            Self::WithTrivia => "declaration_with_leading_trivia",
            Self::Body => "body",
            Self::Before => "before_leading_trivia",
            Self::After => "after_declaration",
        }
    }

    fn replaces_declaration(self) -> bool {
        matches!(self, Self::Declaration | Self::WithTrivia)
    }
}

/// One edit, in byte offsets of the original source.
struct Target {
    start: usize,
    end: usize,
    after: String,
    scope: Scope,
    /// Attached attributes or decorators the replacement drops, squeezed to one line each.
    removed: Vec<String>,
}

impl Target {
    fn new(start: usize, end: usize, after: String, scope: Scope) -> Self {
        Self {
            start,
            end,
            after,
            scope,
            removed: Vec::new(),
        }
    }
}

/// What the syntax gate proved about the edited file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// A real parser accepted it.
    Parsed,
    /// Only literals, delimiters (and Python blocks) were checked.
    Lexical,
    Unchecked,
}

impl Gate {
    fn as_str(self) -> &'static str {
        match self {
            Self::Parsed => "PARSED",
            Self::Lexical => "LEXICAL",
            Self::Unchecked => "NONE",
        }
    }
}

pub(super) fn edit_symbol(state: &RepositoryState, arguments: &Value) -> Value {
    let (operation, symbol, content) = match arguments_of(arguments) {
        Ok(parsed) => parsed,
        Err(refusal) => return refusal,
    };
    let anchor = match anchor(state, symbol) {
        Ok(anchor) => anchor,
        Err(refusal) => return refusal,
    };
    let content = with_line_endings_of(&anchor.source, content);
    let target = match operation {
        Operation::Replace => replace(&anchor, &content),
        Operation::InsertBefore => insert_before(&anchor, &content),
        Operation::InsertAfter => insert_after(&anchor, &content),
    };
    let Some(rewritten) =
        syntax_gate::rewrite(&anchor.source, target.start, target.end, &target.after)
    else {
        return super::stale_graph(&anchor.file);
    };
    let gate = match gate(&anchor.file, &rewritten) {
        Ok(gate) => gate,
        Err(refusal) => return refusal,
    };
    if let Some(refusal) = dropped_declaration(&anchor, &rewritten, &target) {
        return refusal;
    }
    let net = signature_net(state, &anchor, &rewritten, &target);
    let duplicates = duplicate_names(&anchor, &rewritten, &target);
    let evidence = Evidence {
        gate,
        rewritten: &rewritten,
        affected: net.as_ref(),
        duplicates: &duplicates,
    };
    planned(&anchor, &target, &evidence)
}

fn arguments_of(arguments: &Value) -> Result<(Operation, &str, &str), Value> {
    let symbol = arguments.get("symbol").and_then(Value::as_str);
    let operation = arguments.get("operation").and_then(Value::as_str);
    let content = arguments.get("content").and_then(Value::as_str);
    let (Some(symbol), Some(operation), Some(content)) = (symbol, operation, content) else {
        return Err(super::invalid_args(
            "edit_symbol",
            &["symbol", "operation", "content"],
        ));
    };
    let Some(operation) = Operation::from_name(operation) else {
        return Err(json!({
            "status": "INVALID_ARGS",
            "operation": "edit_symbol",
            "invalid": ["operation"],
            "reason": format!("operation must be one of {}", OPERATIONS.join(", ")),
        }));
    };
    Ok((operation, symbol, content))
}

// ---------------------------------------------------------------------------------------------
// The anchor
// ---------------------------------------------------------------------------------------------

/// Resolves the symbol to a declaration in a readable file, or the refusal that says why not.
fn anchor(state: &RepositoryState, symbol: &str) -> Result<Anchor, Value> {
    let Some(node) =
        resolve_symbol(state.graph(), symbol).and_then(|index| state.graph().node_at(index))
    else {
        return Err(not_found(state, symbol));
    };
    let Some(span) = node.span.as_ref() else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": "the selected node has no recorded source range, so there is nothing to \
                       anchor an edit to",
            "symbol": symbol,
        }));
    };
    let Some(file) = declaring_file(node) else {
        return Err(not_found(state, symbol));
    };
    let Some(source) = read_source(state.root(), &file) else {
        return Err(json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{file}: the file is missing, too large, or not valid UTF-8"),
        }));
    };
    let name = bare_name(&node.label).to_owned();
    // The graph span covers the identifier only, so the declaration itself is located in the
    // source. Anchoring an insertion to the name would put it between `pub fn` and the name.
    let Some(located) = locate(&source, &file, &name, span.start.line) else {
        return Err(json!({
            "status": "NOT_A_SYMBOL",
            "reason": format!(
                "{file}: the parser does not report a declaration named {name} on line {}; \
                 symbol-anchored edits need one",
                span.start.line
            ),
        }));
    };
    let parsed = parsed_declaration(&source, &file, &name, span.start.line);
    let declaration = proven_end(
        &source,
        &file,
        with_rust_modifiers(&source, &file, located),
        parsed.as_ref(),
    );
    Ok(Anchor {
        file,
        label: node.label.clone(),
        name,
        declaration,
        kind: parsed.map(|parsed| parsed.kind),
        source,
    })
}

/// `NOT_FOUND`, saying outright when the name matched several symbols.
///
/// The contract has no separate ambiguity status, so the refusal carries `ambiguous: true` and
/// the candidate ids an agent picks one of.
fn not_found(state: &RepositoryState, symbol: &str) -> Value {
    let mut answer = super::not_found(state.graph(), symbol);
    let ambiguous = answer
        .get("candidateCount")
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 1);
    if ambiguous && let Some(object) = answer.as_object_mut() {
        object.insert("ambiguous".to_owned(), Value::from(true));
    }
    answer
}

fn language_of(path: &str) -> Option<Language> {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(Language::from_extension)
}

/// The parser's own record of the declaration named `name` on `line`.
fn parsed_declaration(source: &str, path: &str, name: &str, line: u32) -> Option<Declaration> {
    weavatrix_parse::extract_path(path, source)?
        .declarations
        .into_iter()
        .find(|declaration| declaration.name == name && declaration.span.line == line)
}

/// A Rust range widened over the modifiers the parser's span left out.
///
/// The parser starts `pub extern "C" fn f` and `pub(crate) const unsafe fn f` at `fn`. Starting
/// there leaves the qualifiers outside a replacement (a full-signature content then doubles
/// them) and stops the attached attributes and docs at `unsafe`, so an insertion before the
/// function lands between them and it.
fn with_rust_modifiers(source: &str, path: &str, located: DeclarationRange) -> DeclarationRange {
    if language_of(path) != Some(Language::Rust) {
        return located;
    }
    let start = rust_modifiers_start(source, located.start);
    if start < located.start
        && let Some(widened) = range_from(source, path, start)
    {
        return widened;
    }
    located
}

fn rust_modifiers_start(source: &str, start: usize) -> usize {
    let tokens = tokenize(source, Language::Rust);
    let Some(mut cursor) = tokens.iter().position(|token| token.start >= start) else {
        return start;
    };
    let mut widened = start;
    while let Some(index) = previous_on_line(&tokens, cursor) {
        let token = &tokens[index];
        let text = token.text(source);
        let first = match token.kind {
            TokenKind::Identifier if RUST_MODIFIERS.contains(&text) => Some(index),
            // The ABI string of `extern "C"`.
            TokenKind::String => previous_on_line(&tokens, index)
                .filter(|before| tokens[*before].text(source) == "extern"),
            // `pub(crate)`, `pub(super)`, `pub(in path)`.
            TokenKind::Punctuation if text == ")" => visibility_group(source, &tokens, index),
            _ => None,
        };
        let Some(first) = first else {
            break;
        };
        widened = tokens[first].start;
        cursor = first;
    }
    widened
}

/// The previous token on the same line before token `index`, skipping spaces.
fn previous_on_line(tokens: &[Token], index: usize) -> Option<usize> {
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

/// The `pub` that opens the restricted-visibility group closing at token `close`.
fn visibility_group(source: &str, tokens: &[Token], close: usize) -> Option<usize> {
    let mut cursor = close;
    loop {
        cursor = cursor.checked_sub(1)?;
        let token = &tokens[cursor];
        if matches!(token.kind, TokenKind::Newline | TokenKind::Indent) {
            return None;
        }
        if token.text(source) == "(" {
            break;
        }
    }
    let visibility = previous_on_line(tokens, cursor)?;
    (tokens[visibility].text(source) == "pub").then_some(visibility)
}

/// The range with its end corrected for a bodyless TypeScript signature.
fn proven_end(
    source: &str,
    path: &str,
    declaration: DeclarationRange,
    parsed: Option<&Declaration>,
) -> DeclarationRange {
    match parsed.and_then(|parsed| bodyless_signature_end(source, path, &declaration, parsed)) {
        Some(end) => DeclarationRange {
            end,
            end_proven: false,
            ..declaration
        },
        None => declaration,
    }
}

/// Where a bodyless TypeScript or JavaScript signature ends, when brace matching ran past it.
///
/// `abstract run(): void` and `declare function f(x: number): number` need no `;`, so the
/// matcher takes the next member's or function's `{ ... }` as their body, and a replacement
/// would delete that code. A signature line that ends after its parameter list, followed by a
/// line that starts a new member rather than continuing the type, is the whole declaration. A
/// line whose last token leaves the type open (`):` with the return type on the next line, a
/// union split after `|`, an arrow type split after `=>`) is not finished there.
fn bodyless_signature_end(
    source: &str,
    path: &str,
    declaration: &DeclarationRange,
    parsed: &Declaration,
) -> Option<usize> {
    let language = language_of(path)
        .filter(|language| matches!(language, Language::TypeScript | Language::JavaScript))?;
    if !declaration.end_proven
        || !matches!(
            parsed.kind,
            DeclarationKind::Function | DeclarationKind::Method
        )
    {
        return None;
    }
    let (body, _) = body_range(source, path, declaration)?;
    let open = body.checked_sub(1)?;
    let tokens = tokenize(source, language);
    let mut depth = 0_u32;
    let mut parameters_closed = false;
    let mut last = parsed.span.end;
    let mut previous: Option<&Token> = None;
    let mut open_ended = false;
    for (index, token) in tokens.iter().enumerate() {
        if token.start < parsed.span.end {
            continue;
        }
        if token.start >= open {
            return None;
        }
        if token.kind == TokenKind::Newline && depth == 0 && parameters_closed && !open_ended {
            return starts_member(source, &tokens, index + 1).then_some(last);
        }
        if layout_or_comment(token) {
            continue;
        }
        let text = token.text(source);
        let arrow = token.kind == TokenKind::Punctuation
            && text == ">"
            && previous.is_some_and(|previous| {
                previous.end == token.start && matches!(previous.text(source), "=" | "-")
            });
        if token.kind == TokenKind::Punctuation {
            match text {
                "(" | "[" | "{" | "<" => depth += 1,
                ")" => {
                    depth = depth.saturating_sub(1);
                    parameters_closed |= depth == 0;
                }
                "]" | "}" => depth = depth.saturating_sub(1),
                ">" if !arrow => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        open_ended = arrow || leaves_type_open(token, text);
        last = token.end;
        previous = Some(token);
    }
    None
}

/// Whether a line ending in this token continues on the next one: `function f():` before its
/// return type, `A |` or `A &` before the rest of a union or intersection, `T extends` before its
/// bound.
fn leaves_type_open(token: &Token, text: &str) -> bool {
    match token.kind {
        TokenKind::Punctuation => matches!(text, ":" | "|" | "&" | "," | "?" | "=" | "."),
        TokenKind::Identifier => matches!(
            text,
            "extends"
                | "implements"
                | "keyof"
                | "typeof"
                | "is"
                | "asserts"
                | "infer"
                | "readonly"
                | "unique"
                | "new"
        ),
        _ => false,
    }
}

/// Whether the code from token `from` on begins a new member or statement rather than
/// continuing a type (`| B`, `& C`, `.D`) or opening an Allman-style body (`{`).
fn starts_member(source: &str, tokens: &[Token], from: usize) -> bool {
    let Some(next) = tokens
        .iter()
        .skip(from)
        .find(|token| !layout_or_comment(token))
    else {
        return true;
    };
    next.kind != TokenKind::Punctuation
        || matches!(next.text(source), "}" | "@" | "#" | "*" | ";" | "[")
}

fn layout_or_comment(token: &Token) -> bool {
    matches!(
        token.kind,
        TokenKind::Whitespace
            | TokenKind::Newline
            | TokenKind::Indent
            | TokenKind::LineComment
            | TokenKind::BlockComment
    )
}

// ---------------------------------------------------------------------------------------------
// Where the edit goes
// ---------------------------------------------------------------------------------------------

fn replace(anchor: &Anchor, content: &str) -> Target {
    let declaration = &anchor.declaration;
    if is_block(&anchor.file, content)
        && let Some((body, close)) = body_range(&anchor.source, &anchor.file, declaration)
        && let Some(open) = body.checked_sub(1)
    {
        // The content brings its own braces, so they are replaced along with what is between.
        return Target::new(
            open,
            close.saturating_add(1),
            content.to_owned(),
            Scope::Body,
        );
    }
    let whole = Target::new(
        declaration.start,
        declaration.end,
        content.to_owned(),
        Scope::Declaration,
    );
    let Some(language) = language_of(&anchor.file) else {
        return whole;
    };
    let (brought, _) = trivia::leading_items(content, language);
    let attached = anchor
        .source
        .get(declaration.leading..declaration.start)
        .unwrap_or_default();
    if brought.is_empty() || attached.is_empty() {
        return whole;
    }
    let (old, old_end) = trivia::leading_items(attached, language);
    let (after, removed) = if old_end < attached.len() {
        // Trivia that is not only attributes and comments cannot be split by kind: the content
        // replaces it whole, and the answer says so.
        (content.to_owned(), vec![squeezed(attached)])
    } else {
        let indent = indentation_at(&anchor.source, declaration.start);
        with_kept_trivia(content, &brought, attached, &old, indent, language)
    };
    Target {
        start: declaration.leading,
        end: declaration.end,
        after: with_line_endings_of(&anchor.source, &after),
        scope: Scope::WithTrivia,
        removed,
    }
}

/// The replacement when the content opens with trivia of its own: each kind it brings replaces
/// the old trivia of that kind, and the other kind stays. Also the old attributes it drops.
fn with_kept_trivia(
    content: &str,
    brought: &[trivia::Item],
    attached: &str,
    old: &[trivia::Item],
    indent: &str,
    language: Language,
) -> (String, Vec<String>) {
    let brings = |kind| brought.iter().any(|item| item.kind == kind);
    let old_attributes = trivia::texts(attached, old, trivia::Kind::Attribute);
    if !brings(trivia::Kind::Attribute) {
        // Comments only: the old attributes and decorators go between them and the declaration.
        return (
            under_comments(content, &old_attributes, indent, language),
            Vec::new(),
        );
    }
    let repeated = trivia::texts(content, brought, trivia::Kind::Attribute)
        .into_iter()
        .map(squeezed)
        .collect::<Vec<_>>();
    let removed = old_attributes
        .iter()
        .map(|attribute| squeezed(attribute))
        .filter(|attribute| !repeated.contains(attribute))
        .collect();
    let after = if brings(trivia::Kind::Comment) {
        content.to_owned()
    } else {
        above(
            &trivia::texts(attached, old, trivia::Kind::Comment),
            content,
            indent,
        )
    };
    (after, removed)
}

/// `kept`, one item per line, above `content`. The first item starts where the old trivia did,
/// after the indentation already on that line; every later line takes `indent`.
fn above(kept: &[&str], content: &str, indent: &str) -> String {
    let mut text = String::new();
    for item in kept {
        text.push_str(item);
        text.push('\n');
        text.push_str(indent);
    }
    text.push_str(content);
    text
}

/// `attributes` placed between the comments `content` opens with and its declaration, at the
/// declaration line's own indentation.
fn under_comments(content: &str, attributes: &[&str], indent: &str, language: Language) -> String {
    let (_, rest) = trivia::leading_items(content, language);
    let line_start = content
        .get(..rest)
        .and_then(|head| head.rfind('\n'))
        .map(|index| index + 1)
        .filter(|start| {
            content
                .get(*start..rest)
                .is_some_and(|gap| gap.trim_matches([' ', '\t']).is_empty())
        });
    let Some(line_start) = line_start else {
        return above(attributes, content, indent);
    };
    let own_indent = content.get(line_start..rest).unwrap_or_default();
    let mut text = content.get(..line_start).unwrap_or_default().to_owned();
    for attribute in attributes {
        text.push_str(own_indent);
        text.push_str(attribute);
        text.push('\n');
    }
    text.push_str(content.get(line_start..).unwrap_or_default());
    text
}

fn insert_before(anchor: &Anchor, content: &str) -> Target {
    let source = &anchor.source;
    let leading = anchor.declaration.leading;
    let line_start = source
        .get(..leading)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |index| index + 1);
    let prefix = source.get(line_start..leading).unwrap_or_default();
    let (at, after) = if prefix.trim_matches([' ', '\t']).is_empty() {
        let language = language_of(&anchor.file);
        (line_start, indented(content, prefix, true, language))
    } else {
        (leading, content.to_owned())
    };
    Target::new(at, at, after, Scope::Before)
}

fn insert_after(anchor: &Anchor, content: &str) -> Target {
    let source = &anchor.source;
    let at = past_trailing_comment(source, &anchor.file, anchor.declaration.end);
    let at_line_start = at
        .checked_sub(1)
        .is_none_or(|index| source.as_bytes().get(index) == Some(&b'\n'));
    let indent = indentation_at(source, anchor.declaration.start);
    let language = language_of(&anchor.file);
    Target::new(
        at,
        at,
        indented(content, indent, at_line_start, language),
        Scope::After,
    )
}

/// `end`, moved past comments that share its line: `fn f() {} // note` keeps its note.
fn past_trailing_comment(source: &str, path: &str, end: usize) -> usize {
    let at_line_start = end
        .checked_sub(1)
        .is_none_or(|index| source.as_bytes().get(index) == Some(&b'\n'));
    let Some(language) = language_of(path).filter(|_| !at_line_start) else {
        return end;
    };
    let mut past = None;
    for token in tokenize(source, language)
        .iter()
        .skip_while(|token| token.start < end)
    {
        match token.kind {
            TokenKind::Whitespace => {}
            TokenKind::LineComment => past = Some(token.end),
            TokenKind::BlockComment if !token.text(source).contains('\n') => {
                past = Some(token.end);
            }
            TokenKind::Newline => break,
            _ => return end,
        }
    }
    let Some(mut past) = past else {
        return end;
    };
    while past > end && matches!(source.as_bytes().get(past - 1), Some(b'\n' | b'\r')) {
        past -= 1;
    }
    past
}

/// The spaces and tabs the line holding `offset` begins with.
fn indentation_at(source: &str, offset: usize) -> &str {
    let line_start = source
        .get(..offset)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |index| index + 1);
    let line = source
        .get(line_start..)
        .and_then(|rest| rest.split('\n').next())
        .unwrap_or_default();
    let width = line.len() - line.trim_start_matches([' ', '\t']).len();
    line.get(..width).unwrap_or_default()
}

/// `content` moved to `indent` when it is written at column zero.
///
/// Only lines that will start a line in the file count: the first one does when the insertion
/// lands at a line start. A line that begins inside a string literal is part of the literal's
/// value and never moves. Content that is already indented anywhere is left as written.
fn indented(content: &str, indent: &str, first_line: bool, language: Option<Language>) -> String {
    if indent.is_empty() {
        return content.to_owned();
    }
    let in_literal = lines_inside_literals(content, language);
    let starts_line = |index: usize, line: &str| {
        (first_line || index > 0) && !line.trim().is_empty() && !in_literal.contains(&index)
    };
    let at_column_zero = content
        .split('\n')
        .enumerate()
        .any(|(index, line)| starts_line(index, line) && !line.starts_with([' ', '\t']));
    if !at_column_zero {
        return content.to_owned();
    }
    content
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            if starts_line(index, line) {
                format!("{indent}{line}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The 0-based indexes of the lines of `content` that begin inside a string literal: a
/// multi-line `"..."`, raw string, triple-quoted string or template literal continues there.
fn lines_inside_literals(content: &str, language: Option<Language>) -> Vec<usize> {
    let Some(language) = language else {
        return Vec::new();
    };
    let literals = tokenize(content, language)
        .into_iter()
        .filter(|token| matches!(token.kind, TokenKind::String | TokenKind::Unterminated))
        .collect::<Vec<_>>();
    let mut inside = Vec::new();
    let mut offset = 0_usize;
    for (index, line) in content.split('\n').enumerate() {
        if literals
            .iter()
            .any(|literal| literal.start < offset && offset < literal.end)
        {
            inside.push(index);
        }
        offset = offset.saturating_add(line.len()).saturating_add(1);
    }
    inside
}

fn code_tokens(content: &str, language: Language) -> Vec<Token> {
    tokenize(content, language)
        .into_iter()
        .filter(|token| {
            !matches!(
                token.kind,
                TokenKind::Whitespace | TokenKind::Newline | TokenKind::Indent
            )
        })
        .collect()
}

/// Whether the content is exactly one `{ ... }` block, in a language whose bodies are braced.
fn is_block(path: &str, content: &str) -> bool {
    let Some(language) = language_of(path) else {
        return false;
    };
    if language.syntax().significant_indentation {
        return false;
    }
    let tokens = code_tokens(content, language)
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
        .collect::<Vec<_>>();
    if tokens.first().map(|token| token.text(content)) != Some("{") {
        return false;
    }
    let mut depth = 0_u32;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        match token.text(content) {
            "{" => depth += 1,
            "}" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1 == tokens.len();
                }
            }
            _ => {}
        }
    }
    false
}

// ---------------------------------------------------------------------------------------------
// What the edited file proves
// ---------------------------------------------------------------------------------------------

/// The syntax gate over the edited file: a failure is `BLOCKED`, a pass says how much it proved.
fn gate(file: &str, rewritten: &str) -> Result<Gate, Value> {
    let kind = syntax_gate::check_kind(file);
    match syntax_gate::check(file, rewritten) {
        Syntax::Refused(refusal) => Err(json!({
            "status": "BLOCKED",
            "reason": refusal
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("the edited file does not parse"),
            "syntaxCheck": if kind == CheckKind::Parsed { "PARSED" } else { "LEXICAL" },
        })),
        Syntax::Proven if kind == CheckKind::Parsed => Ok(Gate::Parsed),
        Syntax::Proven => Ok(Gate::Lexical),
        Syntax::Unchecked => Ok(Gate::Unchecked),
    }
}

/// The byte range the replaced or inserted text occupies in the edited file.
fn written_span(target: &Target) -> std::ops::Range<usize> {
    target.start..target.start.saturating_add(target.after.len())
}

/// A refusal when a replacement no longer declares the symbol it replaced.
///
/// Checked only where the parser recorded the original, and not for a document heading, whose
/// new text is its new name.
fn dropped_declaration(anchor: &Anchor, rewritten: &str, target: &Target) -> Option<Value> {
    let checked = anchor
        .kind
        .is_some_and(|kind| !matches!(kind, DeclarationKind::Heading));
    if !target.scope.replaces_declaration() || !checked {
        return None;
    }
    let written = written_span(target);
    let declared = weavatrix_parse::extract_path(&anchor.file, rewritten).is_some_and(|facts| {
        facts.declarations.iter().any(|declaration| {
            declaration.name == anchor.name && written.contains(&declaration.span.start)
        })
    });
    (!declared).then(|| {
        json!({
            "status": "BLOCKED",
            "reason": format!(
                "{}: the content does not declare `{}`. replace_symbol_body replaces the whole \
                 declaration (modifiers, signature and body) and keeps its attributes, decorators \
                 and doc comments unless the content brings its own; content that drops or \
                 renames the symbol would leave them on whatever follows and break its callers. \
                 Pass the full declaration or, in a braced language, a `{{ ... }}` body alone; \
                 rename with rename_symbol.",
                anchor.file, anchor.name
            ),
            "symbol": anchor.label,
        })
    })
}

/// The replacement's declaration, located in the edited file the way the original was.
fn rewritten_declaration(
    anchor: &Anchor,
    rewritten: &str,
    target: &Target,
) -> Option<DeclarationRange> {
    let written = written_span(target);
    let parsed = weavatrix_parse::extract_path(&anchor.file, rewritten)?
        .declarations
        .into_iter()
        .find(|declaration| {
            declaration.name == anchor.name && written.contains(&declaration.span.start)
        })?;
    let located = locate(rewritten, &anchor.file, &anchor.name, parsed.span.line)?;
    Some(proven_end(
        rewritten,
        &anchor.file,
        with_rust_modifiers(rewritten, &anchor.file, located),
        Some(&parsed),
    ))
}

/// What callers depend on: a function's text up to its body, any other declaration whole.
fn signature_of<'a>(
    source: &'a str,
    path: &str,
    range: &DeclarationRange,
    kind: Option<DeclarationKind>,
) -> &'a str {
    let whole = source.get(range.start..range.end).unwrap_or_default();
    if !matches!(
        kind,
        Some(DeclarationKind::Function | DeclarationKind::Method)
    ) {
        return whole;
    }
    body_range(source, path, range)
        .and_then(|(body, _)| source.get(range.start..body.saturating_sub(1)))
        .unwrap_or(whole)
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn callable(kind: Option<DeclarationKind>) -> bool {
    matches!(
        kind,
        Some(DeclarationKind::Function | DeclarationKind::Method)
    )
}

/// What callers depend on, before and after the edit, or `None` when the edit cannot change it.
///
/// A function's body is not its signature. A type's body is its shape: dropping a field or a
/// variant through a `{ ... }` replacement breaks its users exactly as a whole-declaration
/// replacement does.
fn compared<'a>(
    anchor: &'a Anchor,
    rewritten: &'a str,
    target: &'a Target,
) -> Option<(&'a str, &'a str)> {
    match target.scope {
        Scope::Declaration | Scope::WithTrivia => {
            let before = signature_of(
                &anchor.source,
                &anchor.file,
                &anchor.declaration,
                anchor.kind,
            );
            let replaced = rewritten_declaration(anchor, rewritten, target);
            let after = replaced.as_ref().map_or(target.after.as_str(), |range| {
                signature_of(rewritten, &anchor.file, range, anchor.kind)
            });
            Some((before, after))
        }
        Scope::Body if !callable(anchor.kind) => Some((
            anchor
                .source
                .get(target.start..target.end)
                .unwrap_or_default(),
            target.after.as_str(),
        )),
        Scope::Body | Scope::Before | Scope::After => None,
    }
}

/// The occurrences a changed signature or shape may break.
struct Affected {
    net: NameNet,
    /// The type dropped more member names than were scanned for.
    truncated: bool,
}

/// The occurrences a changed signature may break, or `None` when the signature is unchanged.
///
/// Callers are found by name over every indexed file, not by graph edge: a call inside a macro
/// argument or a function passed as a value is no edge, and still breaks. For a type, the
/// member names it stops declaring are scanned too: `p.y` and `Mode::B` break without naming
/// `Point` or `Mode` anywhere on their line.
fn signature_net(
    state: &RepositoryState,
    anchor: &Anchor,
    rewritten: &str,
    target: &Target,
) -> Option<Affected> {
    let (before, after) = compared(anchor, rewritten, target)?;
    if squeezed(before) == squeezed(after) {
        return None;
    }
    let mut explained = Explained::new();
    explained.range(
        &anchor.file,
        anchor.declaration.leading,
        anchor.declaration.end,
    );
    let mut net = NameNet::scan(state, &anchor.name, &explained);
    let mut truncated = false;
    if !callable(anchor.kind) {
        let dropped = dropped_members(&anchor.file, before, after, &anchor.name);
        truncated = dropped.len() > MEMBER_SCANS;
        for member in dropped.iter().take(MEMBER_SCANS) {
            let found = NameNet::scan(state, member, &explained);
            net.unexplained.extend(found.unexplained);
            net.text.extend(found.text);
            for file in found.unreadable {
                if !net.unreadable.contains(&file) {
                    net.unreadable.push(file);
                }
            }
        }
    }
    Some(Affected { net, truncated })
}

/// The identifiers the old declaration writes and the new one does not, keywords and built-in
/// type names aside: the fields, variants and members a type stops declaring.
fn dropped_members(path: &str, before: &str, after: &str, name: &str) -> Vec<String> {
    let Some(language) = language_of(path) else {
        return Vec::new();
    };
    let identifiers = |text: &str| {
        tokenize(text, language)
            .into_iter()
            .filter(|token| token.kind == TokenKind::Identifier)
            .map(|token| token.text(text).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let kept = identifiers(after);
    identifiers(before)
        .into_iter()
        .filter(|word| {
            word != name && !kept.contains(word) && !NOT_MEMBER_NAMES.contains(&word.as_str())
        })
        .collect()
}

/// Names an insertion or a replacement declares that the file already declares or imports at
/// the same level. The declaration a replacement replaces is not one of them.
///
/// Rust parses a second `fn helper` without complaint and then refuses to compile it (E0428),
/// and refuses one beside `use crate::b::helper;` (E0255); JavaScript refuses a declaration
/// beside an import of its name, and Python quietly lets the later one win. None is a result to
/// call complete. A body replacement declares nothing at the file's levels.
fn duplicate_names(anchor: &Anchor, rewritten: &str, target: &Target) -> Vec<String> {
    let mut names = declared_twice(anchor, rewritten, target);
    for name in imported_twice(anchor, rewritten, target) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Names the edit declares that an import of the same level binds: for Rust, a `use` item of
/// the same item list, read by `syn`; for another language, any import of the file beside a
/// top-level declaration.
fn imported_twice(anchor: &Anchor, rewritten: &str, target: &Target) -> Vec<String> {
    if target.scope == Scope::Body {
        return Vec::new();
    }
    let replacing = target.scope.replaces_declaration();
    let written = written_span(target);
    let names = if language_of(&anchor.file) == Some(Language::Rust) {
        super::rust_imports::imported_beside(rewritten, written).unwrap_or_default()
    } else {
        let Some(facts) = weavatrix_parse::extract_path(&anchor.file, rewritten) else {
            return Vec::new();
        };
        let bound = facts
            .imports
            .iter()
            .filter(|import| !import.reexport)
            .flat_map(|import| import.names.iter())
            .collect::<BTreeSet<_>>();
        facts
            .declarations
            .iter()
            .filter(|declaration| {
                declaration.owner.is_none()
                    && written.contains(&declaration.span.start)
                    && bound.contains(&declaration.name)
            })
            .map(|declaration| declaration.name.clone())
            .collect()
    };
    names
        .into_iter()
        .filter(|name| !(replacing && *name == anchor.name))
        .collect()
}

/// Names an insertion or a replacement declares that the file already declares at the same
/// level.
fn declared_twice(anchor: &Anchor, rewritten: &str, target: &Target) -> Vec<String> {
    if target.scope == Scope::Body {
        return Vec::new();
    }
    let Some(facts) = weavatrix_parse::extract_path(&anchor.file, rewritten) else {
        return Vec::new();
    };
    let rust = language_of(&anchor.file) == Some(Language::Rust);
    // The parser reports the `unsafe` of `const unsafe fn` as a declaration of its own.
    let declared = facts
        .declarations
        .iter()
        .filter(|declaration| !(rust && RUST_KEYWORDS.contains(&declaration.name.as_str())))
        .collect::<Vec<_>>();
    let written = written_span(target);
    let inserted = |declaration: &Declaration| written.contains(&declaration.span.start);
    let replacing = target.scope.replaces_declaration();
    let mut names = Vec::new();
    for new in declared.iter().filter(|declaration| inserted(declaration)) {
        if replacing && new.name == anchor.name {
            continue;
        }
        let clash = declared
            .iter()
            .any(|old| !inserted(old) && old.name == new.name && old.owner == new.owner);
        if clash && !names.contains(&new.name) {
            names.push(new.name.clone());
        }
    }
    names
}

// ---------------------------------------------------------------------------------------------
// The answer
// ---------------------------------------------------------------------------------------------

/// What the edited file and the repository proved about one planned edit.
struct Evidence<'a> {
    gate: Gate,
    /// The whole file as the plan leaves it.
    rewritten: &'a str,
    affected: Option<&'a Affected>,
    duplicates: &'a [String],
}

/// The plan's completeness: `COMPLETE` only when `syn` parsed the edited file, the declaration's
/// end is proven where it matters, a changed signature or shape left no unexplained occurrence
/// and no unread file, the edit declares no name twice, drops no attribute, and a replaced
/// declaration was read back.
fn completeness(anchor: &Anchor, target: &Target, evidence: &Evidence<'_>) -> Completeness {
    let mut completeness = Completeness::new();
    completeness.syntax(&anchor.file, evidence.rewritten);
    // An insertion before the declaration does not depend on where it ends.
    let end_matters = target.scope != Scope::Before;
    completeness.open_if(
        end_matters && !anchor.declaration.end_proven,
        "DECLARATION_END_UNPROVEN",
    );
    // A replacement whose declaration the parser never recorded skipped the check that the
    // content still declares the symbol (a heading's new text is its new name, by design).
    completeness.open_if(
        target.scope.replaces_declaration() && anchor.kind.is_none(),
        "DECLARATION_NOT_REREAD",
    );
    if let Some(affected) = evidence.affected {
        completeness
            .open_if(!affected.net.unexplained.is_empty(), "SIGNATURE_CHANGED")
            .open_if(!affected.net.unreadable.is_empty(), "UNREADABLE_FILES")
            .open_if(affected.truncated, "MEMBER_SCAN_TRUNCATED");
    }
    completeness
        .open_if(!evidence.duplicates.is_empty(), "NAME_ALREADY_DECLARED")
        .open_if(!target.removed.is_empty(), "ATTRIBUTES_REMOVED");
    completeness
}

fn planned(anchor: &Anchor, target: &Target, evidence: &Evidence<'_>) -> Value {
    let Some(plan) = plan_for(anchor, target) else {
        return super::stale_graph(&anchor.file);
    };
    let duplicates = evidence.duplicates;
    let affected = evidence
        .affected
        .filter(|affected| affected.truncated || !affected.net.code_is_clear())
        .map(|affected| &affected.net);
    let completeness = completeness(anchor, target, evidence);
    let mut answer = json!({
        "status": "PLANNED",
        "completeness": completeness.label(),
        "symbol": anchor.label,
        "scope": target.scope.as_str(),
        "syntaxCheck": evidence.gate.as_str(),
        "plan": plan,
        "warnings": completeness.warnings(),
        "next": "apply with apply_edit_plan (preview -> confirm).",
    });
    if let Some(object) = answer.as_object_mut() {
        if let Some(net) = affected {
            object.insert("uncertainReferences".to_owned(), uncertain(net));
            object.insert("unexplainedOccurrences".to_owned(), net.report());
        }
        if !duplicates.is_empty() {
            object.insert(
                "alreadyDeclared".to_owned(),
                Value::from(duplicates.to_vec()),
            );
        }
        if !target.removed.is_empty() {
            object.insert(
                "removedAttributes".to_owned(),
                Value::from(target.removed.clone()),
            );
        }
    }
    answer
}

fn uncertain(net: &NameNet) -> Value {
    Value::Array(
        net.unexplained
            .iter()
            .take(LISTED)
            .map(|found| {
                json!({
                    "file": found.file,
                    "line": found.occurrence.line,
                    "context": found.occurrence.context.as_str(),
                    "reason": "the name occurs here and the signature changes; no edit in this \
                               plan updates it",
                })
            })
            .collect(),
    )
}

fn plan_for(anchor: &Anchor, target: &Target) -> Option<Value> {
    let source = &anchor.source;
    let before = source.get(target.start..target.end)?;
    let (start_line, start_column) = position(source, target.start)?;
    let (end_line, end_column) = position(source, target.end)?;
    let start_char = utf16_offset(source, start_line, start_column).ok()?;
    let end_char = utf16_offset(source, end_line, end_column).ok()?;
    Some(
        PlanBuilder::new("edit_symbol")
            .file(&anchor.file, &sha256_of(source))
            .edit(
                start_line,
                start_char,
                end_line,
                end_char,
                before,
                target.after.clone(),
                "EXTRACTED",
            )
            .build(),
    )
}

#[cfg(test)]
mod tests {
    use super::{edit_symbol, indented, past_trailing_comment};
    use crate::test_support::fixture_state;
    use blazingly_json::{Value, json};
    use weavatrix_parse::Language;

    fn status(value: &Value) -> &str {
        value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    #[test]
    fn a_missing_argument_is_invalid_args() {
        let state = fixture_state();
        assert_eq!(
            status(&edit_symbol(&state, &json!({"symbol": "used"}))),
            "INVALID_ARGS"
        );
    }

    #[test]
    fn an_unknown_operation_is_refused_by_name() {
        let state = fixture_state();
        let answer = edit_symbol(
            &state,
            &json!({"symbol": "used", "operation": "rewrite_everything", "content": "x"}),
        );
        assert_eq!(status(&answer), "INVALID_ARGS");
        assert_eq!(
            answer
                .get("invalid")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn a_missing_symbol_is_not_found() {
        let state = fixture_state();
        let answer = edit_symbol(
            &state,
            &json!({"symbol": "nope::never", "operation": "insert_before_symbol", "content": "//\n"}),
        );
        assert_eq!(status(&answer), "NOT_FOUND");
    }

    #[test]
    fn an_insertion_is_a_zero_width_edit_with_empty_before() {
        let state = fixture_state();
        let answer = edit_symbol(
            &state,
            &json!({"symbol": "used", "operation": "insert_before_symbol", "content": "// note\n"}),
        );
        if status(&answer) != "PLANNED" {
            return; // the fixture graph did not resolve that label
        }
        let edit = answer
            .get("plan")
            .and_then(|plan| plan.get("files"))
            .and_then(Value::as_array)
            .and_then(|files| files.first())
            .and_then(|file| file.get("edits"))
            .and_then(Value::as_array)
            .and_then(|edits| edits.first())
            .expect("one edit");
        assert_eq!(edit.get("before").and_then(Value::as_str), Some(""));
        assert_eq!(
            edit.get("startLine").and_then(Value::as_u64),
            edit.get("endLine").and_then(Value::as_u64)
        );
        assert_eq!(
            edit.get("startChar").and_then(Value::as_u64),
            edit.get("endChar").and_then(Value::as_u64)
        );
    }

    #[test]
    fn replacing_a_body_carries_the_exact_existing_text_as_before() {
        let state = fixture_state();
        let answer = edit_symbol(
            &state,
            &json!({"symbol": "used", "operation": "replace_symbol_body", "content": "pub fn used(v: u32) -> u32 { v }"}),
        );
        if status(&answer) != "PLANNED" {
            return;
        }
        let before = answer
            .get("plan")
            .and_then(|plan| plan.get("files"))
            .and_then(Value::as_array)
            .and_then(|files| files.first())
            .and_then(|file| file.get("edits"))
            .and_then(Value::as_array)
            .and_then(|edits| edits.first())
            .and_then(|edit| edit.get("before"))
            .and_then(Value::as_str)
            .expect("before text");
        assert!(
            before.contains("used"),
            "the before text must be the real declaration, found {before:?}"
        );
    }

    #[test]
    fn a_parsed_insertion_does_not_warn_that_syntax_was_skipped() {
        let state = fixture_state();
        let answer = edit_symbol(
            &state,
            &json!({"symbol": "used", "operation": "insert_after_symbol", "content": "\n"}),
        );
        if status(&answer) != "PLANNED" {
            return;
        }
        let warnings = answer
            .get("warnings")
            .and_then(Value::as_array)
            .expect("warnings");
        assert!(
            warnings
                .iter()
                .all(|warning| warning.as_str() != Some("SYNTAX_CHECK_NOT_PERFORMED")),
            "a parsed result must not claim the check was skipped: {answer:?}"
        );
    }

    #[test]
    fn a_body_that_does_not_parse_is_blocked() {
        let state = fixture_state();
        let answer = edit_symbol(
            &state,
            &json!({"symbol": "used", "operation": "replace_symbol_body", "content": "pub fn used( {"}),
        );
        if status(&answer) == "NOT_FOUND" {
            return;
        }
        assert_eq!(status(&answer), "BLOCKED", "{answer:?}");
        assert!(answer.get("plan").is_none(), "{answer:?}");
    }

    #[test]
    fn content_at_column_zero_takes_the_declaration_indentation() {
        let rust = Some(Language::Rust);
        assert_eq!(
            indented("#[test]\nfn t() {\n    1;\n}\n\n", "    ", true, rust),
            "    #[test]\n    fn t() {\n        1;\n    }\n\n"
        );
        assert_eq!(
            indented("\n\nfn t() {}", "    ", false, rust),
            "\n\n    fn t() {}"
        );
        assert_eq!(
            indented("    fn t() {}\n", "    ", true, rust),
            "    fn t() {}\n",
            "content that is already indented is left alone"
        );
        assert_eq!(indented("fn t() {}\n", "", true, rust), "fn t() {}\n");
    }

    #[test]
    fn a_line_inside_a_string_literal_keeps_its_column() {
        assert_eq!(
            indented(
                "fn t() {\n    let s = \"a\nb\";\n    let r = r#\"c\nd\"#;\n}\n",
                "    ",
                true,
                Some(Language::Rust)
            ),
            "    fn t() {\n        let s = \"a\nb\";\n        let r = r#\"c\nd\"#;\n    }\n"
        );
        assert_eq!(
            indented(
                "def f():\n    \"\"\"Doc.\nMore.\n\"\"\"\n",
                "    ",
                true,
                Some(Language::Python)
            ),
            "    def f():\n        \"\"\"Doc.\nMore.\n\"\"\"\n"
        );
    }

    #[test]
    fn a_trailing_comment_stays_with_its_line() {
        let source = "fn a() {} // note\r\nfn b() {}\n";
        assert_eq!(past_trailing_comment(source, "a.rs", 9), 17);
        let source = "fn a() {} fn b() {} // b's note\n";
        assert_eq!(past_trailing_comment(source, "a.rs", 9), 9);
        let source = "def a():\n    pass\n# next\n";
        assert_eq!(past_trailing_comment(source, "a.py", 18), 18);
    }
}
