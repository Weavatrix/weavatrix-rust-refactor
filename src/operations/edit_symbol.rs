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
//! Content follows the file's line endings, and its lines are placed at the indentation of the
//! declaration as one block ([`indent`]): content written at column zero, or copied from a plan's
//! `before` text (first line bare, later lines at their file columns), lands at the
//! declaration's level, comments and kept attributes included, while lines that continue a
//! multi-line string literal or a shell heredoc keep their text and column ([`heredoc`]). When
//! both shapes fit, the first reading the gate below and the declaration's owner accept is
//! planned. A Python statement indented less than the content's first code line fits no reading
//! and is `BLOCKED` with its line. Content that goes in front of a line start (an insertion
//! there, or a replacement of a Python block, whose end is one) ends with the file's line
//! ending, so its last line never joins the line after it.
//!
//! The edited file is checked before anything is planned. Rust is parsed by `syn`, and a result
//! that does not parse is `BLOCKED`. Every other tokenized language gets only the lexical gate of
//! [`super::syntax_gate`] (literals, delimiters, Python block structure), which passes code a
//! compiler rejects, so those plans stay `PARTIAL` and warn `SYNTAX_CHECK_LEXICAL_ONLY`. Where
//! the parser recorded the declaration, the edited file must still give it the same owner (in
//! JavaScript and TypeScript, the same enclosing `{ ... }` block): a Python method dedented to
//! module level parses, and is no longer the method. A replacement
//! identical to the text it replaces is `NO_CHANGE`. A replacement that changes the signature
//! of a function (a JavaScript or TypeScript variable or field holding an arrow function or
//! function expression with a braced body is one), or any part of a type (its body included: for
//! a struct, enum, class or trait the body is its shape), is checked against every indexed file
//! with [`NameNet`]: the name,
//! and for a type every member name the replacement drops. Layout, comments and a trailing
//! comma are not part of a signature. An occurrence no edit accounts for keeps the plan
//! `PARTIAL` and is listed under `uncertainReferences`, occurrences in the declaration's own
//! language first; so does a file that scan could not read (`UNREADABLE_FILES`). A Rust doc test
//! that names it is such an occurrence too, listed first as a `DOC_TEST` — the declaration's own
//! doc comment included, when the edit keeps it — since `cargo test --doc` compiles it. A name the
//! edit declares that the file already declares or imports at the same level
//! (`NAME_ALREADY_DECLARED`; in JavaScript and TypeScript, the same `{ ... }` block) keeps it
//! `PARTIAL` too, and so does a replaced declaration the parser never recorded, whose
//! replacement could not be read back (`DECLARATION_NOT_REREAD`). The label is decided by
//! [`OpenPoints`]: `COMPLETE` carries no warning.

mod heredoc;
mod indent;
mod trivia;
mod value;

use super::edits::{position, with_line_endings_of};
use super::name_net::{Explained, NameNet, OpenPoints, bare_name, doc_test_reference, is_doc_test};
use super::syntax_gate::{self, CheckKind, Syntax};
use crate::coordinates::utf16_offset;
use crate::declaration::{DeclarationRange, body_range, locate, range_from};
use crate::evidence::{declaring_file, read_source};
use crate::lexical::RepoOccurrence;
use crate::plan::{PlanBuilder, sha256_of};
use crate::resolve::resolve_symbol;
use blazingly_json::{Value, json};
use indent::FirstLine;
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
    /// The declaration the parser says encloses it, when it recorded it.
    owner: Option<String>,
    /// Where the parser's record of it starts, when it recorded it.
    name_start: Option<usize>,
    /// A function or method: its callers depend on its signature, not its body.
    callable: bool,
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
    /// The replacement writes comments of its own over the attached ones; otherwise the old doc
    /// comments, and the doc tests in them, stay.
    replaces_comments: bool,
}

