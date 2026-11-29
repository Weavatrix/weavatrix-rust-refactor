//! Whether source still parses after an edit.
//!
//! Rust files go through `syn` and JSON files through a JSON parser. Every other language this
//! crate can tokenize is checked for an unterminated literal or comment and for an unmatched
//! `()`, `[]`, or `{}`. JavaScript and TypeScript are also checked for a string literal that runs
//! past its line and for an operator left with no operand before a closer or a statement
//! keyword. Python is also checked for its block structure — an opener without an indented body,
//! an unexpected indent, a dedent onto no enclosing level, tabs and spaces that disagree, a
//! block header with no `:`, a line that ends on an operator — and for import statements in
//! another language's syntax. A `.jsonc` file and a `.json` file whose reader accepts comments
//! (`tsconfig.json`, VS Code settings, …) are parsed as JSON with comments; any other `.json`
//! file that was not strict JSON before the plan falls back to that parse, then to the lexical
//! check. A file a plan creates gets no lexical fallback: new JSON must parse. A language with
//! no tokenizer is reported as unchecked; a plan must not claim that check ran.
//!
//! The lexical checks are a floor, not a parser: they can pass a file a compiler rejects. They
//! never fail a file the language accepts, which is what lets [`regression`] refuse an edit on
//! their word.

use blazingly_json::{Value, json};
use weavatrix_parse::{Language, Token, TokenKind, tokenize};

pub(super) enum Syntax {
    Proven,
    Unchecked,
    Refused(Value),
}

/// How thoroughly [`check`] can examine a file of a given path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckKind {
    /// A real parser accepts or rejects the file: Rust through `syn`, JSON through a JSON
    /// parser.
    Parsed,
    /// The tokenizer checks literals, comments and bracket balance (and, for Python, block
    /// structure). A pass is necessary, not sufficient.
    Lexical,
    /// No check runs; nothing about the file's syntax may be claimed.
    None,
}

impl CheckKind {
    /// The name an answer reports for the check: `PARSED`, `LEXICAL` or `NONE`.
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Parsed => "PARSED",
            Self::Lexical => "LEXICAL",
            Self::None => "NONE",
        }
    }
}

/// Which check [`check`] runs first for `path`, decided by its extension.
pub(super) fn check_kind(path: &str) -> CheckKind {
    checks(path)
        .first()
        .map_or(CheckKind::None, |check| check.kind())
}

fn extension(path: &str) -> Option<&str> {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
}

/// One check a file can be put through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    Rust,
    /// Strict JSON.
    Json,
    /// JSON with `//` and `/* */` comments and trailing commas, as TypeScript and VS Code read
    /// their configuration files.
    Jsonc,
    /// The tokenizer's checks; `script` adds the JavaScript/TypeScript statement checks, which
    /// are left off for JSX, whose text content the tokenizer cannot tell from code.
    Tokens {
        language: Language,
        script: bool,
    },
}

/// The checks `path` gets, strongest first. A later check is a fallback for a file the
/// stronger one refuses before any edit — JSON with comments, say — never a second opinion on a
/// file the stronger one accepted.
///
/// A `.jsonc` file, and a `.json` file whose reader is known to accept comments (`tsconfig`,
/// `jsconfig`, `VSCode` and dev-container settings, `ESLint`, Deno), is parsed as JSON with
/// comments from the start: a comment added to one is not a break. Any other `.json` file is
/// parsed strictly, and only a file that is already not strict JSON falls back to the JSONC
/// parse.
fn checks(path: &str) -> Vec<Check> {
    let Some(extension) = extension(path) else {
        return Vec::new();
    };
    let lower = extension.to_ascii_lowercase();
    let lexical_json = Check::Tokens {
        language: Language::JavaScript,
        script: false,
    };
    match lower.as_str() {
        "rs" => vec![Check::Rust],
        "jsonc" => vec![Check::Jsonc, lexical_json],
        "json" if reads_comments(path) => vec![Check::Jsonc, lexical_json],
        "json" => vec![Check::Json, Check::Jsonc, lexical_json],
        _ => Language::from_extension(&lower).map_or_else(Vec::new, |language| {
            let script = matches!(language, Language::JavaScript | Language::TypeScript)
                && !matches!(lower.as_str(), "jsx" | "tsx");
            vec![Check::Tokens { language, script }]
        }),
    }
}

/// A `.json` file whose well-known reader accepts comments and trailing commas.
fn reads_comments(path: &str) -> bool {
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let mut parts = normalized.rsplit('/');
    let name = parts.next().unwrap_or_default();
    let in_vscode = parts.next() == Some(".vscode");
    in_vscode
        || name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || matches!(
            name,
            "devcontainer.json" | ".devcontainer.json" | ".eslintrc.json" | "deno.json"
        )
}

/// What one check said about one text.
enum Outcome {
    Pass,
    Fail(String),
    /// The check could not run (the parser's thread failed); nothing is known.
    Unavailable,
}

impl Check {
    const fn kind(self) -> CheckKind {
        match self {
            Self::Rust | Self::Json | Self::Jsonc => CheckKind::Parsed,
            Self::Tokens { .. } => CheckKind::Lexical,
        }
    }

    /// The check in words, for a reason that says which one judged a file.
    const fn name(self) -> &'static str {
        match self {
            Self::Rust => "Rust parse",
            Self::Json => "strict JSON parse",
            Self::Jsonc => "JSON-with-comments parse",
            Self::Tokens { .. } => "lexical check",
        }
    }

    fn run(self, source: &str) -> Outcome {
        match self {
            Self::Rust => rust_file(source),
            Self::Json => json_file(source),
            Self::Jsonc => jsonc_file(source),
            Self::Tokens { language, script } => match lexical_error(source, language, script) {
                Some(message) => Outcome::Fail(message),
                None => Outcome::Pass,
            },
        }
    }
}

/// Which check ran on one written file, and what it found.
pub(super) struct Examination {
    /// The check whose verdict on the result counts: `None` when no check could judge it.
    pub(super) gate: CheckKind,
    /// The check passed the file before the edit and fails it after: the message.
    pub(super) regression: Option<String>,
    /// Why the gate is weaker than the file type's strongest check, or why there is none.
    pub(super) reason: Option<String>,
}

