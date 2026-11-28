//! Import statements of the token-read languages: JavaScript and TypeScript, Go, Java, C#, C
//! and C++, and Kotlin (read from the line, because parse 0.3.5 does not tokenize it).
//!
//! Every reader is strict. A statement in a shape the reader does not know is skipped with a
//! reason (JS, Go) or is not an import at all (a C# `using (...)` statement, a C++ `using` inside
//! braces). Every loop runs on the caller's [`Fuel`].

use super::organize_imports::{Binding, Fuel, Import, Unnamed, is_code};
use super::text_scan::trivia_spans;
use weavatrix_parse::{Token, TokenKind};

const STAR: &str = "a star import has no single name an occurrence count can prove";
const HEADER: &str = "a header can be required for macros or types that do not name the file, \
     so it was not removed";
const STATIC_USING: &str = "a static using brings members into scope without the type name \
     appearing, so it was not removed";
const NAMESPACE: &str = "a using-directive names a namespace, so it was not removed";
const GLOBAL_USING: &str = "a global using applies to every file of the project, whose uses are \
     not counted here";
const HEADER_USING: &str = "a using-declaration in a header is visible to every file that \
     includes it, whose uses are not counted here";
const JS_UNNAMED: &str = "a default or namespace import can be used by a transform rather than \
     by name (React under JSX), so its occurrences prove nothing";
const JS_UNREAD: &str = "the import statement is not in a shape this reader understands, so it \
     was left in place";
pub(super) const GO_SIDE: &str = "a blank or dot import is used for its side effects, so it was \
     not removed";
const GO_PACKAGE: &str = "the package name can differ from the last segment of this path, and \
     the package is not in this repository to read its name from, so its occurrences prove \
     nothing";
const GO_UNREAD: &str = "the import declaration is not in a shape this reader understands, so it \
     was left in place";
const USING_ENUM: &str = "a using-enum declaration brings the enumerators into scope without \
     the enum's name appearing, so it was not removed";
const CPP_OPERATOR: &str = "a using-declaration of an operator is used by operator syntax, not \
     by name, so it was not removed";
const KOTLIN_OPERATOR: &str = "an operator-convention function (a `by` delegate's getValue or \
     setValue, invoke, get, plus, componentN, ...) is used by syntax rather than by name, so it \
     was not removed";

/// Holds that are reported whether or not the name occurs: they never bind a usable name.
pub(super) fn always_reported(reason: &str) -> bool {
    reason == GO_SIDE
}

fn code_tokens(tokens: &[Token]) -> Vec<&Token> {
    tokens.iter().filter(|token| is_code(token)).collect()
}

fn text_at<'a>(source: &'a str, code: &[&Token], index: usize) -> Option<&'a str> {
    code.get(index).map(|token| token.text(source))
}

// ---------------------------------------------------------------------------------------------
// JavaScript and TypeScript
// ---------------------------------------------------------------------------------------------

/// Every static `import` declaration. `import(...)`, `import.meta` and `x.import` are not.
pub(super) fn script_imports(source: &str, tokens: &[Token], fuel: &mut Fuel) -> Vec<Import> {
    let code = code_tokens(tokens);
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() && fuel.step() {
        let token = code[at];
        let previous = at
            .checked_sub(1)
            .and_then(|index| text_at(source, &code, index));
        if token.kind != TokenKind::Identifier
            || token.text(source) != "import"
            || matches!(previous, Some("." | "?."))
            || matches!(text_at(source, &code, at + 1), Some("(" | "."))
        {
            at += 1;
            continue;
        }
        let mut statement = Import::at(token.start, token.end);
        let mut cursor = at + 1;
        if script_clause(source, &code, &mut cursor, &mut statement, fuel).is_ok() {
            at = cursor.max(at + 1);
        } else {
            statement.named.clear();
            statement.unnamed.clear();
            statement.braces = None;
            statement.skip = Some(JS_UNREAD.to_owned());
            at += 1;
        }
        found.push(statement);
    }
    found
}