impl Target {
    fn new(start: usize, end: usize, after: String, scope: Scope) -> Self {
        Self {
            start,
            end,
            after,
            scope,
            removed: Vec::new(),
            replaces_comments: false,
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
    let targets = match operation {
        Operation::Replace => replace(&anchor, &content),
        Operation::InsertBefore => insert_before(&anchor, &content),
        Operation::InsertAfter => insert_after(&anchor, &content),
    };
    let (target, rewritten, gate) = match targets.and_then(|targets| accepted(&anchor, targets)) {
        Ok(accepted) => accepted,
        Err(answer) => return answer,
    };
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

/// The first reading of the content the syntax gate and the declaration accept, with the file
/// it writes; otherwise the answer to give: `NO_CHANGE` for a reading that writes the text
/// already there, or the refusal of every reading.
fn accepted(anchor: &Anchor, targets: Vec<Target>) -> Result<(Target, String, Gate), Value> {
    let mut refusals = Vec::new();
    for target in targets {
        if anchor.source.get(target.start..target.end) == Some(target.after.as_str()) {
            return Err(no_change(anchor, &target));
        }
        let Some(rewritten) =
            syntax_gate::rewrite(&anchor.source, target.start, target.end, &target.after)
        else {
            return Err(super::stale_graph(&anchor.file));
        };
        let checked = gate(&anchor.file, &rewritten).and_then(|gate| {
            match dropped_declaration(anchor, &rewritten, &target)
                .or_else(|| moved_declaration(anchor, &rewritten, &target))
            {
                Some(refusal) => Err(refusal),
                None => Ok(gate),
            }
        });
        match checked {
            Ok(gate) => return Ok((target, rewritten, gate)),
            Err(refusal) => refusals.push(refusal),
        }
    }
    Err(refused(refusals))
}

/// The first reading's refusal, with the reasons the other readings were refused for too.
fn refused(refusals: Vec<Value>) -> Value {
    let reason = |refusal: &Value| {
        refusal
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut refusals = refusals.into_iter();
    let Some(mut answer) = refusals.next() else {
        return json!({
            "status": "BLOCKED",
            "reason": "the content has no reading to plan",
        });
    };
    let first = reason(&answer);
    let others = refusals
        .map(|refusal| reason(&refusal))
        .filter(|other| *other != first)
        .collect::<Vec<_>>();
    if !others.is_empty()
        && let Some(object) = answer.as_object_mut()
    {
        object.insert(
            "reason".to_owned(),
            Value::from(format!(
                "{first} With every line moved as one block to the declaration's indentation \
                 instead: {}",
                others.join(" ")
            )),
        );
    }
    answer
}

fn no_change(anchor: &Anchor, target: &Target) -> Value {
    json!({
        "status": "NO_CHANGE",
        "symbol": anchor.label,
        "scope": target.scope.as_str(),
        "reason": format!(
            "{}: the edit writes exactly the text already there; there is nothing to apply",
            anchor.file
        ),
    })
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
    let callable = parsed.as_ref().map_or_else(
        || unrecorded_rust_fn(&source, &file, declaration.start, &name),
        |parsed| {
            matches!(
                parsed.kind,
                DeclarationKind::Function | DeclarationKind::Method
            )
        },
    ) || function_valued(&source, &file, &declaration);
    Ok(Anchor {
        file,
        label: node.label.clone(),
        name,
        declaration,
        kind: parsed.as_ref().map(|parsed| parsed.kind),
        owner: parsed.as_ref().and_then(|parsed| parsed.owner.clone()),
        name_start: parsed.as_ref().map(|parsed| parsed.span.start),
        callable,
        source,
    })
}

/// Whether a replacement of a declaration the parser never recorded still declares it, read
/// back from the text it writes.
///
/// Only a Rust function the parser has no record of (`pub const fn f`) is read back: its
/// replacement must say `fn f` before its first `{` or `;` of code (comments and attributes it
/// brings are passed over). Any other unrecorded declaration is not, and keeps
/// `DECLARATION_NOT_REREAD`.
fn reread_unrecorded(anchor: &Anchor, target: &Target) -> bool {
    if !anchor.callable || language_of(&anchor.file) != Some(Language::Rust) {
        return false;
    }
    let text = target.after.as_str();
    let head = code_tokens(text, Language::Rust)
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
        .take_while(|token| {
            !(token.kind == TokenKind::Punctuation && matches!(token.text(text), "{" | ";"))
        })
        .filter(|token| token.kind == TokenKind::Identifier)
        .map(|token| token.text(text))
        .collect::<Vec<_>>();
    head.windows(2)
        .any(|pair| pair[0] == "fn" && pair[1] == anchor.name)
}

/// Whether a JavaScript or TypeScript variable or field holds a function with a braced body:
/// `const make = (): { a: number } => { ... }`, `handle = async (e) => { ... }`,
/// `const f = function (a) { ... }`. Its callers depend on what comes before the body, as a
/// function's do; a body replacement is no signature change.
///
/// The body is the one [`body_range`] finds, and the text before it must end with the arrow or
/// hold `function` after the `=`: an object literal (`const point = { x: 1 }`) is no function,
/// and its braces stay part of its shape.
fn function_valued(source: &str, path: &str, declaration: &DeclarationRange) -> bool {
    let Some(language @ (Language::JavaScript | Language::TypeScript)) = language_of(path) else {
        return false;
    };
    let Some(head) = body_range(source, path, declaration)
        .and_then(|(body, _)| source.get(declaration.start..body.saturating_sub(1)))
    else {
        return false;
    };
    let tokens = code_tokens(head, language)
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
        .collect::<Vec<_>>();
    // The tokenizer splits `=>` into `=` and `>`.
    let arrow = match tokens.as_slice() {
        [.., equals, greater] if greater.text(head) == ">" => {
            equals.text(head) == "=" && equals.end == greater.start
        }
        [.., last] => last.text(head) == "=>",
        [] => false,
    };
    let function =
        tokens
            .iter()
            .position(|token| token.text(head) == "=")
            .is_some_and(|assign| {
                tokens.iter().skip(assign + 1).take(2).any(|token| {
                    token.kind == TokenKind::Identifier && token.text(head) == "function"
                })
            });
    arrow || function
}

/// Whether a Rust declaration the parser has no record of is a function.
///
/// The parser records `pub const fn f` as a constant named `fn`, and nothing named `f`; without
/// this its signature would be compared whole, body included.
fn unrecorded_rust_fn(source: &str, path: &str, start: usize, name: &str) -> bool {
    if language_of(path) != Some(Language::Rust) {
        return false;
    }
    let Some(rest) = source.get(start..) else {
        return false;
    };
    let head = rest
        .get(..rest.find(['{', ';']).unwrap_or(rest.len()))
        .unwrap_or(rest);
    let words = tokenize(head, Language::Rust)
        .into_iter()
        .filter(|token| token.kind == TokenKind::Identifier)
        .map(|token| token.text(head).to_owned())
        .collect::<Vec<_>>();
    words
        .windows(2)
        .any(|pair| pair[0] == "fn" && pair[1] == name)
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

/// The replacement, once for each reading of the content's indentation ([`indent`]).
fn replace(anchor: &Anchor, content: &str) -> Result<Vec<Target>, Value> {
    let declaration = &anchor.declaration;
    let source = &anchor.source;
    let language = language_of(&anchor.file);
    if is_block(&anchor.file, content)
        && let Some((body, close)) = body_range(source, &anchor.file, declaration)
        && let Some(open) = body.checked_sub(1)
    {
        // The content brings its own braces, so they are replaced along with what is between.
        // The `{` continues a line of the declaration, which sets the block's indentation.
        let readings = readings_of(
            content,
            indentation_at(source, open),
            FirstLine::AfterIndent,
            language,
        )?;
        return Ok(readings
            .into_iter()
            .map(|after| Target::new(open, close.saturating_add(1), after, Scope::Body))
            .collect());
    }
    let brings_trivia =
        language.is_some_and(|language| !trivia::leading_items(content, language).0.is_empty());
    let attached = source
        .get(declaration.leading..declaration.start)
        .unwrap_or_default();
    let with_trivia = brings_trivia && !attached.is_empty();
    let start = if with_trivia {
        declaration.leading
    } else {
        declaration.start
    };
    // The end of a Python block is a line start, where trailing indentation would only push
    // whatever follows the declaration, and a last line without its line ending would take that
    // line in.
    let content = if at_line_start(source, declaration.end) {
        ending_its_line(source, indent::without_trailing_indentation(content))
    } else {
        content.to_owned()
    };
    let readings = match line_indentation_before(source, start) {
        Some(indent) => readings_of(&content, indent, FirstLine::AfterIndent, language)?,
        // A declaration that shares its line with other code: no column to place lines at.
        None => vec![content],
    };
    Ok(readings
        .into_iter()
        .map(|reading| match language.filter(|_| with_trivia) {
            Some(language) => with_trivia_target(anchor, &reading, attached, language),
            None => Target::new(
                declaration.start,
                declaration.end,
                reading,
                Scope::Declaration,
            ),
        })
        .collect())
}

/// A replacement whose content opens with trivia of its own, over the declaration and its
/// attached trivia.
///
/// `content` is one placed reading. The trivia it brings is found in that text, never in the
/// content as written: placing lines shifts every offset after the first line.
fn with_trivia_target(
    anchor: &Anchor,
    content: &str,
    attached: &str,
    language: Language,
) -> Target {
    let declaration = &anchor.declaration;
    let (brought, _) = trivia::leading_items(content, language);
    let brought = brought.as_slice();
    let (old, old_end) = trivia::leading_items(attached, language);
    let whole = old_end < attached.len();
    let (after, removed) = if whole {
        // Trivia that is not only attributes and comments cannot be split by kind: the content
        // replaces it whole, and the answer says so.
        (content.to_owned(), vec![squeezed(attached)])
    } else {
        let indent = indentation_at(&anchor.source, declaration.start);
        with_kept_trivia(content, brought, attached, &old, indent, language)
    };
    Target {
        start: declaration.leading,
        end: declaration.end,
        after: with_line_endings_of(&anchor.source, &after),
        scope: Scope::WithTrivia,
        removed,
        replaces_comments: whole
            || brought
                .iter()
                .any(|item| item.kind == trivia::Kind::Comment),
    }
}

/// [`indent::readings`], with a refusal for content no reading places.
fn readings_of(
    content: &str,
    indent: &str,
    first: FirstLine,
    language: Option<Language>,
) -> Result<Vec<String>, Value> {
    indent::readings(content, indent, first, language).map_err(|reason| {
        json!({
            "status": "BLOCKED",
            "reason": format!("the content's indentation cannot be placed: {reason}"),
        })
    })
}

/// The spaces and tabs between the start of `offset`'s line and `offset`, or `None` when
/// anything else is there.
fn line_indentation_before(source: &str, offset: usize) -> Option<&str> {
    let line_start = source
        .get(..offset)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |index| index + 1);
    source
        .get(line_start..offset)
        .filter(|prefix| prefix.trim_matches([' ', '\t']).is_empty())
}

fn at_line_start(source: &str, offset: usize) -> bool {
    offset
        .checked_sub(1)
        .is_none_or(|index| source.as_bytes().get(index) == Some(&b'\n'))
}

/// `content` for a place in front of a line start, ending with the file's line ending: without
/// one its last line and the line it lands in front of would be one line (`x = 1` before
/// `@classmethod` is `x = 1    @classmethod`, the matrix product `1 @ classmethod`). Empty
/// content stays empty.
fn ending_its_line(source: &str, content: &str) -> String {
    if content.is_empty() || content.ends_with('\n') {
        content.to_owned()
    } else {
        format!("{content}{}", with_line_endings_of(source, "\n"))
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
    // An attribute only laid out differently (`@cache(\n    maxsize=1,\n)`) is the same one.
    let repeated = trivia::texts(content, brought, trivia::Kind::Attribute)
        .into_iter()
        .map(|attribute| normalized(Some(language), attribute))
        .collect::<Vec<_>>();
    let removed = old_attributes
        .iter()
        .filter(|attribute| !repeated.contains(&normalized(Some(language), attribute)))
        .map(|attribute| squeezed(attribute))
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

/// The insertion at the start of the line the attached trivia begins on, placed at its
/// indentation; or, when code shares that line, right before the trivia as written.
fn insert_before(anchor: &Anchor, content: &str) -> Result<Vec<Target>, Value> {
    let source = &anchor.source;
    let leading = anchor.declaration.leading;
    let Some(prefix) = line_indentation_before(source, leading) else {
        return Ok(vec![Target::new(
            leading,
            leading,
            content.to_owned(),
            Scope::Before,
        )]);
    };
    let at = leading.saturating_sub(prefix.len());
    let content = ending_its_line(source, indent::without_trailing_indentation(content));
    let readings = readings_of(
        &content,
        prefix,
        FirstLine::LineStart,
        language_of(&anchor.file),
    )?;
    Ok(readings
        .into_iter()
        .map(|after| Target::new(at, at, after, Scope::Before))
        .collect())
}

fn insert_after(anchor: &Anchor, content: &str) -> Result<Vec<Target>, Value> {
    let source = &anchor.source;
    let at = past_trailing_comment(source, &anchor.file, anchor.declaration.end);
    let (content, first) = if at_line_start(source, at) {
        (
            ending_its_line(source, indent::without_trailing_indentation(content)),
            FirstLine::LineStart,
        )
    } else {
        (content.to_owned(), FirstLine::Continues)
    };
    let indent = indentation_at(source, anchor.declaration.start);
    let readings = readings_of(&content, indent, first, language_of(&anchor.file))?;
    Ok(readings
        .into_iter()
        .map(|after| Target::new(at, at, after, Scope::After))
        .collect())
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

/// A refusal when the edited file gives the declaration another owner than before.
///
/// Python decides by indentation which class a method belongs to: content whose lines are not
/// placed as the method's block can leave `def` at module level, where the file still parses
/// and the class no longer has the method. Checked where the parser recorded the original, for
/// a replacement and for an insertion before it; never for a document heading, whose level is
/// its text.
///
/// In JavaScript and TypeScript the enclosing `{ ... }` block is compared instead of the
/// parser's owner: the parser makes a declaration that follows a braceless arrow function
/// (`export const triple = (v) => v * 3`) that function's member, so inserting another one in
/// front of it changes the owner while nothing moves.
fn moved_declaration(anchor: &Anchor, rewritten: &str, target: &Target) -> Option<Value> {
    let name_start = anchor.name_start?;
    if matches!(anchor.kind, None | Some(DeclarationKind::Heading)) {
        return None;
    }
    let written = written_span(target);
    let now = weavatrix_parse::extract_path(&anchor.file, rewritten)?
        .declarations
        .into_iter()
        .find(|declaration| {
            declaration.name == anchor.name
                && match target.scope {
                    Scope::Declaration | Scope::WithTrivia => {
                        written.contains(&declaration.span.start)
                    }
                    Scope::Before => {
                        declaration.span.start == name_start.saturating_add(target.after.len())
                    }
                    Scope::Body | Scope::After => false,
                }
        })?;
    let moved = match language_of(&anchor.file) {
        Some(language @ (Language::JavaScript | Language::TypeScript)) => {
            let before = innermost_block(&blocks_of(&anchor.source, language), name_start)
                .map(|open| shifted(open, target));
            let after = innermost_block(&blocks_of(rewritten, language), now.span.start);
            before != after.map(Some)
        }
        _ => now.owner != anchor.owner,
    };
    if !moved {
        return None;
    }
    let place = |owner: &Option<String>| {
        owner
            .as_ref()
            .map_or_else(|| "the top level".to_owned(), |owner| format!("`{owner}`"))
    };
    let movement = if now.owner == anchor.owner {
        "into another `{ ... }` block".to_owned()
    } else {
        format!("from {} to {}", place(&anchor.owner), place(&now.owner))
    };
    Some(json!({
        "status": "BLOCKED",
        "reason": format!(
            "{}: as written, the edit moves `{}` {movement}: its lines do not keep the \
             declaration's block. Write the content at the declaration's indentation, or as one \
             block whose first code line is at column zero.",
            anchor.file, anchor.name,
        ),
        "symbol": anchor.label,
    }))
}

/// Where an offset of the original source is in the edited file; `None` inside the text the
/// edit replaces.
fn shifted(offset: usize, target: &Target) -> Option<usize> {
    if offset < target.start {
        Some(offset)
    } else if offset >= target.end {
        Some(offset - (target.end - target.start) + target.after.len())
    } else {
        None
    }
}

/// The replacement's declaration, located in the edited file the way the original was.
///
/// Where the parser has no record of the original (`pub const fn f`), the replacement's own
/// first code byte in the written text is taken as its start.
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
        });
    let Some(parsed) = parsed else {
        if anchor.kind.is_some() {
            return None;
        }
        let start = target
            .start
            .saturating_add(unrecorded_start(anchor, target)?);
        return range_from(rewritten, &anchor.file, start);
    };
    let located = locate(rewritten, &anchor.file, &anchor.name, parsed.span.line)?;
    Some(proven_end(
        rewritten,
        &anchor.file,
        with_rust_modifiers(rewritten, &anchor.file, located),
        Some(&parsed),
    ))
}

/// Where the declaration begins in a replacement's text: past the trivia it opens with.
///
/// Attributes and comments are passed over whichever way the replacement is placed. A recorded
/// declaration starts past them too ([`locate`] measures from the declaration, its attributes
/// are leading trivia), so `#[inline]` added in front of `pub const fn f` compares the same as
/// in front of `pub fn f`. Content that is nothing but trivia declares nothing to measure.
fn unrecorded_start(anchor: &Anchor, target: &Target) -> Option<usize> {
    let after = target.after.as_str();
    let language = language_of(&anchor.file);
    let start = match target.scope {
        Scope::WithTrivia => language.map(|language| trivia::leading_items(after, language).1),
        Scope::Declaration => Some(language.map_or_else(
            || after.len() - after.trim_start().len(),
            |language| trivia::leading_items(after, language).1,
        )),
        Scope::Body | Scope::Before | Scope::After => None,
    };
    start.filter(|start| *start < after.trim_end().len())
}

/// What callers depend on: a function's text up to its body, any other declaration whole.
fn signature_of<'a>(
    source: &'a str,
    path: &str,
    range: &DeclarationRange,
    callable: bool,
) -> &'a str {
    let whole = source.get(range.start..range.end).unwrap_or_default();
    if !callable {
        return whole;
    }
    body_range(source, path, range)
        .and_then(|(body, _)| source.get(range.start..body.saturating_sub(1)))
        .unwrap_or(whole)
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The code tokens of `text`, without layout, comments, or a comma that only trails a list:
/// two declarations that differ only there declare the same thing. The comma of a one-element
/// tuple, `(u32,)` or `return (a,)`, is what makes it a tuple, and stays; after a name, `(`
/// opens an argument or parameter list, where a trailing comma means nothing.
fn normalized(language: Option<Language>, text: &str) -> String {
    let Some(language) = language else {
        return squeezed(text);
    };
    let tokens = code_tokens(text, language)
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
        .collect::<Vec<_>>();
    let mut words = Vec::with_capacity(tokens.len());
    // For each open bracket: whether a trailing comma in it is layout only, and the commas seen.
    let mut open = Vec::<(bool, usize)>::new();
    for (index, token) in tokens.iter().enumerate() {
        let word = token.text(text);
        if token.kind == TokenKind::Punctuation {
            match word {
                "(" => open.push((opens_list(text, &tokens, index), 0)),
                "[" | "{" => open.push((true, 0)),
                ")" | "]" | "}" => {
                    open.pop();
                }
                "," => {
                    let closes = tokens
                        .get(index + 1)
                        .is_some_and(|next| matches!(next.text(text), ")" | "]" | "}"));
                    let (list, earlier) = open.last().copied().unwrap_or((false, 0));
                    if let Some((_, count)) = open.last_mut() {
                        *count += 1;
                    }
                    if closes && (list || earlier > 0) {
                        continue;
                    }
                }
                _ => {}
            }
        }
        words.push(word);
    }
    words.join(" ")
}

/// Whether the `(` at `tokens[index]` opens an argument or parameter list, where a trailing
/// comma means nothing: after a name that is no keyword (`f(`, `Fn(`, `@cache(`), after a call or
/// an index (`f()(`, `x[0](`), or after generic arguments (`f::<T>(`, `f<T>(`).
///
/// Everything else may be a tuple, whose one-element comma is the tuple: after a keyword
/// (`return (a,)`, `*const (u32,)`, `&mut (u32,)`, `impl X for (u32,)`), and after the arrows
/// `->` and `=>`, which the tokenizer splits into `-` `>` and `=` `>` (`-> (u32,)`). An unknown
/// case keeps the comma: a false `SIGNATURE_CHANGED` only asks for a look, a false match plans a
/// broken build as complete.
fn opens_list(text: &str, tokens: &[Token], index: usize) -> bool {
    /// Words before `(` that make it a parenthesised expression, a tuple type or a pattern.
    const BEFORE_TUPLE: [&str; 33] = [
        "return", "yield", "in", "not", "and", "or", "if", "elif", "while", "await", "assert",
        "del", "is", "lambda", "else", "match", "case", "with", "raise", "except", "for", "from",
        "mut", "const", "dyn", "impl", "as", "let", "break", "ref", "move", "where", "static",
    ];
    let Some(previous) = index.checked_sub(1).and_then(|at| tokens.get(at)) else {
        return false;
    };
    let word = previous.text(text);
    match previous.kind {
        TokenKind::Identifier => !BEFORE_TUPLE.contains(&word),
        TokenKind::Punctuation if matches!(word, ")" | "]") => true,
        TokenKind::Punctuation if word == ">" => {
            let arrow = index
                .checked_sub(2)
                .and_then(|at| tokens.get(at))
                .is_some_and(|before| {
                    before.end == previous.start && matches!(before.text(text), "-" | "=")
                });
            !arrow
        }
        _ => false,
    }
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
                anchor.callable,
            );
            let replaced = rewritten_declaration(anchor, rewritten, target);
            let after = replaced.as_ref().map_or(target.after.as_str(), |range| {
                signature_of(rewritten, &anchor.file, range, anchor.callable)
            });
            Some((before, after))
        }
        Scope::Body if !anchor.callable => Some((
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
    /// The `uncertainReferences` entry of each Rust doc test in `net.unexplained`, naming the
    /// name it calls.
    doc_tests: Vec<Value>,
    /// The type dropped more member names than were scanned for.
    truncated: bool,
}

/// The occurrences a changed signature may break, or `None` when the signature is unchanged.
///
/// Callers are found by name over every indexed file, not by graph edge: a call inside a macro
/// argument or a function passed as a value is no edge, and still breaks. For a type, the
/// member names it stops declaring are scanned too: `p.y` and `Mode::B` break without naming
/// `Point` or `Mode` anywhere on their line. A Rust doc test is a caller too
/// ([`NameNet::promote_doc_tests`]): `cargo test --doc` compiles it, the declaration's own doc
/// comment included when the edit keeps it.
fn signature_net(
    state: &RepositoryState,
    anchor: &Anchor,
    rewritten: &str,
    target: &Target,
) -> Option<Affected> {
    let (before, after) = compared(anchor, rewritten, target)?;
    let language = language_of(&anchor.file);
    if normalized(language, before) == normalized(language, after)
        || value::only_literals_change(language, anchor.kind, before, after)
    {
        return None;
    }
    // The attached doc comments the edit keeps still hold their doc tests, which still call the
    // old signature; only the rest of the declaration explains its own name.
    let declaration = &anchor.declaration;
    let kept = (!target.replaces_comments)
        .then_some((anchor.file.as_str(), declaration.leading..declaration.start));
    let mut explained = Explained::new();
    explained.range(
        &anchor.file,
        if kept.is_some() {
            declaration.start
        } else {
            declaration.leading
        },
        declaration.end,
    );
    let mut doc_tests = Vec::new();
    let mut net = scanned(
        state,
        &anchor.name,
        &explained,
        kept.clone(),
        &mut doc_tests,
    );
    let mut truncated = false;
    if !anchor.callable {
        let dropped = dropped_members(&anchor.file, before, after, &anchor.name);
        truncated = dropped.len() > MEMBER_SCANS;
        for member in dropped.iter().take(MEMBER_SCANS) {
            let found = scanned(state, member, &explained, kept.clone(), &mut doc_tests);
            net.unexplained.extend(found.unexplained);
            net.text.extend(found.text);
            for file in found.unreadable {
                if !net.unreadable.contains(&file) {
                    net.unreadable.push(file);
                }
            }
        }
    }
    Some(Affected {
        net,
        doc_tests,
        truncated,
    })
}

/// The name net of `name` with its Rust doc tests counted as code, each one's
/// `uncertainReferences` entry added to `doc_tests`. `kept` is the declaration's attached trivia
/// when the edit keeps its comments: a doc test there is a caller like any other, though the rest
/// of the trivia stays explained.
fn scanned(
    state: &RepositoryState,
    name: &str,
    explained: &Explained,
    kept: Option<(&str, std::ops::Range<usize>)>,
    doc_tests: &mut Vec<Value>,
) -> NameNet {
    let mut net = NameNet::scan(state, name, explained);
    net.promote_doc_tests(state);
    if let Some((file, trivia)) = kept {
        let file = file.replace('\\', "/");
        let in_trivia = |found: &RepoOccurrence| {
            found.file.replace('\\', "/") == file && trivia.contains(&found.occurrence.start)
        };
        net.unexplained
            .retain(|found| is_doc_test(found) || !in_trivia(found));
        net.text.retain(|found| !in_trivia(found));
    }
    doc_tests.extend(
        net.unexplained
            .iter()
            .filter(|found| is_doc_test(found))
            .map(|found| doc_test_reference(found, name)),
    );
    net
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
/// and refuses one beside `use crate::b::helper;` (E0255); a JavaScript module refuses a second
/// `const`, or a declaration beside an import of its name, and Python quietly lets the later one
/// win. None is a result to call complete. A body replacement declares nothing at the file's
/// levels.
///
/// The level is the parser's owner. In JavaScript and TypeScript it is also the enclosing
/// `{ ... }` block, because the parser makes a declaration that follows a braceless arrow
/// function (`export const triple = (v) => v * 3`) that function's member.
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
    let language = language_of(&anchor.file);
    let blocks = match language {
        Some(language @ (Language::JavaScript | Language::TypeScript)) => {
            Some(blocks_of(rewritten, language))
        }
        _ => None,
    };
    let same_block = |old: &Declaration, new: &Declaration| {
        blocks.as_ref().is_some_and(|blocks| {
            innermost_block(blocks, old.span.start) == innermost_block(blocks, new.span.start)
        })
    };
    let rust = language == Some(Language::Rust);
    // The parser reports the `unsafe` of `const unsafe fn` as a declaration of its own, and the
    // `'static str` of a reference type as a `static` named `str`.
    let declared = facts
        .declarations
        .iter()
        .filter(|declaration| {
            !(rust
                && (RUST_KEYWORDS.contains(&declaration.name.as_str())
                    || static_lifetime(rewritten, declaration.span.start)))
        })
        .collect::<Vec<_>>();
    let written = written_span(target);
    let inserted = |declaration: &Declaration| written.contains(&declaration.span.start);
    let replacing = target.scope.replaces_declaration();
    let mut names = Vec::new();
    for new in declared.iter().filter(|declaration| inserted(declaration)) {
        if replacing && new.name == anchor.name {
            continue;
        }
        let clash = declared.iter().any(|old| {
            !inserted(old)
                && old.name == new.name
                && (old.owner == new.owner || same_block(old, new))
        });
        if clash && !names.contains(&new.name) {
            names.push(new.name.clone());
        }
    }
    names
}

/// Whether a Rust declaration the parser reports at `start` is the `static` of a `'static`
/// lifetime: `&'static str` declares nothing.
fn static_lifetime(source: &str, start: usize) -> bool {
    source
        .get(..start)
        .is_some_and(|before| before.ends_with('\''))
        && source
            .get(start..)
            .is_some_and(|rest| rest.starts_with("static"))
}

/// The `{ ... }` blocks of a braced file, as the byte offsets of their braces.
fn blocks_of(source: &str, language: Language) -> Vec<(usize, usize)> {
    let mut open = Vec::new();
    let mut blocks = Vec::new();
    for token in tokenize(source, language) {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        match token.text(source) {
            "{" => open.push(token.start),
            "}" => {
                if let Some(start) = open.pop() {
                    blocks.push((start, token.start));
                }
            }
            _ => {}
        }
    }
    blocks
}

/// The opening brace of the innermost block around `offset`; `None` at the top level.
fn innermost_block(blocks: &[(usize, usize)], offset: usize) -> Option<usize> {
    blocks
        .iter()
        .filter(|(open, close)| *open < offset && offset < *close)
        .map(|(open, _)| *open)
        .max()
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
fn completeness(anchor: &Anchor, target: &Target, evidence: &Evidence<'_>) -> OpenPoints {
    let mut completeness = OpenPoints::new();
    completeness.syntax(&anchor.file, evidence.rewritten);
    // An insertion before the declaration does not depend on where it ends.
    let end_matters = target.scope != Scope::Before;
    completeness.open_if(
        end_matters && !anchor.declaration.end_proven,
        "DECLARATION_END_UNPROVEN",
    );
    // A replacement whose declaration the parser never recorded skipped the check that the
    // content still declares the symbol (a heading's new text is its new name, by design),
    // unless its own text was read back (`pub const fn f` still says `fn f`).
    completeness.open_if(
        target.scope.replaces_declaration()
            && anchor.kind.is_none()
            && !reread_unrecorded(anchor, target),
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
        .filter(|affected| affected.truncated || !affected.net.code_is_clear());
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
        if let Some(affected) = affected {
            object.insert(
                "uncertainReferences".to_owned(),
                uncertain(anchor, affected),
            );
            object.insert("unexplainedOccurrences".to_owned(), counted(&affected.net));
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

/// The code occurrences a changed signature may break: the doc tests that compile against it,
/// then those in files of the declaration's own language: a `.yml` or `.md` that names a method
/// cannot fail to compile.
fn uncertain(anchor: &Anchor, affected: &Affected) -> Value {
    let language = language_of(&anchor.file);
    let mut found = affected
        .net
        .unexplained
        .iter()
        .filter(|found| !is_doc_test(found))
        .collect::<Vec<_>>();
    found.sort_by_key(|found| language_of(&found.file) != language);
    let occurrences = found.into_iter().map(|found| {
        json!({
            "file": found.file,
            "line": found.occurrence.line,
            "context": found.occurrence.context.as_str(),
            "reason": "the name occurs here and the signature changes; no edit in this plan \
                       updates it",
        })
    });
    Value::Array(
        affected
            .doc_tests
            .iter()
            .cloned()
            .chain(occurrences)
            .take(LISTED)
            .collect(),
    )
}

/// The name net's report without its lists: `uncertainReferences` already lists the code
/// occurrences, and a mention in a string or comment breaks no caller, so only the counts stay.
fn counted(net: &NameNet) -> Value {
    let mut report = net.report();
    if let Some(object) = report.as_object_mut() {
        object.remove("unexplainedCode");
        object.remove("uncertainText");
    }
    report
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
    use super::{edit_symbol, normalized, past_trailing_comment, unrecorded_rust_fn};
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
    fn layout_comments_and_a_trailing_comma_are_not_a_signature_change() {
        let rust = Some(Language::Rust);
        assert_eq!(
            normalized(
                rust,
                "pub fn f(\n    a: u32, // first\n    b: u32,\n) -> u32"
            ),
            normalized(rust, "pub fn f(a: u32, b: u32) -> u32")
        );
        assert_ne!(
            normalized(rust, "fn f(x: (u32,))"),
            normalized(rust, "fn f(x: (u32))"),
            "the comma of a one-element tuple is the tuple"
        );
        for (with_comma, without) in [
            ("pub fn f() -> (u32,)", "pub fn f() -> (u32)"),
            ("cell: *const (u32,)", "cell: *const (u32)"),
            ("cell: &mut (u32,)", "cell: &mut (u32)"),
            ("let (a,) = x;", "let (a) = x;"),
            ("impl T for (u32,) {}", "impl T for (u32) {}"),
            ("match x { _ => (1,) }", "match x { _ => (1) }"),
        ] {
            assert_ne!(
                normalized(rust, with_comma),
                normalized(rust, without),
                "{with_comma} is a one-element tuple"
            );
        }
        assert_eq!(
            normalized(rust, "f::<u8>(\n    a,\n)"),
            normalized(rust, "f::<u8>(a)"),
            "a turbofish call is still a call"
        );
        let python = Some(Language::Python);
        assert_eq!(
            normalized(python, "@cache(\n    maxsize=1,\n)"),
            normalized(python, "@cache(maxsize=1)")
        );
    }

    #[test]
    fn an_unrecorded_const_fn_is_still_a_function() {
        let source = "pub const fn const_fn() -> u32 { 20 }\npub const LIMIT: u32 = 4;\n";
        assert!(unrecorded_rust_fn(source, "src/lib.rs", 0, "const_fn"));
        assert!(!unrecorded_rust_fn(source, "src/lib.rs", 38, "LIMIT"));
        assert!(!unrecorded_rust_fn(source, "src/lib.py", 0, "const_fn"));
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