/// Examines one file a plan writes. `before` is `None` for a file the plan creates, whose
/// content must pass on its own.
///
/// The result is judged by the strongest check `before` passes, so a regression is always
/// measured against a check that held before the plan: JSON that parsed must still parse, and
/// JSON with comments must still pass the lexical check. A file that passed no check before has
/// gate `NONE` — whatever the plan does to it, no check here can tell.
pub(super) fn examine(path: &str, before: Option<&str>, after: &str) -> Examination {
    let levels = checks(path);
    let Some(strongest) = levels.first().copied() else {
        return Examination {
            gate: CheckKind::None,
            regression: None,
            reason: Some("no syntax check exists for this kind of file".to_owned()),
        };
    };
    let weaker = |check: Check| {
        (check != strongest).then(|| {
            format!(
                "it does not pass the {}{}, so the {} ({}) judged it",
                strongest.name(),
                if before.is_some() {
                    " (it did not before this plan either)"
                } else {
                    ""
                },
                check.name(),
                check.kind().label()
            )
        })
    };
    let Some(before) = before else {
        return examine_new(strongest, &levels, after, &weaker);
    };
    let mut first_failure = None;
    let mut held = None;
    for check in &levels {
        match check.run(before) {
            Outcome::Pass => {
                held = Some(*check);
                break;
            }
            Outcome::Fail(message) => {
                first_failure.get_or_insert(message);
            }
            Outcome::Unavailable => {}
        }
    }
    let Some(check) = held else {
        return Examination {
            gate: CheckKind::None,
            regression: None,
            reason: Some(first_failure.map_or_else(
                || "the syntax check could not run".to_owned(),
                |message| {
                    format!(
                        "it did not pass the {} before this plan ({message}), so no check can \
                         tell what the plan breaks",
                        strongest.name()
                    )
                },
            )),
        };
    };
    match check.run(after) {
        Outcome::Pass => Examination {
            gate: check.kind(),
            regression: None,
            reason: weaker(check),
        },
        Outcome::Fail(message) => Examination {
            gate: check.kind(),
            regression: Some(message),
            reason: weaker(check),
        },
        Outcome::Unavailable => Examination {
            gate: CheckKind::None,
            regression: None,
            reason: Some("the syntax check could not run on the result".to_owned()),
        },
    }
}

/// A created file: the first check its content passes is its gate; failing every check is a
/// regression reported in the strongest check's words.
///
/// Only checks as strong as the strongest one count. A fallback exists for a file that was
/// already outside the strongest check before a plan touched it; a file the plan writes from
/// nothing has no such history, so new JSON that no JSON parse accepts is refused rather than
/// passed on the lexical check's word.
fn examine_new(
    strongest: Check,
    levels: &[Check],
    after: &str,
    weaker: &dyn Fn(Check) -> Option<String>,
) -> Examination {
    let mut first_failure = None;
    for check in levels
        .iter()
        .filter(|check| check.kind() == strongest.kind())
    {
        match check.run(after) {
            Outcome::Pass => {
                return Examination {
                    gate: check.kind(),
                    regression: None,
                    reason: weaker(*check),
                };
            }
            Outcome::Fail(message) => {
                first_failure.get_or_insert((check.kind(), message));
            }
            Outcome::Unavailable => {}
        }
    }
    match first_failure {
        Some((gate, message)) => Examination {
            gate,
            regression: Some(message),
            reason: None,
        },
        None => Examination {
            gate: CheckKind::None,
            regression: None,
            reason: Some("the syntax check could not run on the content".to_owned()),
        },
    }
}

/// The file with `source[start..end]` replaced by `content`.
pub(super) fn rewrite(source: &str, start: usize, end: usize, content: &str) -> Option<String> {
    if start > end
        || end > source.len()
        || !source.is_char_boundary(start)
        || !source.is_char_boundary(end)
    {
        return None;
    }
    let mut rewritten = String::with_capacity(source.len() - (end - start) + content.len());
    rewritten.push_str(&source[..start]);
    rewritten.push_str(content);
    rewritten.push_str(&source[end..]);
    Some(rewritten)
}

/// Parses `source` as the language of `path`.
///
/// `Proven` only when the strongest check for the path passes — [`check_kind`] names it. A file
/// that fails it but passes a fallback (JSON with comments) is `Unchecked`, because the check
/// [`check_kind`] promises did not pass; a file that fails every check is refused.
pub(super) fn check(path: &str, source: &str) -> Syntax {
    let levels = checks(path);
    let Some(strongest) = levels.first() else {
        return Syntax::Unchecked;
    };
    match strongest.run(source) {
        Outcome::Pass => Syntax::Proven,
        Outcome::Unavailable => Syntax::Unchecked,
        Outcome::Fail(message) => {
            if levels
                .iter()
                .skip(1)
                .any(|check| matches!(check.run(source), Outcome::Pass))
            {
                Syntax::Unchecked
            } else {
                Syntax::Refused(refusal(path, &message))
            }
        }
    }
}

/// An `INVALID_PLAN` refusal when the edit breaks a file that parsed before it.
///
/// `Some` only when `before` passes a check and `after` fails that same check; the refusal
/// names the file and carries `path` and `message` fields for a caller that lists several. A
/// file that was already broken, or that no check covers, is not this edit's regression and
/// gives `None` — a caller must not read that `None` as proof the result parses.
pub(super) fn regression(path: &str, before: &str, after: &str) -> Option<Value> {
    let held = checks(path)
        .into_iter()
        .find(|check| matches!(check.run(before), Outcome::Pass))?;
    let Outcome::Fail(message) = held.run(after) else {
        return None;
    };
    let mut answer = refusal(path, &message);
    if let Some(object) = answer.as_object_mut() {
        object.insert("path".to_owned(), path.into());
        object.insert("message".to_owned(), message.into());
    }
    Some(answer)
}

/// A JSON document, a byte-order mark allowed. The parser is the one this crate reads JSON
/// with, so a file it accepts is one every JSON reader accepts.
fn json_file(source: &str) -> Outcome {
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    match blazingly_json::from_str::<Value>(text) {
        Ok(_) => Outcome::Pass,
        Err(error) => Outcome::Fail(brief(&error.to_string())),
    }
}