/// `[type] (String | default [, {..} | , * as ns] | {..} | * as ns from String) [with {..}] [;]`.
fn script_clause(
    source: &str,
    code: &[&Token],
    at: &mut usize,
    statement: &mut Import,
    fuel: &mut Fuel,
) -> Result<(), ()> {
    if text_at(source, code, *at) == Some("type")
        && !matches!(text_at(source, code, *at + 1), Some("from" | ",") | None)
    {
        *at += 1;
    }
    let first = code.get(*at).ok_or(())?;
    if first.kind == TokenKind::String {
        statement.end = first.end;
        *at += 1;
        return script_tail(source, code, at, statement, fuel);
    }
    if first.kind == TokenKind::Identifier {
        let name = first.text(source).to_owned();
        statement.unnamed.push(Unnamed {
            binding: name.clone(),
            name: Some(name),
            reason: JS_UNNAMED,
        });
        *at += 1;
        if text_at(source, code, *at) != Some(",") {
            return script_from(source, code, at, statement, fuel);
        }
        *at += 1;
    }
    match text_at(source, code, *at) {
        Some("*") => {
            let alias = code
                .get(*at + 2)
                .filter(|token| token.kind == TokenKind::Identifier)
                .filter(|_| text_at(source, code, *at + 1) == Some("as"))
                .ok_or(())?;
            let name = alias.text(source).to_owned();
            statement.unnamed.push(Unnamed {
                binding: name.clone(),
                name: Some(name),
                reason: JS_UNNAMED,
            });
            *at += 3;
        }
        Some("{") => {
            let open = code[*at].start;
            *at += 1;
            script_group(source, code, at, statement, fuel)?;
            let close = code.get(*at - 1).ok_or(())?.end;
            statement.braces = Some((open, close));
        }
        _ => return Err(()),
    }
    script_from(source, code, at, statement, fuel)
}

fn script_from(
    source: &str,
    code: &[&Token],
    at: &mut usize,
    statement: &mut Import,
    fuel: &mut Fuel,
) -> Result<(), ()> {
    if text_at(source, code, *at) != Some("from") {
        return Err(());
    }
    let specifier = code
        .get(*at + 1)
        .filter(|token| token.kind == TokenKind::String)
        .ok_or(())?;
    statement.end = specifier.end;
    *at += 2;
    script_tail(source, code, at, statement, fuel)
}

/// Import attributes on the specifier's line (`with { type: 'json' }`), then an optional `;`.
fn script_tail(
    source: &str,
    code: &[&Token],
    at: &mut usize,
    statement: &mut Import,
    fuel: &mut Fuel,
) -> Result<(), ()> {
    let line = code.get(*at - 1).map_or(0, |token| token.line);
    if matches!(text_at(source, code, *at), Some("with" | "assert"))
        && text_at(source, code, *at + 1) == Some("{")
        && code.get(*at).is_some_and(|token| token.line == line)
    {
        let mut depth = 0_usize;
        *at += 1;
        loop {
            if !fuel.step() {
                return Err(());
            }
            let token = code.get(*at).ok_or(())?;
            *at += 1;
            match token.text(source) {
                "{" => depth += 1,
                "}" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        statement.end = token.end;
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(semicolon) = code.get(*at).filter(|token| token.text(source) == ";") {
        statement.end = semicolon.end;
        *at += 1;
    }
    Ok(())
}

/// The members of `{ a, b as c, type D, "e-f" as g }`, the `{` already consumed.
fn script_group(
    source: &str,
    code: &[&Token],
    at: &mut usize,
    statement: &mut Import,
    fuel: &mut Fuel,
) -> Result<(), ()> {
    loop {
        if !fuel.step() {
            return Err(());
        }
        if text_at(source, code, *at) == Some("}") {
            *at += 1;
            return Ok(());
        }
        let binding = script_element(source, code, at)?;
        statement.named.push(binding);
        match text_at(source, code, *at) {
            Some(",") => *at += 1,
            Some("}") => {}
            _ => return Err(()),
        }
    }
}

fn script_element(source: &str, code: &[&Token], at: &mut usize) -> Result<Binding, ()> {
    let start = code.get(*at).ok_or(())?.start;
    let named = |token: &Token| matches!(token.kind, TokenKind::Identifier | TokenKind::String);
    if text_at(source, code, *at) == Some("type")
        && code.get(*at + 1).is_some_and(|token| named(token))
        && !matches!(text_at(source, code, *at + 1), Some("as"))
    {
        *at += 1;
    }
    let name = code.get(*at).filter(|token| named(token)).ok_or(())?;
    *at += 1;
    let local = if text_at(source, code, *at) == Some("as") {
        let alias = code
            .get(*at + 1)
            .filter(|token| token.kind == TokenKind::Identifier)
            .ok_or(())?;
        *at += 2;
        alias
    } else if name.kind == TokenKind::Identifier {
        name
    } else {
        return Err(());
    };
    Ok(Binding {
        local: local.text(source).to_owned(),
        start,
        end: local.end,
        hold: None,
    })
}

// ---------------------------------------------------------------------------------------------
// Go
// ---------------------------------------------------------------------------------------------

pub(super) fn go_imports(source: &str, tokens: &[Token], fuel: &mut Fuel) -> Vec<Import> {
    let code = code_tokens(tokens);
    let mut found = Vec::new();
    let mut at = 0_usize;
    while at < code.len() && fuel.step() {
        if code[at].text(source) != "import" {
            at += 1;
            continue;
        }
        let mut statement = Import::at(code[at].start, code[at].end);
        at += 1;
        if text_at(source, &code, at) == Some("(") {
            at += 1;
            go_group(source, &code, &mut at, &mut statement, fuel);
        } else if let Some((binding, next)) = go_spec(source, &code, at) {
            statement.end = binding.end;
            statement.named.push(binding);
            at = next;
        } else {
            statement.skip = Some(GO_UNREAD.to_owned());
        }
        found.push(statement);
    }
    found
}

/// The specs of `import ( ... )`, the `(` already consumed.
fn go_group(
    source: &str,
    code: &[&Token],
    at: &mut usize,
    statement: &mut Import,
    fuel: &mut Fuel,
) {
    while fuel.step() {
        match text_at(source, code, *at) {
            Some(")") => {
                statement.end = code[*at].end;
                *at += 1;
                return;
            }
            Some(";") => *at += 1,
            Some(_) => {
                let Some((binding, next)) = go_spec(source, code, *at) else {
                    break;
                };
                statement.named.push(binding);
                *at = next;
            }
            None => break,
        }
    }
    statement.named.clear();
    statement.skip = Some(GO_UNREAD.to_owned());
}

/// One `[alias | _ | .] "path"` spec: its binding and the index after it.
fn go_spec(source: &str, code: &[&Token], at: usize) -> Option<(Binding, usize)> {
    let first = code.get(at)?;
    let (alias, path_at) = if first.kind == TokenKind::String {
        (None, at)
    } else if first.kind == TokenKind::Identifier || first.text(source) == "." {
        (Some(first), at + 1)
    } else {
        return None;
    };
    let path = code
        .get(path_at)
        .filter(|token| token.kind == TokenKind::String)?;
    let (local, hold) = match alias.map(|token| token.text(source)) {
        Some(side @ ("_" | ".")) => (side.to_owned(), Some(GO_SIDE)),
        Some(name) => (name.to_owned(), None),
        None => {
            // A standard-library package is named after its last segment. Any other package
            // names itself in its package clause, which can differ: the usage pass reads it when
            // the package is in this repository, and otherwise this hold stands.
            let literal = path.text(source);
            let segment = go_segment(literal);
            let standard = !literal
                .trim_matches(|character| matches!(character, '"' | '`'))
                .split('/')
                .next()
                .unwrap_or_default()
                .contains('.');
            let plain = standard && is_go_identifier(&segment) && !is_version(&segment);
            (segment, (!plain).then_some(GO_PACKAGE))
        }
    };
    Some((
        Binding {
            local,
            start: first.start,
            end: path.end,
            hold,
        },
        path_at + 1,
    ))
}

fn go_segment(literal: &str) -> String {
    let inner = literal.trim_matches(|character| matches!(character, '"' | '`'));
    inner.rsplit('/').next().unwrap_or(inner).to_owned()
}

fn is_go_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_')
}

/// `v2`, `v10`: a major-version suffix, not the package name.
fn is_version(segment: &str) -> bool {
    segment
        .strip_prefix('v')
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|digit| digit.is_ascii_digit()))
}