/// JSON with comments, as TypeScript and VS Code read it: `//` and `/* */` comments and a comma
/// before a closing bracket are allowed. Both are blanked out — line breaks kept, so a parser
/// error still names the right line — and the rest is parsed as strict JSON.
fn jsonc_file(source: &str) -> Outcome {
    match without_comments(source) {
        Ok(text) => json_file(&text),
        Err(message) => Outcome::Fail(message),
    }
}

/// `source` with its comments and trailing commas replaced by spaces; an unterminated block
/// comment is an error.
fn without_comments(source: &str) -> Result<String, String> {
    let characters = source.chars().collect::<Vec<_>>();
    let mut blanked = String::with_capacity(source.len());
    let mut index = 0;
    let mut line = 1;
    let mut in_string = false;
    // Where in `blanked` the last comma outside a string sits, while only blanks follow it.
    let mut comma = None;
    while let Some(&character) = characters.get(index) {
        let next = characters.get(index + 1).copied();
        index += 1;
        if in_string {
            blanked.push(character);
            match character {
                '\\' => {
                    if let Some(escaped) = next {
                        blanked.push(escaped);
                        index += 1;
                    }
                }
                '"' => in_string = false,
                '\n' => line += 1,
                _ => {}
            }
            continue;
        }
        match (character, next) {
            ('/', Some('/')) => {
                blanked.push(' ');
                while let Some(&skipped) = characters.get(index) {
                    if matches!(skipped, '\n' | '\r') {
                        break;
                    }
                    blanked.push(' ');
                    index += 1;
                }
            }
            ('/', Some('*')) => {
                let opened = line;
                blanked.push_str("  ");
                index += 1;
                loop {
                    match characters.get(index).copied() {
                        None => {
                            return Err(format!("line {opened}: unterminated block comment"));
                        }
                        Some('*') if characters.get(index + 1) == Some(&'/') => {
                            blanked.push_str("  ");
                            index += 2;
                            break;
                        }
                        Some(kept @ ('\n' | '\r')) => {
                            if kept == '\n' {
                                line += 1;
                            }
                            blanked.push(kept);
                            index += 1;
                        }
                        Some(_) => {
                            blanked.push(' ');
                            index += 1;
                        }
                    }
                }
            }
            _ => {
                match character {
                    '"' => {
                        in_string = true;
                        comma = None;
                    }
                    ',' => comma = Some(blanked.len()),
                    '}' | ']' => {
                        if let Some(at) = comma.take() {
                            blanked.replace_range(at..=at, " ");
                        }
                    }
                    '\n' => line += 1,
                    blank if blank.is_whitespace() => {}
                    _ => comma = None,
                }
                blanked.push(character);
            }
        }
    }
    Ok(blanked)
}

/// `syn` runs on a thread of its own: its spans live in a thread-local source map that only
/// a finished thread frees, and a long-running server checks every file it ever plans.
fn rust_file(source: &str) -> Outcome {
    let parsed = crate::lexical::on_fresh_thread(|| {
        syn::parse_file(source).map(drop).map_err(|error| {
            let text = error.to_string();
            let start = error.span().start();
            let first = text.lines().next().unwrap_or("the file does not parse");
            if start.line > 0 {
                format!("line {}: {first}", start.line)
            } else {
                first.to_owned()
            }
        })
    });
    match parsed {
        Some(Ok(())) => Outcome::Pass,
        Some(Err(message)) => Outcome::Fail(brief(&message)),
        None => Outcome::Unavailable,
    }
}

fn refusal(path: &str, message: &str) -> Value {
    json!({
        "status": "INVALID_PLAN",
        "reason": format!("{path}: the edit does not parse: {message}"),
    })
}

fn brief(line: &str) -> String {
    let mut short = line.chars().take(180).collect::<String>();
    if line.chars().count() > 180 {
        short.push('…');
    }
    short
}

fn lexical_error(source: &str, language: Language, script: bool) -> Option<String> {
    let tokens = tokenize(source, language);
    if let Some(token) = tokens
        .iter()
        .find(|token| token.kind == TokenKind::Unterminated)
    {
        return Some(format!(
            "line {}: unterminated literal or comment",
            token.line
        ));
    }
    let mut stack = Vec::<&str>::new();
    for token in &tokens {
        if token.kind != TokenKind::Punctuation {
            continue;
        }
        let text = token.text(source);
        match text {
            "(" | "[" | "{" => stack.push(closer(text)),
            ")" | "]" | "}" if stack.pop() != Some(text) => {
                return Some(format!("line {}: unmatched '{text}'", token.line));
            }
            _ => {}
        }
    }
    if let Some(open) = stack.last() {
        return Some(format!("unclosed delimiter, expected {open}"));
    }
    if language == Language::Python {
        return single_line_string_error(source, &tokens, false)
            .or_else(|| python_structure(source, &tokens));
    }
    if script && !looks_like_jsx(source, &tokens) {
        return single_line_string_error(source, &tokens, true)
            .or_else(|| dangling_operator(source, &tokens));
    }
    None
}

/// A `'…'` or `"…"` literal that holds a raw line break. Neither JavaScript nor Python accepts
/// one: a string continues onto the next line only through a backslash. The tokenizer reads
/// such a string on to its closing quote, so the bracket check alone never sees it.
///
/// Python's triple-quoted strings may span lines and are skipped; JavaScript has none, and its
/// template literals are not quoted with either character. A Python f-string (or 3.14 t-string)
/// may break its line inside a `{…}` replacement field (PEP 701, Python 3.12), so only a break
/// outside every field is refused there.
fn single_line_string_error(source: &str, tokens: &[Token], script: bool) -> Option<String> {
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != TokenKind::String {
            continue;
        }
        let text = token.text(source);
        let Some(quote) = text
            .chars()
            .next()
            .filter(|quote| matches!(quote, '\'' | '"'))
        else {
            continue;
        };
        if !script && text.starts_with(&quote.to_string().repeat(3)) {
            continue;
        }
        let formatted = !script
            && index
                .checked_sub(1)
                .and_then(|previous| tokens.get(previous))
                .is_some_and(|prefix| is_formatted_prefix(source, prefix, token));
        let mut line = token.line;
        // How deep in replacement fields the scan is; always 0 outside an f-string.
        let mut fields = 0_usize;
        let mut characters = text.chars().skip(1).peekable();
        while let Some(character) = characters.next() {
            match character {
                // An escaped line break continues the literal; CRLF is one break.
                '\\' => match characters.next() {
                    Some('\n') => line += 1,
                    Some('\r') => {
                        if characters.peek() == Some(&'\n') {
                            characters.next();
                        }
                        line += 1;
                    }
                    _ => {}
                },
                '{' if formatted => {
                    if fields == 0 && characters.peek() == Some(&'{') {
                        characters.next();
                    } else {
                        fields += 1;
                    }
                }
                '}' if formatted && fields > 0 => fields -= 1,
                '\n' if fields > 0 => line += 1,
                '\n' => {
                    return Some(format!(
                        "line {line}: a {quote}-quoted string literal runs past the end of its line"
                    ));
                }
                _ => {}
            }
        }
    }
    None
}

/// Whether `prefix`, the token right before a Python string, is a string prefix that makes it
/// an f-string or t-string (`f`, `rf`, `Fr`, `t`, …), written flush against the quote.
fn is_formatted_prefix(source: &str, prefix: &Token, string: &Token) -> bool {
    if prefix.kind != TokenKind::Identifier || prefix.end != string.start {
        return false;
    }
    let text = prefix.text(source);
    text.len() <= 2
        && text.chars().all(|letter| "rRbBuUfFtT".contains(letter))
        && text.chars().any(|letter| "fFtT".contains(letter))
}

/// Whether the file holds JSX: a `</` or `/>` written as code. The tokenizer reads JSX text as
/// code, so the statement checks would judge prose; they are skipped for such a file.
fn looks_like_jsx(source: &str, tokens: &[Token]) -> bool {
    tokens.windows(2).any(|pair| {
        pair[0].kind == TokenKind::Punctuation
            && pair[1].kind == TokenKind::Punctuation
            && pair[0].end == pair[1].start
            && matches!(
                (pair[0].text(source), pair[1].text(source)),
                ("<", "/") | ("/", ">")
            )
    })
}

/// Operators that always take a right operand. The tokenizer emits one punctuation character
/// per token, so an operator is the run of adjacent operator characters. Runs that can end an
/// expression or a type are absent on purpose: `x++`, TypeScript's `x!` and `a?`, generic
/// brackets `Map<K, V<T>>`, spread `...`, `:` in labels and cases, and `/`, which may be a
/// regular expression the tokenizer could not tell apart from a division.
const OPERAND_OPERATORS: [&str; 33] = [
    "=", "+=", "-=", "*=", "%=", "**=", "&=", "|=", "^=", "&&=", "||=", "??=", "<<=", ">>=",
    ">>>=", "==", "===", "!=", "!==", "<=", ">=", "+", "-", "*", "%", "**", "&", "|", "^", "&&",
    "||", "??", "=>",
];

/// Reserved words that begin a statement and never an expression, so no operand starts with
/// one. `import`, `function`, `class`, `new`, `let`, `yield` and `await` can begin an
/// expression and are absent.
const STATEMENT_KEYWORDS: [&str; 22] = [
    "break", "case", "catch", "const", "continue", "debugger", "default", "do", "else", "enum",
    "export", "extends", "finally", "for", "if", "return", "switch", "throw", "try", "var",
    "while", "with",
];

fn is_operator_character(text: &str) -> bool {
    matches!(
        text,
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "="
            | "!"
            | "<"
            | ">"
            | "&"
            | "|"
            | "^"
            | "~"
            | "?"
            | ":"
            | "."
    )
}

/// An operator that needs a right operand followed by something no operand starts with: a
/// closer, `;`, `,`, a statement keyword, or the end of the file — `a +` left before `return`.
fn dangling_operator(source: &str, tokens: &[Token]) -> Option<String> {
    let code = tokens
        .iter()
        .filter(|token| !token.is_trivia())
        .collect::<Vec<_>>();
    let mut index = 0;
    while index < code.len() {
        let start = index;
        while index < code.len()
            && code[index].kind == TokenKind::Punctuation
            && is_operator_character(code[index].text(source))
            && (index == start || code[index - 1].end == code[index].start)
        {
            index += 1;
        }
        if index == start {
            index += 1;
            continue;
        }
        let run = source.get(code[start].start..code[index - 1].end)?;
        if !OPERAND_OPERATORS.contains(&run) {
            continue;
        }
        let follower = code
            .get(index)
            .map(|token| (token.kind, token.text(source)));
        let dangling = match follower {
            None => true,
            Some((TokenKind::Punctuation, text)) => matches!(text, ")" | "]" | "}" | ";" | ","),
            Some((TokenKind::Identifier, text)) => STATEMENT_KEYWORDS.contains(&text),
            Some(_) => false,
        };
        if dangling {
            let found = follower.map_or_else(
                || "the end of the file".to_owned(),
                |(_, text)| format!("'{text}'"),
            );
            return Some(format!(
                "line {}: '{run}' has no right operand; it is followed by {found}",
                code[start].line
            ));
        }
    }
    None
}

fn closer(open: &str) -> &'static str {
    match open {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        _ => "",
    }
}

// ---------------------------------------------------------------------------------------------
// Python block structure
// ---------------------------------------------------------------------------------------------

/// One logical Python line: physical lines joined by brackets, backslashes or literals.
struct LogicalLine {
    /// 1-based line of its first token.
    line: u32,
    /// Indentation of its first physical line, tabs to the next multiple of eight.
    indent: usize,
    /// The same indentation with every tab counted as one column. Python compares both, and
    /// lines whose order differs between the two mix tabs and spaces inconsistently.
    alternate: usize,
    /// Its last code token is a `:` outside every bracket.
    opens_block: bool,
    /// It holds a `:` outside every bracket somewhere.
    has_colon: bool,
    /// The first and second code tokens, for statement-shape checks.
    head: Option<(usize, Option<usize>)>,
    /// Its last code token, which ends the statement.
    last: Option<usize>,
}