// ---------------------------------------------------------------------------------------------
// Java, C#, C and C++
// ---------------------------------------------------------------------------------------------

pub(super) fn java_imports(source: &str, tokens: &[Token], fuel: &mut Fuel) -> Vec<Import> {
    let code = code_tokens(tokens);
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() && fuel.step() {
        if code[at].text(source) != "import" {
            at += 1;
            continue;
        }
        let start = code[at].start;
        at += 1;
        if text_at(source, &code, at) == Some("static") {
            at += 1;
        }
        let (last, star, end) = walk_import(source, &code, &mut at, fuel);
        if star {
            found.push(unnamed(start, end, "*", None, STAR));
        } else if let Some(name) = last {
            found.push(named(start, end, name.text(source), None));
        }
    }
    found
}

/// C# using-directives: `using A.B;`, `using static A.B;`, `using X = A.B;`, `global using ...`.
///
/// A `using (...)` statement or a `using var` declaration is not a directive and is not read.
pub(super) fn csharp_imports(source: &str, tokens: &[Token], fuel: &mut Fuel) -> Vec<Import> {
    let code = code_tokens(tokens);
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() && fuel.step() {
        if code[at].text(source) != "using" {
            at += 1;
            continue;
        }
        let global = at
            .checked_sub(1)
            .is_some_and(|index| code[index].text(source) == "global");
        let start = if global {
            code[at - 1].start
        } else {
            code[at].start
        };
        match csharp_directive(source, &code, at + 1, start, global, fuel) {
            Some((import, next)) => {
                found.push(import);
                at = next;
            }
            None => at += 1,
        }
    }
    found
}

fn csharp_directive(
    source: &str,
    code: &[&Token],
    mut at: usize,
    start: usize,
    global: bool,
    fuel: &mut Fuel,
) -> Option<(Import, usize)> {
    let is_static = text_at(source, code, at) == Some("static");
    if is_static {
        at += 1;
    }
    let first = code
        .get(at)
        .filter(|token| token.kind == TokenKind::Identifier)?;
    if matches!(first.text(source), "var" | "await") {
        return None;
    }
    let alias = (!is_static && text_at(source, code, at + 1) == Some("=")).then_some(first);
    if alias.is_some() {
        at += 2;
    }
    let target_start = code.get(at)?.start;
    let mut target_end = target_start;
    loop {
        if !fuel.step() {
            return None;
        }
        let token = code.get(at)?;
        let text = token.text(source);
        if text == ";" {
            break;
        }
        let part = token.kind == TokenKind::Identifier
            || matches!(text, "." | "::" | ":" | "<" | ">" | "," | "?" | "[" | "]");
        if !part {
            return None;
        }
        target_end = token.end;
        at += 1;
    }
    let end = code.get(at)?.end;
    let target = source.get(target_start..target_end)?;
    let import = match (alias, global, is_static) {
        (Some(alias), false, _) => named(start, end, alias.text(source), None),
        (Some(alias), true, _) => unnamed(
            start,
            end,
            alias.text(source),
            Some(alias.text(source)),
            GLOBAL_USING,
        ),
        (None, true, _) => unnamed(start, end, target, None, GLOBAL_USING),
        (None, false, true) => unnamed(start, end, target, None, STATIC_USING),
        (None, false, false) => unnamed(start, end, target, None, NAMESPACE),
    };
    Some((import, at + 1))
}