/// The indentation and statement-shape error of a lexically sound Python file, if any.
///
/// Comment-only and blank rows are ignored wherever they sit, and a row that continues a
/// bracket, a backslash or a multi-line string is part of the line it continues — exactly the
/// rows Python's own tokenizer does not treat as indentation. Indentation is compared the way
/// that tokenizer compares it: with tabs to the next multiple of eight and with tabs as one
/// column, and a line the two comparisons order differently is a `TabError`.
fn python_structure(source: &str, tokens: &[Token]) -> Option<String> {
    let lines = logical_lines(source, tokens);
    let mut levels = vec![(0_usize, 0_usize)];
    let mut opener: Option<u32> = None;
    for line in &lines {
        let (current, current_alternate) = levels.last().copied().unwrap_or((0, 0));
        let inconsistent = format!(
            "line {}: inconsistent use of tabs and spaces in indentation",
            line.line
        );
        if let Some(open_line) = opener {
            if line.indent <= current {
                return Some(format!(
                    "line {}: expected an indented block after line {open_line}",
                    line.line
                ));
            }
            if line.alternate <= current_alternate {
                return Some(inconsistent);
            }
            levels.push((line.indent, line.alternate));
        } else if line.indent > current {
            return Some(format!("line {}: unexpected indent", line.line));
        } else if line.indent < current {
            while levels.last().is_some_and(|(level, _)| *level > line.indent) {
                levels.pop();
            }
            match levels.last() {
                Some((level, alternate)) if *level == line.indent => {
                    if *alternate != line.alternate {
                        return Some(inconsistent);
                    }
                }
                _ => {
                    return Some(format!(
                        "line {}: unindent does not match any outer indentation level",
                        line.line
                    ));
                }
            }
        } else if line.alternate != current_alternate {
            return Some(inconsistent);
        }
        if let Some(message) = import_shape(source, tokens, line)
            .or_else(|| header_without_colon(source, tokens, line))
            .or_else(|| trailing_operator(source, tokens, line))
        {
            return Some(message);
        }
        opener = line.opens_block.then_some(line.line);
    }
    opener.map(|open_line| format!("expected an indented block after line {open_line}"))
}

/// Keywords that begin a compound statement, whose header must hold a `:`. `match` and `case`
/// are soft keywords that also name variables, so they are not judged.
const COMPOUND_KEYWORDS: [&str; 11] = [
    "class", "def", "elif", "else", "except", "finally", "for", "if", "try", "while", "with",
];

/// `if x > 1` with its `:` gone. A one-line body (`if a: return b`) still holds the `:`.
fn header_without_colon(source: &str, tokens: &[Token], line: &LogicalLine) -> Option<String> {
    let (head, second) = line.head?;
    let keyword = tokens[head].text(source);
    if tokens[head].kind != TokenKind::Identifier || line.has_colon {
        return None;
    }
    let compound = COMPOUND_KEYWORDS.contains(&keyword)
        || (keyword == "async"
            && second
                .is_some_and(|index| matches!(tokens[index].text(source), "def" | "for" | "with")));
    compound.then(|| {
        format!(
            "line {}: the '{keyword}' block header has no ':'",
            line.line
        )
    })
}

/// A statement that ends on an operator, outside every bracket and with no backslash: the
/// operand is missing. `from m import *` is the one statement that ends on one.
fn trailing_operator(source: &str, tokens: &[Token], line: &LogicalLine) -> Option<String> {
    let last = line.last?;
    let token = &tokens[last];
    let text = token.text(source);
    let operator = match token.kind {
        TokenKind::Punctuation => matches!(
            text,
            "+" | "-" | "*" | "/" | "%" | "@" | "&" | "|" | "^" | "~" | "<" | ">" | "=" | "!"
        ),
        TokenKind::Identifier => matches!(text, "and" | "or" | "not" | "in" | "is"),
        _ => false,
    };
    if !operator {
        return None;
    }
    let star_import = text == "*"
        && tokens[..last]
            .iter()
            .rev()
            .find(|token| !token.is_trivia())
            .is_some_and(|previous| previous.text(source) == "import");
    (!star_import).then(|| {
        format!(
            "line {}: the statement ends with '{text}', which needs an operand after it",
            token.line
        )
    })
}

fn logical_lines(source: &str, tokens: &[Token]) -> Vec<LogicalLine> {
    let mut lines = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let row_start = tokens[index].start;
        let mut grouping = 0_u32;
        let mut first = None;
        let mut second = None;
        let mut last = None;
        let mut has_colon = false;
        let mut continued = false;
        let mut cursor = index;
        while let Some(token) = tokens.get(cursor) {
            cursor += 1;
            match token.kind {
                TokenKind::Newline if grouping == 0 && !continued => break,
                TokenKind::Whitespace
                | TokenKind::Indent
                | TokenKind::Newline
                | TokenKind::LineComment => {
                    continued = continued && token.kind != TokenKind::Newline;
                }
                _ => {
                    let at = cursor - 1;
                    let text = token.text(source);
                    if token.kind == TokenKind::Punctuation && text == "\\" {
                        continued = true;
                        continue;
                    }
                    continued = false;
                    if token.kind == TokenKind::Punctuation {
                        match text {
                            "(" | "[" | "{" => grouping += 1,
                            ")" | "]" | "}" => grouping = grouping.saturating_sub(1),
                            ":" if grouping == 0 => has_colon = true,
                            _ => {}
                        }
                    }
                    if first.is_none() {
                        first = Some(at);
                    } else if second.is_none() {
                        second = Some(at);
                    }
                    last = Some((at, grouping));
                }
            }
        }
        if let Some(head) = first {
            let opens_block = last.is_some_and(|(at, depth)| {
                depth == 0
                    && tokens[at].kind == TokenKind::Punctuation
                    && tokens[at].text(source) == ":"
            });
            let prefix = &source[row_start..tokens[head].start];
            lines.push(LogicalLine {
                line: tokens[head].line,
                indent: python_indent(prefix, 8),
                alternate: python_indent(prefix, 1),
                opens_block,
                has_colon,
                head: Some((head, second)),
                last: last.map(|(at, _)| at),
            });
        }
        index = cursor;
    }
    lines
}