/// `#include` lines and file-scope `using` declarations. A `using` inside braces — a class
/// member's using-declaration, a function's alias — is not an import and is not read.
pub(super) fn cpp_imports(
    source: &str,
    tokens: &[Token],
    header: bool,
    fuel: &mut Fuel,
) -> Vec<Import> {
    let code = code_tokens(tokens);
    let mut found = Vec::new();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < code.len() && fuel.step() {
        match code[at].text(source) {
            "{" => depth += 1,
            "}" => depth = depth.saturating_sub(1),
            "#" if text_at(source, &code, at + 1) == Some("include") => {
                found.push(read_include(source, &code, &mut at, fuel));
                continue;
            }
            "using" if depth == 0 => {
                if let Some((import, next)) = cpp_using(source, &code, at, header, fuel) {
                    found.push(import);
                    at = next;
                    continue;
                }
            }
            _ => {}
        }
        at += 1;
    }
    found
}

fn cpp_using(
    source: &str,
    code: &[&Token],
    at: usize,
    header: bool,
    fuel: &mut Fuel,
) -> Option<(Import, usize)> {
    let start = code.get(at)?.start;
    let mut index = at + 1;
    let mut alias: Option<&Token> = None;
    let mut last: Option<&Token> = None;
    let mut operator = false;
    let namespace = text_at(source, code, index) == Some("namespace");
    let enumeration = text_at(source, code, index) == Some("enum");
    loop {
        if !fuel.step() {
            return None;
        }
        let token = code.get(index)?;
        let text = token.text(source);
        if text == ";" {
            break;
        }
        if matches!(text, "(" | "{" | "}") {
            return None;
        }
        if text == "=" && alias.is_none() {
            alias = last;
        } else if token.kind == TokenKind::Identifier {
            operator |= text == "operator";
            last = Some(token);
        }
        index += 1;
    }
    let end = code.get(index)?.end;
    let import = if namespace {
        unnamed(start, end, "namespace", None, NAMESPACE)
    } else if enumeration {
        let name = last.map_or("enum", |token| token.text(source));
        unnamed(start, end, name, None, USING_ENUM)
    } else {
        let name = alias.or(last)?;
        let hold = if operator && alias.is_none() {
            Some(CPP_OPERATOR)
        } else {
            header.then_some(HEADER_USING)
        };
        named(start, end, name.text(source), hold)
    };
    Some((import, index + 1))
}

fn read_include(source: &str, code: &[&Token], at: &mut usize, fuel: &mut Fuel) -> Import {
    let start = code[*at].start;
    let line = code[*at].line;
    *at += 2;
    let mut end = start;
    let mut depth = 0_i32;
    while *at < code.len() && fuel.step() {
        let token = code[*at];
        if depth == 0 && token.line != line {
            break;
        }
        let text = token.text(source);
        if text == "<" {
            depth += 1;
        } else if text == ">" && depth > 0 {
            depth -= 1;
        }
        end = token.end;
        *at += 1;
        if depth == 0 && code.get(*at).is_some_and(|next| next.line != line) {
            break;
        }
    }
    unnamed(start, end, "include", None, HEADER)
}