/// Python's indentation width: a tab advances to the next multiple of `tab` (eight, or one
/// for the tokenizer's consistency comparison).
fn python_indent(prefix: &str, tab: usize) -> usize {
    let mut column = 0;
    for character in prefix.chars() {
        match character {
            ' ' => column += 1,
            '\t' => column = (column / tab + 1) * tab,
            '\u{c}' => column = 0,
            _ => break,
        }
    }
    column
}

/// `import { x } from './a'` and other import statements no Python accepts.
fn import_shape(source: &str, tokens: &[Token], line: &LogicalLine) -> Option<String> {
    let (head, second) = line.head?;
    let keyword = tokens[head].text(source);
    if tokens[head].kind != TokenKind::Identifier || !matches!(keyword, "import" | "from") {
        return None;
    }
    let Some(next) = second.map(|index| &tokens[index]) else {
        return Some(format!("line {}: '{keyword}' names no module", line.line));
    };
    let fits = match keyword {
        "import" => next.kind == TokenKind::Identifier,
        _ => next.kind == TokenKind::Identifier || next.text(source) == ".",
    };
    (!fits).then(|| {
        format!(
            "line {}: '{keyword}' is followed by '{}', which is not a module name",
            line.line,
            next.text(source)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{CheckKind, Syntax, check, check_kind, examine, regression};

    fn refused(path: &str, source: &str) -> Option<String> {
        match check(path, source) {
            Syntax::Refused(value) => Some(
                value
                    .get("reason")
                    .and_then(|reason| reason.as_str())
                    .unwrap_or_default()
                    .to_owned(),
            ),
            Syntax::Proven => None,
            Syntax::Unchecked => Some("unchecked".to_owned()),
        }
    }

    /// Valid Python that a naive indentation check gets wrong.
    const VALID: &str = concat!(
        r#"#!/usr/bin/env python3
"""Module docstring.

  Indented text inside a docstring
not indented
"""
import os
from typing import (
    Any,
    Dict,
)
from . import sibling

CONSTANT = {
    "a": 1,
        "b": 2,
}

x = 1 + \
        2

@decorator
@other(
    arg=1,
)
class Foo(Base):
    """Doc."""

    attr: int = 0

    def method(self, a,
               b) -> Dict[str, Any]:
        if a: return b
        for i in range(3):
            # comment at its own indentation
# comment at column zero
                # comment deeper still
            if i:
                continue
            else:
                pass
        try:
            pass
        except Exception as e:  # trailing comment:
            raise
        finally:
            pass
        while False: pass
        with open("x") as f, \
             open("y") as g:
            pass
        s = """multi
line: with a colon
"""
        t = f"{a:>{b}}"
        d = {k: v for k, v in []}
        l = lambda: 0
        y = x[1:2]
        return [
            i
            for i in range(10)
        ]

    async def other(self):
        match self.attr:
            case 1:
                pass
            case _:
                pass

def tabs():
"#,
        "\treturn 1\n",
        r#"
if __name__ == "__main__":
    Foo()
"#
    );

    #[test]
    fn valid_python_passes_the_structure_check() {
        assert_eq!(refused("pkg/mod.py", VALID), None);
        assert_eq!(refused("pkg/mod.py", ""), None);
        assert_eq!(refused("pkg/mod.py", "# only a comment\n"), None);
        assert_eq!(refused("pkg/mod.py", "x = 1"), None, "no trailing newline");
        assert_eq!(
            refused("pkg/mod.py", "class A:\r\n    pass\r\n"),
            None,
            "CRLF line endings"
        );
    }

    #[test]
    fn a_deleted_def_line_leaves_an_unexpected_indent() {
        // The audit's delete_closure output: only `def users(x):` was removed.
        let broken = "import os\n\n    return x\n\ndef other():\n    pass\n";
        let reason = refused("app.py", broken).expect("refused");
        assert!(reason.contains("line 3: unexpected indent"), "{reason}");
    }

    #[test]
    fn an_opener_without_a_body_is_refused() {
        let reason = refused("app.py", "def one():\n\ndef two():\n    pass\n").expect("refused");
        assert!(
            reason.contains("expected an indented block after line 1"),
            "{reason}"
        );
        let reason = refused("app.py", "class A:\n    def m(self):\n").expect("refused");
        assert!(
            reason.contains("expected an indented block after line 2"),
            "{reason}"
        );
    }

    #[test]
    fn a_dedent_onto_no_enclosing_level_is_refused() {
        let broken = "def one():\n        x = 1\n    return x\n";
        let reason = refused("app.py", broken).expect("refused");
        assert!(
            reason.contains("line 3: unindent does not match"),
            "{reason}"
        );
    }

    #[test]
    fn a_javascript_import_in_python_is_refused() {
        // move_symbol wrote this into a Python file.
        let broken = "import { resolveTarget } from './toplevel.py';\n";
        let reason = refused("caller.py", broken).expect("refused");
        assert!(reason.contains("'import' is followed by '{'"), "{reason}");
        assert_eq!(refused("caller.py", "from .core import (a, b)\n"), None);
    }

    #[test]
    fn brackets_and_literals_are_still_checked() {
        let reason = refused("a.ts", "function f() {\n").expect("refused");
        assert!(reason.contains("unclosed delimiter"), "{reason}");
        let reason = refused("a.go", "func f() { s := \"x }\n").expect("refused");
        assert!(reason.contains("line 1"), "{reason}");
    }

    #[test]
    fn rust_is_parsed_and_its_error_names_the_line() {
        assert_eq!(refused("src/lib.rs", "pub fn one() -> u32 { 1 }\n"), None);
        let reason = refused("src/lib.rs", "pub fn one() -> u32 {\n    1 +\n}\n").expect("refused");
        assert!(
            reason.starts_with("src/lib.rs: the edit does not parse: line"),
            "{reason}"
        );
    }

    #[test]
    fn the_check_kind_follows_the_extension() {
        assert_eq!(check_kind("src/lib.rs"), CheckKind::Parsed);
        assert_eq!(check_kind("src/LIB.RS"), CheckKind::Parsed);
        assert_eq!(check_kind("app.py"), CheckKind::Lexical);
        assert_eq!(check_kind("a.ts"), CheckKind::Lexical);
        assert_eq!(check_kind("Main.kt"), CheckKind::None);
        assert_eq!(check_kind("Makefile"), CheckKind::None);
        assert!(matches!(check("Main.kt", "fun f( {"), Syntax::Unchecked));
    }

    #[test]
    fn a_regression_is_a_file_that_parsed_before_and_not_after() {
        let before = "import os\n\ndef users(x):\n    return x\n";
        let after = "import os\n\n    return x\n";
        let answer = regression("app.py", before, after).expect("regression");
        assert_eq!(
            answer.get("status").and_then(|status| status.as_str()),
            Some("INVALID_PLAN")
        );
        assert_eq!(
            answer.get("path").and_then(|path| path.as_str()),
            Some("app.py")
        );
        assert!(
            answer
                .get("message")
                .and_then(|message| message.as_str())
                .is_some_and(|message| message.contains("unexpected indent"))
        );
        assert!(regression("app.py", before, before).is_none(), "no change");
        assert!(
            regression("app.py", after, after).is_none(),
            "already broken"
        );
        assert!(
            regression("Main.kt", "fun f() {}", "fun f( {").is_none(),
            "unchecked"
        );
        assert!(regression("src/lib.rs", "fn f() {}\n", "fn f( {}\n").is_some());
    }

    /// Valid JavaScript and TypeScript that a naive operator check gets wrong.
    const VALID_SCRIPT: &str = r"#!/usr/bin/env node
import * as ns from './ns.js';
import fs = require('fs');
export * from './all.js';
export { a as default } from './a.js';
type Pair = Map<string, Array<number>>;
type Union =
  | 'a'
  | 'b';
type Mapped<T> = { -readonly [K in keyof T]-?: T[K] };
type Fn = (a?: number) => void;
type Check<T> = T extends string ? 'yes' : 'no';
let list: Array<number>= [];
let tuple = <const>['x'];
const frozen = ['y'] as const;
function* gen() { yield* other(); }
function f(a, b = 1, ...rest) {
  let i = 0;
  i++;
  i--;
  const x = a!;
  const y = a?.b ?? b;
  const z = { ...rest, default: 1, if: 2 };
  const re = /=+$/g.test(String(a));
  const t = `${a + b} and ${`nested ${b}`}`;
  label: for (;;) { break label; }
  switch (a) { case 1: default: }
  x ||= y;
  y ??= z;
  const g = () => ({});
  const h = (p) => p + 1;
  const s = 'line one \
line two';
  return obj?.default ?? obj.return;
}
class C { #p = 1; get p() { return this.#p; } static default = 2; }
export default function () {}
";

    #[test]
    fn valid_scripts_pass_the_statement_checks() {
        assert_eq!(refused("web/valid.ts", VALID_SCRIPT), None);
        assert_eq!(refused("web/valid.mjs", "export const a = 1;\n"), None);
    }

    #[test]
    fn an_operator_with_no_operand_is_refused_in_a_script() {
        for (source, run) in [
            ("function f(b) {\n  const a = b +\n  return a\n}\n", "'+'"),
            ("let x = ;\n", "'='"),
            ("f(a ===);\n", "'==='"),
            ("const g = () => ;\n", "'=>'"),
            ("const v = a &&\n", "'&&'"),
        ] {
            let reason = refused("web/broken.js", source).expect("refused");
            assert!(reason.contains(run), "{source:?}: {reason}");
        }
    }

    #[test]
    fn a_raw_line_break_in_a_quoted_script_string_is_refused() {
        let reason = refused("web/s.ts", "const s = 'one\ntwo';\n").expect("refused");
        assert!(reason.contains("line 1"), "{reason}");
        assert!(reason.contains("runs past the end of its line"), "{reason}");
        assert_eq!(refused("web/s.ts", "const s = 'one\\\r\ntwo';\n"), None);
        assert_eq!(
            refused("web/t.ts", "const t = `one\ntwo`;\n"),
            None,
            "templates span lines"
        );
        let reason = refused("web/t.ts", "const t = `one;\n").expect("refused");
        assert!(reason.contains("unterminated"), "{reason}");
    }

    #[test]
    fn jsx_text_is_not_judged_as_code() {
        let source = "export const el = <p>Use + or -, then return</p>;\n";
        assert_eq!(refused("web/el.jsx", source), None);
        assert_eq!(refused("web/el.js", source), None, "JSX inside a .js file");
    }

    #[test]
    fn python_statement_shape_is_checked() {
        let reason = refused("app.py", "x = 1 +\ny = 2\n").expect("refused");
        assert!(
            reason.contains("line 1: the statement ends with '+'"),
            "{reason}"
        );
        let reason = refused("app.py", "x = a and\ny = 1\n").expect("refused");
        assert!(reason.contains("ends with 'and'"), "{reason}");
        let reason = refused("app.py", "while x\n    pass\n").expect("refused");
        assert!(
            reason.contains("the 'while' block header has no ':'"),
            "{reason}"
        );
        let reason = refused("app.py", "def f():\n    if x:\n\tpass\n").expect("refused");
        assert!(
            reason.contains("line 3: inconsistent use of tabs"),
            "{reason}"
        );
        let reason = refused("app.py", "s = 'one\ntwo'\n").expect("refused");
        assert!(reason.contains("runs past the end of its line"), "{reason}");
        assert_eq!(refused("app.py", "from os import *\n"), None);
        assert_eq!(refused("app.py", "x = ...\nif a: b = 1\n"), None);
        assert_eq!(refused("app.py", "s = '''one\ntwo'''\n"), None);
        assert_eq!(refused("app.py", "def f():\n\tif x:\n\t\tpass\n"), None);
    }

    #[test]
    fn json_is_parsed_and_json_with_comments_falls_back_to_the_jsonc_parse() {
        assert_eq!(check_kind("package.json"), CheckKind::Parsed);
        assert_eq!(refused("package.json", "{\"a\": [1, 2]}\n"), None);
        assert_eq!(refused("package.json", "\u{feff}{\"a\": 1}\n"), None, "BOM");
        let reason = refused("package.json", "{\"a\": [1, 2}\n").expect("refused");
        assert!(
            reason.starts_with("package.json: the edit does not parse"),
            "{reason}"
        );
        assert_eq!(
            refused("package.json", "{\"a\": 1 \"b\": 2}\n").as_deref(),
            Some("unchecked"),
            "without a before, a file only the lexical check passes is not proven"
        );
        let jsonc = "{\n  // comment\n  \"a\": 1,\n}\n";
        // A plain .json file with comments: not strict JSON, so the JSONC parse judges it.
        assert!(matches!(check("cfg/app.json", jsonc), Syntax::Unchecked));
        let examined = examine("cfg/app.json", Some(jsonc), jsonc);
        assert_eq!(examined.gate, CheckKind::Parsed);
        assert!(
            examined
                .reason
                .is_some_and(|reason| reason.contains("JSON-with-comments"))
        );
        let broken = examine("cfg/app.json", Some(jsonc), "{\n  \"a\": [1,\n}\n");
        assert_eq!(broken.gate, CheckKind::Parsed);
        assert!(broken.regression.is_some());
        // JSON5 in a .json file passes no JSON parse; only the lexical check is left.
        let unquoted = "{\n  a: 1,\n}\n";
        let lexical = examine("cfg/app.json", Some(unquoted), "{\n  a: 2,\n}\n");
        assert_eq!(lexical.gate, CheckKind::Lexical);
        assert!(
            lexical
                .reason
                .is_some_and(|reason| reason.contains("lexical check"))
        );
        let lost_comma = examine(
            "a.json",
            Some("{\"a\": 1, \"b\": 2}"),
            "{\"a\": 1 \"b\": 2}",
        );
        assert_eq!(lost_comma.gate, CheckKind::Parsed);
        assert!(
            lost_comma.regression.is_some(),
            "judged by the check that held"
        );
    }

    #[test]
    fn examine_names_the_gate_that_ran() {
        let parsed = examine("src/lib.rs", Some("fn f() {}\n"), "fn g() {}\n");
        assert_eq!(parsed.gate, CheckKind::Parsed);
        assert!(parsed.regression.is_none() && parsed.reason.is_none());
        let already = examine("src/lib.rs", Some("fn f( {}\n"), "fn g( {}\n");
        assert_eq!(already.gate, CheckKind::None);
        assert!(
            already
                .reason
                .is_some_and(|reason| reason.contains("before this plan"))
        );
        let created = examine("cfg/new.json", None, "{\"a\": 1}");
        assert_eq!(created.gate, CheckKind::Parsed);
        let broken = examine("cfg/new.json", None, "{\"a\": ");
        assert!(broken.regression.is_some());
        let none = examine("notes.toml", Some("a = 1"), "a = 2");
        assert_eq!(none.gate, CheckKind::None);
        assert_eq!(CheckKind::Lexical.label(), "LEXICAL");
    }

    #[test]
    fn files_read_as_json_with_comments_take_comments() {
        let strict = "{\n  \"a\": 1\n}\n";
        let commented = "{\n  // a note\n  \"a\": 1, /* inline */\n}\n";
        for path in [
            "cfg/settings.jsonc",
            "tsconfig.json",
            "packages/web/tsconfig.build.json",
            "jsconfig.json",
            ".vscode/settings.json",
            ".devcontainer/devcontainer.json",
        ] {
            assert_eq!(check_kind(path), CheckKind::Parsed, "{path}");
            let examined = examine(path, Some(strict), commented);
            assert_eq!(examined.gate, CheckKind::Parsed, "{path}");
            assert!(examined.regression.is_none(), "{path}");
            assert!(examined.reason.is_none(), "{path}: the strongest check ran");
            let broken = examine(path, Some(strict), "{\n  \"a\": 1\n  \"b\": 2\n}\n");
            assert!(
                broken.regression.is_some(),
                "{path}: a lost comma still breaks it"
            );
        }
        assert!(
            examine("cfg/app.json", Some(strict), commented)
                .regression
                .is_some(),
            "a comment in a strict JSON file is a break"
        );
        let unterminated = examine(
            "tsconfig.json",
            Some(strict),
            "{\n  /* open\n  \"a\": 1\n}\n",
        );
        assert!(unterminated.regression.is_some());
        assert_eq!(
            refused("tsconfig.json", "{\"a\": \"// not a comment\"}"),
            None
        );
    }

    #[test]
    fn a_created_json_file_must_parse_as_some_json() {
        let missing_comma = examine("web/package.json", None, "{\"name\": \"x\" \"v\": \"1\"}\n");
        assert_eq!(missing_comma.gate, CheckKind::Parsed);
        assert!(missing_comma.regression.is_some());
        let commented = examine("web/new.json", None, "{\n  // note\n  \"a\": 1\n}\n");
        assert_eq!(commented.gate, CheckKind::Parsed);
        assert!(commented.regression.is_none());
        assert!(
            commented
                .reason
                .is_some_and(|reason| reason.contains("strict JSON"))
        );
    }

    #[test]
    fn a_python_f_string_field_may_span_lines() {
        assert_eq!(
            refused("pkg/f.py", "value = 1\ngreeting = f\"{\n    value\n}\"\n"),
            None
        );
        assert_eq!(
            refused("pkg/f.py", "x = rf'{\n  a\n}' + Fr\"{{\" + t'{b\n}'\n"),
            None
        );
        let reason = refused("pkg/f.py", "s = f\"one\ntwo {x}\"\n").expect("refused");
        assert!(reason.contains("runs past the end of its line"), "{reason}");
        let reason = refused("pkg/f.py", "s = f\"{{\n}}\"\n").expect("refused");
        assert!(
            reason.contains("runs past the end of its line"),
            "an escaped brace opens no field: {reason}"
        );
        let reason = refused("pkg/f.py", "s = b\"{\n}\"\n").expect("refused");
        assert!(reason.contains("runs past the end of its line"), "{reason}");
    }
}