fn walk_import<'code>(
    source: &str,
    code: &[&'code Token],
    at: &mut usize,
    fuel: &mut Fuel,
) -> (Option<&'code Token>, bool, usize) {
    let mut last = None;
    let mut star = false;
    let mut end = code.get(*at).map_or(0, |token| token.start);
    while *at < code.len() && code[*at].text(source) != ";" && fuel.step() {
        if code[*at].text(source) == "*" {
            star = true;
        } else if code[*at].kind == TokenKind::Identifier {
            last = Some(code[*at]);
        }
        end = code[*at].end;
        *at += 1;
    }
    if let Some(token) = code.get(*at) {
        end = token.end;
        *at += 1;
    }
    (last, star, end)
}

// ---------------------------------------------------------------------------------------------
// Kotlin
// ---------------------------------------------------------------------------------------------

pub(super) fn kotlin_imports(source: &str, fuel: &mut Fuel) -> Vec<Import> {
    let trivia = trivia_spans(source, false);
    let mut found = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        if !fuel.step() {
            break;
        }
        let line_start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        if !trimmed.starts_with("import") {
            continue;
        }
        let import_at = line.len() - trimmed.len();
        let start = line_start + import_at;
        if in_span(&trivia, start) {
            continue;
        }
        let after = &line[import_at + "import".len()..];
        if !after.chars().next().is_some_and(char::is_whitespace) {
            continue;
        }
        let body = after
            .split("//")
            .next()
            .unwrap_or(after)
            .trim()
            .trim_end_matches(';')
            .trim();
        if body.is_empty() {
            continue;
        }
        let end =
            line_start + import_at + "import".len() + after.find(body).unwrap_or(0) + body.len();
        let end = source
            .get(end..)
            .and_then(|rest| rest.starts_with(';').then_some(end + 1))
            .unwrap_or(end);
        if body.ends_with(".*") {
            found.push(unnamed(start, end, "*", None, STAR));
            continue;
        }
        let (imported, alias) = body
            .split_once(" as ")
            .map_or((body, None), |(path, alias)| (path, Some(alias.trim())));
        let member = imported
            .trim()
            .rsplit('.')
            .next()
            .unwrap_or(imported)
            .trim();
        let local = alias.unwrap_or(member);
        if local.is_empty() {
            continue;
        }
        // An operator convention is called by syntax, under its own name even when aliased.
        let hold = kotlin_operator(member).then_some(KOTLIN_OPERATOR);
        found.push(named(start, end, local, hold));
    }
    found
}

/// Whether a Kotlin name is an operator convention, which `by`, `()`, `[]`, `in`, `for`,
/// destructuring, arithmetic and comparison operators call without naming it.
fn kotlin_operator(name: &str) -> bool {
    const OPERATORS: [&str; 29] = [
        "getValue",
        "setValue",
        "provideDelegate",
        "invoke",
        "get",
        "set",
        "contains",
        "iterator",
        "next",
        "hasNext",
        "plus",
        "minus",
        "times",
        "div",
        "rem",
        "mod",
        "rangeTo",
        "rangeUntil",
        "compareTo",
        "unaryPlus",
        "unaryMinus",
        "not",
        "inc",
        "dec",
        "plusAssign",
        "minusAssign",
        "timesAssign",
        "divAssign",
        "remAssign",
    ];
    OPERATORS.contains(&name)
        || name.strip_prefix("component").is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|digit| digit.is_ascii_digit())
        })
}

/// A one-binding statement whose binding is the whole statement.
fn named(start: usize, end: usize, local: &str, hold: Option<&'static str>) -> Import {
    let mut import = Import::at(start, end);
    import.named.push(Binding {
        local: local.to_owned(),
        start,
        end,
        hold,
    });
    import
}

fn unnamed(
    start: usize,
    end: usize,
    binding: &str,
    name: Option<&str>,
    reason: &'static str,
) -> Import {
    let mut import = Import::at(start, end);
    import.unnamed.push(Unnamed {
        binding: binding.to_owned(),
        name: name.map(str::to_owned),
        reason,
    });
    import
}

fn in_span(spans: &[(usize, usize)], index: usize) -> bool {
    spans.iter().any(|span| index >= span.0 && index < span.1)
}
