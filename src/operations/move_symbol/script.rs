//! Planning an ES-module JavaScript or TypeScript move.
//!
//! Only module top-level declarations move: a local `const run` inside another function is not a
//! sibling, so it is never imported. The moved code's siblings must already be exported (an
//! import of an unexported name is a `SyntaxError` at link time), and the moved declaration is
//! exported when its old file, which then imports it, still uses it.
//!
//! Every occurrence of the name in the repository is accounted for: imports of the old file are
//! retargeted; a namespace import, a dynamic `import()`/`require`, an `export * from` chain or an
//! aliased package path that may reach it is not provable, so it leaves the plan `PARTIAL` with
//! the file named in `uncertainReferences`.

use super::super::move_imports::{self, Origin, Retargets, Style};
use super::text::{self, Before, Eol};
use super::{Planned, Request};
use crate::declaration::removal_span;
use crate::lexical::{Occurrence, code_only, repository_occurrences};
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_parse::{Declaration, DeclarationKind, Facts};

/// Plans the move, or refuses it with the status that says why.
pub(super) fn plan(request: &Request<'_>) -> Result<Planned, Value> {
    let blocked = |reason: String| request.refuse("BLOCKED", reason, Vec::new());
    let first_typed = check_dialects(request)?;
    let source_code = code_only(request.from, request.source);
    if common_js(&source_code)
        || request
            .destination
            .is_some_and(|text| common_js(&code_only(request.to, text)))
    {
        return Err(request.refuse(
            "NOT_SUPPORTED",
            "require/module.exports modules are not ES modules; a move cannot retarget them",
            Vec::new(),
        ));
    }
    let facts = weavatrix_parse::extract_path(request.from, request.source)
        .ok_or_else(|| blocked(format!("{} cannot be parsed", request.from)))?;
    let declaration = top_level(&facts, &source_code)
        .find(|declaration| declaration.name == request.name)
        .ok_or_else(|| {
            request.refuse(
                "NOT_SUPPORTED",
                format!(
                    "`{}` is not a module top-level declaration of {}; only those move",
                    request.name, request.from
                ),
                Vec::new(),
            )
        })?;
    let range = request.range;
    if !range.end_proven {
        return Err(blocked(
            "the end of the declaration could not be proven; cutting it would cut the wrong bytes"
                .to_owned(),
        ));
    }
    if request
        .source
        .get(range.start..)
        .is_some_and(|rest| rest.starts_with("export default"))
    {
        return Err(request.refuse(
            "NOT_SUPPORTED",
            "a default export is imported under any name; moving it is not planned",
            Vec::new(),
        ));
    }
    let cut = removal_span(request.source, &range)
        .ok_or_else(|| blocked("the extent of the declaration could not be proven".to_owned()))?;
    let shared = top_level(&facts, &source_code).any(|other| {
        other.name != request.name && other.span.start >= cut.0 && other.span.start < cut.1
    });
    if shared {
        return Err(blocked(
            "the statement declares more than one name; moving it would move the others too"
                .to_owned(),
        ));
    }
    let moving = Moving::new(request, declaration, cut)?;
    if moving.mutable && writes(&text::blank(&source_code, &[cut]), request.name) {
        return Err(blocked(format!(
            "code left in {} assigns to `{}`; imported from {} the binding would be read-only \
             (TypeError at the assignment). Move the code that writes it too, or keep it here",
            request.from, request.name, request.to
        )));
    }
    let retargets = move_imports::retargets(
        request.state,
        &Origin {
            from: request.from,
            to_file: request.to,
            name: request.name,
        },
    );
    let convention = retargets.extension_convention();
    let typescript_as_javascript = retargets.typescript_as_javascript();
    let destination = Destination::read(request, convention, typescript_as_javascript)?;
    let lines = moving.needs(request, &facts, &destination)?;
    let mut planned = Planned::default();
    write(
        request,
        &Written {
            moving: &moving,
            destination: &destination,
            lines: &lines,
            retargets: &retargets,
            convention,
            typescript_as_javascript,
        },
        &mut planned,
    );
    classify(request, &retargets, &mut planned);
    if let Some(doubt) = first_typed {
        planned.uncertain.push(doubt);
    }
    planned.cycles = super::script_cycles::project(request, &retargets, &planned)?;
    Ok(planned)
}

/// Refuses a move whose code the destination's dialect cannot parse: TypeScript annotations in
/// a JavaScript file, JSX outside a JSX file, a `.ts` generic arrow or `<T>value` cast in a
/// `.tsx` file. JavaScript moved into TypeScript parses, but is type-checked there for the
/// first time: the doubt that returns keeps the plan `PARTIAL`.
fn check_dialects(request: &Request<'_>) -> Result<Option<Value>, Value> {
    let (from, to) = (dialect(request.from), dialect(request.to));
    match (from, to) {
        _ if from == to || (from, to) == ("js", "jsx") => Ok(None),
        ("js", "ts" | "tsx") | ("jsx", "tsx") => Ok(Some(json!({
            "file": request.to,
            "reason": format!(
                "JavaScript moved into {} is type-checked as TypeScript there for the first time \
                 (noImplicitAny and friends); build the project after applying",
                request.to
            ),
        }))),
        _ => Err(request.refuse(
            "NOT_SUPPORTED",
            format!(
                "{} is {from} and {} is {to}: the moved code would not parse there (type \
                 annotations, JSX or generic-arrow syntax the destination does not accept)",
                request.from, request.to
            ),
            Vec::new(),
        )),
    }
}

/// Whether `code` (strings and comments blanked) uses `require`, `module.exports` or `exports.`.
fn common_js(code: &str) -> bool {
    text::words(code).into_iter().any(|(offset, word)| {
        let rest = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        let free = text::before(code, offset) != Before::Member;
        match word {
            "require" => free && rest.starts_with('('),
            "exports" => free && rest.starts_with('.'),
            "module" => free && rest.starts_with(".exports"),
            _ => false,
        }
    })
}

/// Declarations at module top level: no enclosing bracket, and no enclosing declaration.
///
/// The extractor can name an owner whose extent does not contain the declaration (a function
/// after an expression-bodied arrow, `const twice = (x) => x * 2;`, is "owned" by `twice`), so
/// an owner counts only when its extent holds the declaration.
fn top_level<'f>(facts: &'f Facts, code: &'f str) -> impl Iterator<Item = &'f Declaration> {
    facts.declarations.iter().filter(move |declaration| {
        let start = declaration.span.start;
        let owned = declaration.owner.as_ref().is_some_and(|owner| {
            facts.declarations.iter().any(|other| {
                other.name == *owner && other.extent.start <= start && start < other.extent.end
            })
        });
        !owned && depth(code, start) == 0
    })
}

/// A name a top-level destructuring declaration binds: `const { a, b: c } = ..`,
/// `export const [x, y] = ..`. The extractor does not report these.
struct Destructured {
    name: String,
    /// Where the declaring keyword starts.
    start: usize,
    exported: bool,
}

/// Every name bound by a top-level destructuring `const`/`let`/`var` of `code` (strings and
/// comments blanked).
fn destructured(code: &str) -> Vec<Destructured> {
    let words = text::words(code);
    let mut found = Vec::new();
    for (index, (offset, word)) in words.iter().enumerate() {
        if !matches!(*word, "const" | "let" | "var") || depth(code, *offset) != 0 {
            continue;
        }
        let rest = code.get(offset + word.len()..).unwrap_or_default();
        let trimmed = rest.trim_start();
        if !trimmed.starts_with(['{', '[']) {
            continue;
        }
        let open = offset + word.len() + (rest.len() - trimmed.len());
        let Some(close) = closing_bracket(code, open) else {
            continue;
        };
        let exported = index
            .checked_sub(1)
            .and_then(|previous| words.get(previous))
            .is_some_and(|(at, previous)| {
                *previous == "export"
                    && code
                        .get(at + previous.len()..*offset)
                        .is_some_and(|gap| gap.trim().is_empty())
            });
        let mut names = Vec::new();
        pattern_names(code.get(open..=close).unwrap_or_default(), &mut names);
        found.extend(names.into_iter().map(|name| Destructured {
            name,
            start: *offset,
            exported,
        }));
    }
    found
}

/// The index of the bracket closing the one at `open` (only `()`, `[]` and `{}` count).
fn closing_bracket(code: &str, open: usize) -> Option<usize> {
    let mut depth = 0_i64;
    for (index, character) in code.get(open..)?.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Splits on commas outside `()`, `[]` and `{}`.
fn split_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_i64;
    let mut start = 0;
    for (index, character) in text.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text.get(start..index).unwrap_or_default());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text.get(start..).unwrap_or_default());
    parts
}

/// `text` up to its first `separator` outside brackets (`=` that is not `==`/`=>`, or `:`).
fn before_top_level(text: &str, separator: char) -> (&str, Option<&str>) {
    let mut depth = 0_i64;
    let bytes = text.as_bytes();
    for (index, character) in text.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            found if found == separator && depth == 0 => {
                let next = bytes.get(index + 1).copied();
                if separator == '=' && matches!(next, Some(b'=' | b'>')) {
                    continue;
                }
                return (text.get(..index).unwrap_or_default(), text.get(index + 1..));
            }
            _ => {}
        }
    }
    (text, None)
}

/// The names an object or array binding pattern (brackets included) binds.
fn pattern_names(pattern: &str, into: &mut Vec<String>) {
    let object = pattern.starts_with('{');
    let inner = pattern
        .get(1..pattern.len().saturating_sub(1))
        .unwrap_or_default();
    for part in split_commas(inner) {
        let part = part.trim();
        let part = part.strip_prefix("...").unwrap_or(part).trim();
        let (target, _) = before_top_level(part, '=');
        let target = without_parentheses(
            if object {
                match before_top_level(target, ':') {
                    (_, Some(value)) => value,
                    (key, None) => key,
                }
            } else {
                target
            }
            .trim(),
        );
        if target.starts_with(['{', '[']) {
            pattern_names(target, into);
        } else if !target.is_empty()
            && target.chars().all(|character| {
                character == '_' || character == '$' || character.is_alphanumeric()
            })
        {
            into.push(target.to_owned());
        }
    }
}

/// `written` without the grouping parentheses that enclose all of it (`((x))` is `x`): a
/// parenthesized assignment target (`[(x)] = ..`, `for ((x) of ..)`) writes the name inside.
fn without_parentheses(written: &str) -> &str {
    let mut written = written.trim();
    while written.starts_with('(')
        && closing_bracket(written, 0).is_some_and(|close| close + 1 == written.len())
    {
        written = written.get(1..written.len() - 1).unwrap_or_default().trim();
    }
    written
}

/// The assignment operators of JavaScript.
const ASSIGNMENTS: [&str; 16] = [
    "=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=",
    "??=",
];

/// Whether `code` assigns to the free name `name` (`name = `, `name += `, `name++`, `++name`,
/// also parenthesized: `(name) = `), a declaration of a local of that name, a parameter default
/// (`function f(name = 1)`) and a class field (`class K { name = 0; }`) aside.
fn assigns(code: &str, name: &str) -> bool {
    text::words(code).into_iter().any(|(offset, word)| {
        if word != name
            || text::before(code, offset) == Before::Member
            || parameter(code, offset)
            || class_member(code, offset)
        {
            return false;
        }
        let (head, rest) = ungrouped(
            code.get(..offset).unwrap_or_default().trim_end(),
            code.get(offset + word.len()..)
                .unwrap_or_default()
                .trim_start(),
        );
        if head.ends_with("++")
            || head.ends_with("--")
            || rest.starts_with("++")
            || rest.starts_with("--")
        {
            return true;
        }
        let declared = text::words(head).last().is_some_and(|(at, last)| {
            at + last.len() == head.len() && matches!(*last, "let" | "const" | "var")
        });
        !declared
            && ASSIGNMENTS.iter().any(|operator| {
                rest.strip_prefix(operator)
                    .is_some_and(|after| !after.starts_with(['=', '>']))
            })
    })
}

/// `head` and `rest` around a name without the grouping parentheses that enclose only it:
/// `(name) = 0` and `((name))++` write `name` as surely as `name = 0`. A parenthesis that
/// follows a word, `)` or `]` belongs to a call or a statement (`if (name) ++x`), not to a group.
fn ungrouped<'c>(mut head: &'c str, mut rest: &'c str) -> (&'c str, &'c str) {
    while let (Some(inner_head), Some(inner_rest)) =
        (head.strip_suffix('('), rest.strip_prefix(')'))
    {
        let inner_head = inner_head.trim_end();
        let called = inner_head.ends_with(|last: char| {
            last == '_' || last == '$' || last == ')' || last == ']' || last.is_alphanumeric()
        });
        let operator = text::words(inner_head).last().is_some_and(|(at, word)| {
            at + word.len() == inner_head.len()
                && matches!(
                    *word,
                    "return" | "typeof" | "void" | "await" | "yield" | "in" | "of" | "delete"
                )
        });
        if called && !operator {
            break;
        }
        head = inner_head;
        rest = inner_rest.trim_start();
    }
    (head, rest)
}

/// Whether the name at `offset` sits directly in a class body, where `name = ..` declares a
/// field rather than assigning a binding.
fn class_member(code: &str, offset: usize) -> bool {
    let Some(open) = enclosing_open(code, offset) else {
        return false;
    };
    if code.get(open..).is_none_or(|rest| !rest.starts_with('{')) {
        return false;
    }
    let before = code.get(..open).unwrap_or_default();
    let statement = before
        .rfind([';', '{', '}'])
        .map_or(before, |at| before.get(at + 1..).unwrap_or_default());
    text::words(statement)
        .iter()
        .any(|(at, word)| *word == "class" && text::before(statement, *at) != Before::Member)
}

/// The bracket that encloses `offset` (the nearest unmatched `(`, `[` or `{` before it).
fn enclosing_open(code: &str, offset: usize) -> Option<usize> {
    let mut depth = 0_i64;
    for (index, character) in code.get(..offset)?.char_indices().rev() {
        match character {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' => {
                if depth == 0 {
                    return Some(index);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// Whether `code` writes the free binding `name` in any form: `=` or a compound assignment,
/// `++`/`--`, a destructuring assignment target (`[name] = ..`, `({ name } = ..)`,
/// `({ key: name } = ..)`, `[[name = 1]] = ..`), or the target of `for (name of ..)` /
/// `for (name in ..)`. An imported binding is read-only, so each of these is a `TypeError`.
fn writes(code: &str, name: &str) -> bool {
    assigns(code, name) || destructures(code, name) || loops_over(code, name)
}

/// Whether a destructuring assignment (not a declaration, not a parameter default) has `name`
/// among its targets.
fn destructures(code: &str, name: &str) -> bool {
    let bytes = code.as_bytes();
    code.match_indices('=').any(|(at, _)| {
        let previous = at
            .checked_sub(1)
            .and_then(|index| bytes.get(index))
            .copied();
        let next = bytes.get(at + 1).copied();
        let operator = matches!(
            previous,
            Some(
                b'=' | b'!'
                    | b'<'
                    | b'>'
                    | b'+'
                    | b'-'
                    | b'*'
                    | b'/'
                    | b'%'
                    | b'&'
                    | b'|'
                    | b'^'
                    | b'?'
            )
        ) || matches!(next, Some(b'=' | b'>'));
        let head = code.get(..at).unwrap_or_default().trim_end();
        if operator || !head.ends_with([']', '}']) {
            return false;
        }
        let close = head.len() - 1;
        let Some(open) = opening_bracket(code, close) else {
            return false;
        };
        let before = code.get(..open).unwrap_or_default().trim_end();
        let last_word = text::words(before)
            .last()
            .filter(|(offset, word)| offset + word.len() == before.len())
            .map(|(_, word)| *word);
        let declared = last_word.is_some_and(|word| matches!(word, "const" | "let" | "var"));
        // `values[i] = ..` and `f()[0] = ..` index a value: a pattern never follows one.
        let indexed = (last_word.is_some_and(|word| {
            !matches!(
                word,
                "return" | "typeof" | "void" | "await" | "yield" | "in" | "of"
            )
        }) && !declared)
            || before.ends_with([')', ']', '.']);
        if declared || indexed || parameter(code, open) {
            return false;
        }
        let mut names = Vec::new();
        pattern_names(code.get(open..=close).unwrap_or_default(), &mut names);
        names.iter().any(|bound| bound == name)
    })
}

/// Whether `for (name of ..)`, `for (name in ..)` or a destructuring loop target
/// (`for ([name] of ..)`) assigns `name`, with no declaring keyword.
fn loops_over(code: &str, name: &str) -> bool {
    text::words(code).into_iter().any(|(offset, word)| {
        if word != "for" || text::before(code, offset) == Before::Member {
            return false;
        }
        let rest = code.get(offset + word.len()..).unwrap_or_default();
        let mut head = rest.trim_start();
        if let Some(after) = head.strip_prefix("await") {
            head = after.trim_start();
        }
        if !head.starts_with('(') {
            return false;
        }
        let open = code.len() - head.len();
        let Some(close) = closing_bracket(code, open) else {
            return false;
        };
        let inside = code.get(open + 1..close).unwrap_or_default();
        let Some(target) = text::words(inside)
            .into_iter()
            .find(|(at, word)| {
                matches!(*word, "of" | "in")
                    && depth(inside, *at) == 0
                    && text::before(inside, *at) != Before::Member
            })
            .and_then(|(at, _)| inside.get(..at))
        else {
            return false;
        };
        let target = without_parentheses(target);
        let declared = text::words(target)
            .first()
            .is_some_and(|(at, word)| *at == 0 && matches!(*word, "const" | "let" | "var"));
        if declared {
            return false;
        }
        if target == name {
            return true;
        }
        let mut names = Vec::new();
        if target.starts_with(['[', '{']) {
            pattern_names(target, &mut names);
        }
        names.iter().any(|bound| bound == name)
    })
}

/// The index of the bracket opening the one that closes at `close`.
fn opening_bracket(code: &str, close: usize) -> Option<usize> {
    let mut depth = 0_i64;
    for (index, character) in code.get(..=close)?.char_indices().rev() {
        match character {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether the pattern opening at `open` sits in a parameter list: directly inside `( .. )`
/// that a function body (`{`) or an arrow (`=>`) follows, and that is not the condition of an
/// `if`/`while`/`for`/`switch`/`with`.
fn parameter(code: &str, open: usize) -> bool {
    let mut depth = 0_i64;
    let head = code.get(..open).unwrap_or_default();
    for (index, character) in head.char_indices().rev() {
        match character {
            ')' | ']' | '}' => depth += 1,
            '[' | '{' if depth == 0 => return false,
            '(' if depth == 0 => {
                let before = head.get(..index).unwrap_or_default().trim_end();
                let control = text::words(before).last().is_some_and(|(at, word)| {
                    at + word.len() == before.len()
                        && matches!(*word, "if" | "while" | "for" | "switch" | "with")
                });
                if control {
                    return false;
                }
                return closing_bracket(code, index)
                    .and_then(|close| code.get(close + 1..))
                    .is_some_and(|rest| {
                        let rest = rest.trim_start();
                        rest.starts_with('{') || rest.starts_with("=>")
                    });
            }
            '(' | '[' | '{' => depth -= 1,
            _ => {}
        }
    }
    false
}

/// Names the moved function binds itself: its parameters and what its body declares at its
/// own top level (`const`, `let`, `var`, `function`, `class`). Each shadows a top-level name
/// throughout the function, so it is not a use of the sibling of that name.
fn script_locals(code: &str, name: &str) -> BTreeSet<String> {
    let mut locals = Vec::new();
    let words = text::words(code);
    let Some(index) = words
        .iter()
        .position(|(offset, word)| *word == name && depth(code, *offset) == 0)
    else {
        return BTreeSet::new();
    };
    let Some(&(offset, word)) = words.get(index) else {
        return BTreeSet::new();
    };
    let declared_function = index
        .checked_sub(1)
        .and_then(|previous| words.get(previous))
        .is_some_and(|(_, previous)| *previous == "function");
    let Some((open, close)) = parameter_list(code, offset + word.len(), declared_function) else {
        return BTreeSet::new();
    };
    if open == close {
        // `x => ..`: one parameter, written before the arrow.
        if let Some((_, single)) = text::words(code.get(..open).unwrap_or_default()).last() {
            locals.push((*single).to_owned());
        }
    } else {
        for parameter in split_commas(code.get(open + 1..close).unwrap_or_default()) {
            binding_names(parameter, &mut locals);
        }
    }
    let body_from = if open == close { open + 2 } else { close + 1 };
    let tail = code.get(body_from..).unwrap_or_default();
    let tail = tail.trim_start();
    let tail = tail.strip_prefix("=>").map_or(tail, str::trim_start);
    if tail.starts_with('{') {
        let open = code.len() - tail.len();
        if let Some(close) = closing_bracket(code, open) {
            body_declarations(code.get(open + 1..close).unwrap_or_default(), &mut locals);
        }
    }
    locals.into_iter().collect()
}

/// The parameter list of the function a declaration binds, from just past its name: `(open,
/// close)` of `function name(..)`, `name = (..) =>`, `name = async function (..)`, or, for
/// `name = x =>`, the offset of the arrow twice. `None` when the declaration is no function.
fn parameter_list(code: &str, after: usize, declared_function: bool) -> Option<(usize, usize)> {
    let rest = code.get(after..)?;
    if declared_function {
        let open = after + rest.find('(')?;
        let close = closing_bracket(code, open)?;
        return Some((open, close));
    }
    // `name = ..` (a TypeScript annotation before `=` is not followed).
    let value = rest.trim_start().strip_prefix('=')?;
    let value = value.trim_start();
    let value = value
        .strip_prefix("async")
        .filter(|tail| tail.starts_with(char::is_whitespace) || tail.starts_with('('))
        .map_or(value, str::trim_start);
    let start = code.len() - value.len();
    let function = value.strip_prefix("function").is_some_and(|tail| {
        !tail.starts_with(|next: char| next == '_' || next == '$' || next.is_alphanumeric())
    });
    if function {
        let open = start + value.find('(')?;
        let close = closing_bracket(code, open)?;
        return Some((open, close));
    }
    if value.starts_with('(') {
        let close = closing_bracket(code, start)?;
        let after_close = code.get(close + 1..)?.trim_start();
        // `(..) =>` or `(..): Type =>`.
        let arrow = after_close.starts_with("=>")
            || (after_close.starts_with(':')
                && after_close.find("=>").is_some_and(|at| {
                    !after_close
                        .get(..at)
                        .unwrap_or_default()
                        .contains([';', '{', '\n'])
                }));
        return arrow.then_some((start, close));
    }
    let (_, single) = text::words(value).first().copied()?;
    let arrow = value.get(single.len()..)?.trim_start().starts_with("=>");
    let at = code.len() - value.get(single.len()..)?.trim_start().len();
    arrow.then_some((at, at))
}

/// The names one parameter or declarator binds: `x`, `x = 1`, `...rest`, `{ a, b: c }`.
fn binding_names(written: &str, into: &mut Vec<String>) {
    let written = written.trim();
    let written = written.strip_prefix("...").unwrap_or(written).trim();
    let (target, _) = before_top_level(written, '=');
    // A TypeScript annotation (`x: number`) is not part of the name.
    let target = if target.trim_start().starts_with(['{', '[']) {
        target.trim()
    } else {
        before_top_level(target, ':').0.trim()
    };
    if target.starts_with(['{', '[']) {
        let end = closing_bracket(target, 0).map_or(target.len(), |close| close + 1);
        pattern_names(target.get(..end).unwrap_or_default(), into);
    } else if !target.is_empty()
        && target
            .chars()
            .all(|character| character == '_' || character == '$' || character.is_alphanumeric())
    {
        into.push(target.to_owned());
    }
}

/// What a function body declares at its own top level. A `function`/`class` keyword declares
/// only at the start of a statement: in `const f = function arm() {}` the name `arm` binds
/// inside the function expression alone, so it does not shadow a sibling `arm`.
fn body_declarations(body: &str, into: &mut Vec<String>) {
    for (offset, word) in text::words(body) {
        if !matches!(word, "const" | "let" | "var" | "function" | "class")
            || depth(body, offset) != 0
            || text::before(body, offset) == Before::Member
        {
            continue;
        }
        let rest = body.get(offset + word.len()..).unwrap_or_default();
        let rest = rest.trim_start().trim_start_matches('*').trim_start();
        if matches!(word, "function" | "class") {
            let declared = text::words(rest)
                .first()
                .filter(|(at, _)| *at == 0)
                .map(|(_, declared)| *declared);
            if let Some(declared) = declared.filter(|_| statement_start(body, offset)) {
                into.push(declared.to_owned());
            }
            continue;
        }
        let end = rest
            .find([';', '\n'])
            .map_or(rest.len(), |index| index)
            .min(rest.len());
        for declarator in split_commas(rest.get(..end).unwrap_or_default()) {
            binding_names(declarator, into);
        }
    }
}

/// Whether the keyword at `offset` starts a statement (so `function`/`class` declares): after
/// `;`, `{`, `}`, the start, `async`/`export`, or a line break that no operator, opening
/// bracket or expression keyword (`return`, `=`, `(`, `,`, `:`, `?`, `=>`) continues.
fn statement_start(code: &str, offset: usize) -> bool {
    let head = code.get(..offset).unwrap_or_default();
    let trimmed = head.trim_end();
    if trimmed.is_empty() || trimmed.ends_with([';', '{', '}']) {
        return true;
    }
    let line_break = head
        .get(trimmed.len()..)
        .is_some_and(|gap| gap.contains('\n'));
    if let Some((at, word)) = text::words(trimmed)
        .last()
        .filter(|(at, word)| at + word.len() == trimmed.len())
    {
        return match *word {
            "async" | "export" => statement_start(code, *at),
            "return" | "yield" | "await" | "typeof" | "void" | "new" | "delete" | "in" | "of"
            | "instanceof" | "extends" => false,
            // `x\nfunction f() {}`: a line break ends the statement before it.
            _ => line_break,
        };
    }
    // A value (`1`, `)`, `]`, a string) then a line break ends a statement; an operator or an
    // opening bracket continues the expression.
    line_break
        && !trimmed.ends_with([
            '=', '(', ',', ':', '?', '+', '-', '*', '/', '%', '&', '|', '^', '!', '~', '<', '>',
            '[', '.',
        ])
}

/// The ES dialect of a script path: `js` (also `mjs`), `jsx`, `ts` (also `mts`) or `tsx`.
fn dialect(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "ts" | "mts" => "ts",
        "tsx" => "tsx",
        "jsx" => "jsx",
        _ => "js",
    }
}

fn depth(code: &str, offset: usize) -> i64 {
    code.get(..offset)
        .unwrap_or_default()
        .chars()
        .map(|character| match character {
            '{' | '(' | '[' => 1,
            '}' | ')' | ']' => -1,
            _ => 0,
        })
        .sum()
}

/// Names `export { a, b as c }` clauses (without `from`) export from `code`.
fn clause_exports(code: &str) -> BTreeSet<String> {
    clause_entries(code)
        .into_iter()
        .map(|(_, exported)| exported)
        .collect()
}

/// The first name each local binding is exported under by an `export { b as c }` clause
/// (without `from`) of `code`, when that name differs from the binding's.
fn clause_aliases(code: &str) -> BTreeMap<String, String> {
    let mut aliases = BTreeMap::new();
    for (local, exported) in clause_entries(code) {
        if local != exported && exported != "default" {
            aliases.entry(local).or_insert(exported);
        }
    }
    aliases
}

/// `(local, exported)` for every entry of the `export { a, b as c }` clauses (without `from`) of
/// `code`.
fn clause_entries(code: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for (offset, word) in text::words(code) {
        if word != "export" {
            continue;
        }
        let rest = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        let Some(body) = rest.strip_prefix('{') else {
            continue;
        };
        let Some(close) = body.find('}') else {
            continue;
        };
        if body
            .get(close + 1..)
            .is_some_and(|tail| tail.trim_start().starts_with("from"))
        {
            continue;
        }
        for entry in body.get(..close).unwrap_or_default().split(',') {
            let local = entry.split(" as ").next().unwrap_or(entry).trim();
            let exported_as = entry.rsplit(" as ").next().unwrap_or(entry).trim();
            if !exported_as.is_empty() {
                entries.push((local.to_owned(), exported_as.to_owned()));
            }
        }
    }
    entries
}

/// The moved declaration and what it needs.
struct Moving {
    cut: (usize, usize),
    /// From the attached trivia through the end, as written.
    text: String,
    /// Where `export ` goes in `text` when the declaration has to gain it.
    export_at: Option<usize>,
    /// Exported from the old file, so importers retargeted at the new one need it exported.
    public: bool,
    code: String,
    /// A TypeScript interface or type alias: imported with `import type`.
    type_only: bool,
    /// A `let` or `var`, which code left behind cannot assign once it is an import.
    mutable: bool,
    /// Names the moved function binds itself (see [`script_locals`]).
    locals: BTreeSet<String>,
}

impl Moving {
    fn new(
        request: &Request<'_>,
        declaration: &Declaration,
        cut: (usize, usize),
    ) -> Result<Self, Value> {
        let range = request.range;
        let start = text::line_start(request.source, range.leading);
        let written = request
            .source
            .get(start..range.end)
            .ok_or_else(|| super::super::stale_graph(request.from))?
            .to_owned();
        let public = declaration.exported
            || clause_exports(&code_only(request.from, request.source)).contains(request.name);
        let at = range.start.saturating_sub(start);
        let code = code_only(request.from, &written);
        let declared = request.source.get(range.start..).unwrap_or_default();
        let declared = declared
            .strip_prefix("export")
            .map_or(declared, str::trim_start);
        Ok(Self {
            cut,
            type_only: typed_dialect(request.from)
                && matches!(
                    declaration.kind,
                    DeclarationKind::Interface | DeclarationKind::TypeAlias
                ),
            mutable: declared.starts_with("let ") || declared.starts_with("var "),
            locals: script_locals(&code, request.name),
            code,
            export_at: (!written_exports(&written, at)).then_some(at),
            public,
            text: written,
        })
    }

    /// The free names the moved code uses, the names it binds itself aside.
    fn used(&self) -> BTreeSet<String> {
        text::free_names(&self.code)
            .into_iter()
            .filter(|name| !self.locals.contains(name))
            .collect()
    }

    /// The text written into the destination, LF endings, exported when `export` is set.
    fn render(&self, export: bool) -> String {
        let text = match (export, self.export_at) {
            (true, Some(at)) => format!(
                "{}export {}",
                self.text.get(..at).unwrap_or_default(),
                self.text.get(at..).unwrap_or_default()
            ),
            _ => self.text.clone(),
        };
        text::lf(&text)
    }

    /// The import lines the destination needs, or the refusal that says why it cannot have them.
    fn needs(
        &self,
        request: &Request<'_>,
        facts: &Facts,
        destination: &Destination,
    ) -> Result<Vec<String>, Value> {
        let used = self.used();
        let source_code = code_only(request.from, request.source);
        let clause = clause_exports(&source_code);
        let aliases = clause_aliases(&source_code);
        let typed = typed_dialect(request.to);
        let mut written = Vec::new();
        let mut unexported = Vec::new();
        let mut wanted = Vec::new();
        for (name, start, exported, type_only) in siblings(request, facts, &source_code) {
            let inside = start >= self.cut.0 && start < self.cut.1;
            if inside || name == request.name || !used.contains(&name) {
                continue;
            }
            if writes(&self.code, &name) {
                written.push(json!({
                    "name": name,
                    "reason": format!(
                        "the moved code assigns to `{name}`, a top-level binding of {}; imported \
                         into {} it would be read-only (TypeError at the assignment)",
                        request.from, request.to
                    ),
                }));
            } else if exported || clause.contains(&name) || aliases.contains_key(&name) {
                // Exported only under another name (`export { counter as count }`): imported by
                // that name, bound to the one the moved code uses.
                let imported = if exported || clause.contains(&name) {
                    name.clone()
                } else {
                    aliases.get(&name).cloned().unwrap_or_else(|| name.clone())
                };
                wanted.push(Wanted {
                    imported,
                    local: name,
                    target: request.from.to_owned(),
                    specifier: destination.specifier(request.to, request.from),
                    type_only: type_only && typed,
                });
            } else {
                unexported.push(json!({
                    "name": name,
                    "reason": format!("`{name}` is not exported by {}; the moved code uses it", request.from),
                }));
            }
        }
        for import in &facts.imports {
            if move_imports::points_at(request.from, &import.specifier, request.to) {
                continue;
            }
            for binding in &import.bindings {
                if binding.local == request.name || !used.contains(&binding.local) {
                    continue;
                }
                let target = move_imports::resolve_script(request.from, &import.specifier);
                let specifier = target.as_deref().map_or_else(
                    || import.specifier.clone(),
                    |resolved| crate::specifier::rewrite(request.to, &import.specifier, resolved),
                );
                wanted.push(Wanted {
                    imported: binding.imported.clone(),
                    local: binding.local.clone(),
                    target: target.unwrap_or_else(|| import.specifier.clone()),
                    specifier,
                    type_only: typed
                        && move_imports::type_binding(request.source, import, &binding.local),
                });
            }
        }
        refuse_unreachable(request, written, unexported)?;
        destination.lines(request, wanted)
    }
}

/// Whether the declaration text already starts with `export` at its declaration start.
fn written_exports(text: &str, at: usize) -> bool {
    text.get(at..)
        .is_some_and(|rest| rest.starts_with("export"))
}

/// Whether `path` is TypeScript, where a type can be imported with `import type`.
fn typed_dialect(path: &str) -> bool {
    matches!(dialect(path), "ts" | "tsx")
}

/// The old file's top-level bindings: `(name, start, exported by name, type-only)`.
fn siblings(
    request: &Request<'_>,
    facts: &Facts,
    source_code: &str,
) -> Vec<(String, usize, bool, bool)> {
    top_level(facts, source_code)
        .map(|sibling| {
            let default = request
                .source
                .get(sibling.span.start..)
                .is_some_and(|rest| rest.starts_with("export default"));
            (
                sibling.name.clone(),
                sibling.span.start,
                sibling.exported && !default,
                matches!(
                    sibling.kind,
                    DeclarationKind::Interface | DeclarationKind::TypeAlias
                ),
            )
        })
        .chain(
            destructured(source_code)
                .into_iter()
                .map(|found| (found.name, found.start, found.exported, false)),
        )
        .collect()
}

/// Refuses a move whose code assigns top-level bindings of the old file (`written`) or names
/// ones it does not export (`unexported`), with a reason that says which.
fn refuse_unreachable(
    request: &Request<'_>,
    written: Vec<Value>,
    unexported: Vec<Value>,
) -> Result<(), Value> {
    let reason = match (written.is_empty(), unexported.is_empty()) {
        (true, true) => return Ok(()),
        (false, true) => format!(
            "the moved code assigns top-level bindings of {}; an imported binding is read-only, \
             so it cannot write them from {}. Move the bindings with it, or keep the code that \
             writes them in {}",
            request.from, request.to, request.from
        ),
        (true, false) => format!(
            "the moved code names declarations {} does not export; export them first",
            request.from
        ),
        (false, false) => format!(
            "the moved code assigns top-level bindings of {} (read-only once imported) and names \
             declarations it does not export",
            request.from
        ),
    };
    let mut details = written;
    details.extend(unexported);
    Err(request.refuse("BLOCKED", reason, details))
}

/// The statement an import line joins: `(type-only, specifier)` for named bindings, `None` for
/// a default or namespace import that stands alone.
type GroupKey = Option<(bool, String)>;

/// One name the destination imports.
struct Wanted {
    imported: String,
    local: String,
    /// The file (or package) it comes from.
    target: String,
    specifier: String,
    /// Written `import type`.
    type_only: bool,
}

/// The destination as it is, or `None` text when it is created.
struct Destination {
    text: Option<String>,
    facts: Option<Facts>,
    style: Style,
    /// New relative specifiers name a TypeScript file by its JavaScript extension (`NodeNext`).
    typescript_as_javascript: bool,
}

/// The specifier `importer` writes for `target` in `style`; with `typescript_as_javascript`
/// (the repository's `NodeNext` convention, `./a.js` for `a.ts`) unless the importer's own
/// imports write a TypeScript extension.
fn new_specifier(
    style: Style,
    importer: &str,
    target: &str,
    typescript_as_javascript: bool,
    imports: &[weavatrix_parse::Import],
) -> String {
    let written = style.specifier(importer, target);
    if style.extension
        && typescript_as_javascript
        && !move_imports::writes_typescript_extension(imports)
    {
        move_imports::javascript_extension(&written)
    } else {
        written
    }
}

impl Destination {
    fn read(
        request: &Request<'_>,
        convention: Option<bool>,
        typescript_as_javascript: bool,
    ) -> Result<Self, Value> {
        let Some(text) = request.destination else {
            let source = weavatrix_parse::extract_path(request.from, request.source);
            let imports = source.map(|facts| facts.imports).unwrap_or_default();
            return Ok(Self {
                text: None,
                facts: None,
                style: Style::of_or(request.from, request.source, &imports, convention),
                typescript_as_javascript: typescript_as_javascript
                    && !move_imports::writes_typescript_extension(&imports),
            });
        };
        let facts = weavatrix_parse::extract_path(request.to, text).ok_or_else(|| {
            request.refuse(
                "BLOCKED",
                format!("{} cannot be parsed", request.to),
                Vec::new(),
            )
        })?;
        let code = code_only(request.to, text);
        let declares = top_level(&facts, &code).any(|found| found.name == request.name)
            || destructured(&code)
                .iter()
                .any(|found| found.name == request.name);
        if declares {
            return Err(request.refuse(
                "CONFLICT",
                format!(
                    "{} already declares `{}`; a second declaration is a SyntaxError",
                    request.to, request.name
                ),
                vec![json!({"file": request.to, "name": request.name})],
            ));
        }
        let imported = facts.imports.iter().any(|import| {
            !move_imports::points_at(request.to, &import.specifier, request.from)
                && import
                    .bindings
                    .iter()
                    .any(|binding| binding.local == request.name)
        });
        if imported {
            return Err(request.refuse(
                "CONFLICT",
                format!(
                    "{} already imports another `{}`; a second binding is a SyntaxError",
                    request.to, request.name
                ),
                vec![json!({"file": request.to, "name": request.name})],
            ));
        }
        Ok(Self {
            style: Style::of_or(request.to, text, &facts.imports, convention),
            typescript_as_javascript: typescript_as_javascript
                && !move_imports::writes_typescript_extension(&facts.imports),
            text: Some(text.to_owned()),
            facts: Some(facts),
        })
    }

    /// The relative specifier the destination writes for `target`.
    fn specifier(&self, importer: &str, target: &str) -> String {
        new_specifier(
            self.style,
            importer,
            target,
            self.typescript_as_javascript,
            &[],
        )
    }

    /// Import lines for what the moved code needs — one statement per module, `import type`
    /// apart — skipping what the destination already imports and refusing a name it binds to
    /// something else.
    fn lines(&self, request: &Request<'_>, wanted: Vec<Wanted>) -> Result<Vec<String>, Value> {
        let mut bound: BTreeMap<String, (String, String)> = BTreeMap::new();
        if let (Some(facts), Some(text)) = (&self.facts, &self.text) {
            let code = code_only(request.to, text);
            for declared in top_level(facts, &code) {
                bound.insert(declared.name.clone(), (String::new(), String::new()));
            }
            for declared in destructured(&code) {
                bound.insert(declared.name, (String::new(), String::new()));
            }
            for import in &facts.imports {
                let target = move_imports::resolve_script(request.to, &import.specifier)
                    .unwrap_or_else(|| import.specifier.clone());
                for binding in &import.bindings {
                    bound.insert(
                        binding.local.clone(),
                        (binding.imported.clone(), target.clone()),
                    );
                }
            }
        }
        // `(type-only, specifier)` -> named bindings, in the order first needed; a default or
        // namespace import is a statement of its own.
        let mut groups: Vec<(GroupKey, Vec<(String, String)>)> = Vec::new();
        let mut conflicts = Vec::new();
        for want in wanted {
            match bound.get(&want.local) {
                Some((have, at)) if *have == want.imported && same_target(at, &want.target) => {
                    continue;
                }
                Some(_) => {
                    conflicts.push(json!({"name": want.local, "file": request.to}));
                    continue;
                }
                None => {}
            }
            let pair = (want.imported.clone(), want.local.clone());
            if matches!(want.imported.as_str(), "*" | "default") {
                let line =
                    self.style
                        .statement("import", &want.imported, &want.local, &want.specifier);
                let seen = groups.iter().any(|(key, single)| {
                    key.is_none() && single.first().is_some_and(|(written, _)| *written == line)
                });
                if !seen {
                    groups.push((None, vec![(line, String::new())]));
                }
                continue;
            }
            let key = Some((want.type_only, want.specifier));
            match groups.iter_mut().find(|(found, _)| *found == key) {
                Some((_, bindings)) if !bindings.contains(&pair) => bindings.push(pair),
                Some(_) => {}
                None => groups.push((key, vec![pair])),
            }
        }
        let lines = groups
            .into_iter()
            .filter_map(|(key, bindings)| match key {
                Some((type_only, specifier)) => {
                    let keyword = if type_only { "import type" } else { "import" };
                    Some(self.style.statement_many(keyword, &bindings, &specifier))
                }
                None => bindings.into_iter().next().map(|(line, _)| line),
            })
            .collect::<Vec<_>>();
        if conflicts.is_empty() {
            Ok(lines)
        } else {
            Err(request.refuse(
                "CONFLICT",
                format!(
                    "{} already binds name(s) the moved code needs to something else",
                    request.to
                ),
                conflicts,
            ))
        }
    }
}

fn same_target(left: &str, right: &str) -> bool {
    let stem = |path: &str| {
        path.rsplit_once('.')
            .map_or(path, |(stem, _)| stem)
            .to_owned()
    };
    left == right || stem(left) == stem(right)
}

/// What a script move writes: the declaration, the destination's import lines, and the
/// retargeted imports elsewhere.
struct Written<'w> {
    moving: &'w Moving,
    destination: &'w Destination,
    lines: &'w [String],
    retargets: &'w Retargets,
    /// Whether the repository's relative specifiers carry their extension.
    convention: Option<bool>,
    /// Whether they name a TypeScript file by its JavaScript extension (`NodeNext`).
    typescript_as_javascript: bool,
}

fn write(request: &Request<'_>, written: &Written<'_>, planned: &mut Planned) {
    let Written {
        moving,
        destination,
        lines,
        retargets,
        convention,
        typescript_as_javascript,
    } = *written;
    for edit in &retargets.edits {
        let Some(text) = crate::evidence::read_source(request.state.root(), &edit.file) else {
            continue;
        };
        planned
            .edits
            .replace(&edit.file, &text, edit.start, edit.end, &edit.after);
        planned.explained.range(&edit.file, edit.start, edit.end);
        if edit.file != request.to {
            planned.rewritten.insert(edit.file.clone());
        }
    }
    let remaining = text::blank(&code_only(request.from, request.source), &[moving.cut]);
    let still_used = text::words(&remaining).into_iter().any(|(offset, word)| {
        word == request.name && text::before(&remaining, offset) != Before::Member
    });
    let export = moving.export_at.is_some() && (still_used || moving.public);
    planned
        .edits
        .replace(request.from, request.source, moving.cut.0, moving.cut.1, "");
    let source_facts = weavatrix_parse::extract_path(request.from, request.source);
    let imports = source_facts.map(|facts| facts.imports).unwrap_or_default();
    let mut excluded = tidy_source(request, moving, &imports, planned);
    excluded.push(moving.cut);
    let whole_module = if moving.public {
        retargets.whole_module.as_slice()
    } else {
        &[]
    };
    old_file_lines(
        request,
        &OldFile {
            moving,
            convention,
            typescript_as_javascript,
            imports: &imports,
            excluded: &excluded,
            still_used,
            whole_module,
        },
        planned,
    );
    if export {
        planned.adjustments.push(format!(
            "exported `{}` from {}: {} still uses it",
            request.name, request.to, request.from
        ));
    }
    let rendered = moving.render(export);
    let Some(text) = destination.text.as_deref() else {
        let mut content = text::block(lines);
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&rendered);
        content.push('\n');
        planned.creates.push((
            request.to.to_owned(),
            Eol::of(request.source).apply(&content),
        ));
        planned.adjustments.push(format!("created {}", request.to));
        return;
    };
    let imports = destination
        .facts
        .as_ref()
        .map(|facts| facts.imports.clone())
        .unwrap_or_default();
    if !lines.is_empty() {
        let removed = retargets
            .edits
            .iter()
            .filter(|edit| edit.file == request.to && edit.after.is_empty())
            .map(|edit| (edit.start, edit.end))
            .collect::<Vec<_>>();
        let (at, inserted) = import_insertion(text, &imports, &removed, lines);
        planned.edits.insert(request.to, text, at, &inserted);
    }
    let gap = if text.trim().is_empty() || text.ends_with("\n\n") || text.ends_with("\r\n\r\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    planned
        .edits
        .insert(request.to, text, text.len(), &format!("{gap}{rendered}\n"));
}

/// What the old file keeps of the moved name.
struct OldFile<'o> {
    moving: &'o Moving,
    convention: Option<bool>,
    typescript_as_javascript: bool,
    imports: &'o [weavatrix_parse::Import],
    /// What the plan removes from the old file.
    excluded: &'o [(usize, usize)],
    /// The old file's own code still names it.
    still_used: bool,
    /// Files that reach the old module as a whole.
    whole_module: &'o [String],
}

/// What the old file gains: an import of the moved name when its own code still uses it, and a
/// re-export when files reach the old module as a whole (`import * as A`, `import()`,
/// `export *`), so `A.helper` keeps resolving the way a Rust `pub use` keeps the old path.
fn old_file_lines(request: &Request<'_>, old: &OldFile<'_>, planned: &mut Planned) {
    let style = Style::of_or(request.from, request.source, old.imports, old.convention);
    let specifier = new_specifier(
        style,
        request.from,
        request.to,
        old.typescript_as_javascript,
        old.imports,
    );
    let pair = [(request.name.to_owned(), request.name.to_owned())];
    let typed = |keyword: &str| {
        if old.moving.type_only {
            format!("{keyword} type")
        } else {
            keyword.to_owned()
        }
    };
    let mut lines = Vec::new();
    if old.still_used {
        let line = style.statement_many(&typed("import"), &pair, &specifier);
        planned.adjustments.push(format!(
            "{} imports `{}` from {} now: `{line}`",
            request.from, request.name, request.to
        ));
        lines.push(line);
    }
    if let Some(first) = old.whole_module.first() {
        let line = style.statement_many(&typed("export"), &pair, &specifier);
        planned.adjustments.push(format!(
            "left `{line}` in {} so the old module keeps providing it: {} file(s) reach that \
             module as a whole (first: {first})",
            request.from,
            old.whole_module.len()
        ));
        lines.push(line);
    }
    if lines.is_empty() {
        return;
    }
    let (at, inserted) = import_insertion(request.source, old.imports, old.excluded, &lines);
    planned
        .edits
        .insert(request.from, request.source, at, &inserted);
}

/// Drops the old file's import bindings that only the moved code used; returns the statements
/// removed whole.
fn tidy_source(
    request: &Request<'_>,
    moving: &Moving,
    imports: &[weavatrix_parse::Import],
    planned: &mut Planned,
) -> Vec<(usize, usize)> {
    let moved = moving.used();
    let mut hidden = vec![moving.cut];
    hidden.extend(
        imports
            .iter()
            .map(|import| (import.span.start, import.span.end)),
    );
    let remaining = text::blank(&code_only(request.from, request.source), &hidden);
    let left = text::words(&remaining)
        .into_iter()
        .map(|(_, word)| word)
        .collect::<BTreeSet<_>>();
    let mut removed = Vec::new();
    for import in imports {
        let inside = import.span.start >= moving.cut.0 && import.span.end <= moving.cut.1;
        if inside || import.reexport {
            continue;
        }
        let names = import
            .bindings
            .iter()
            .map(|binding| binding.local.as_str())
            .filter(|local| moved.contains(*local) && !left.contains(local))
            .collect::<Vec<_>>();
        if names.is_empty() {
            continue;
        }
        let Some((start, end, after)) = move_imports::unbind(request.source, import, &names) else {
            continue;
        };
        if after.is_empty() {
            removed.push((start, end));
        }
        planned
            .edits
            .replace(request.from, request.source, start, end, &after);
        planned.adjustments.push(format!(
            "removed the import of {} from {}: only the moved code used it",
            names.join(", "),
            request.from
        ));
    }
    removed
}

/// After the last import that stays, or at the top of the file.
fn import_insertion(
    text: &str,
    imports: &[weavatrix_parse::Import],
    excluded: &[(usize, usize)],
    lines: &[String],
) -> (usize, String) {
    let block = text::block(lines);
    let last = imports
        .iter()
        .filter(|import| {
            !excluded
                .iter()
                .any(|(start, end)| import.span.start < *end && import.span.end > *start)
        })
        .map(|import| import.span.end)
        .max();
    if let Some(end) = last {
        let at = text::line_end(text, end);
        let gap = if at == text.len() && !text.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        return (at, format!("{gap}{block}"));
    }
    // Every import goes: the lines take the place of the first one, whose blank line stays.
    if let Some(first) = imports
        .iter()
        .map(|import| text::line_start(text, import.span.start))
        .min()
    {
        return (first, block);
    }
    let at = if text.starts_with("#!") {
        text::line_end(text, 0)
    } else {
        0
    };
    (at, format!("{block}\n"))
}

/// Accounts for every occurrence of the name; what cannot be accounted for stays unexplained.
fn classify(request: &Request<'_>, retargets: &Retargets, planned: &mut Planned) {
    let (found, _) = repository_occurrences(request.state, request.name);
    let mut by_file: BTreeMap<String, Vec<Occurrence>> = BTreeMap::new();
    for occurrence in found {
        if occurrence.occurrence.context.is_code() {
            by_file
                .entry(occurrence.file)
                .or_default()
                .push(occurrence.occurrence);
        }
    }
    let chain = star_chain(request.from, &retargets.stars);
    for (file, occurrences) in by_file {
        let explained = if file == request.from || !move_imports::is_script(&file) {
            occurrences.clone()
        } else {
            explained_in(request, &file, &occurrences, &chain, planned)
        };
        for occurrence in explained {
            planned
                .explained
                .range(&file, occurrence.start, occurrence.end);
        }
    }
}

/// Files that re-export the old file's whole surface, directly or through another such file.
fn star_chain(from: &str, stars: &[(String, String)]) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut frontier = vec![from.to_owned()];
    while let Some(target) = frontier.pop() {
        for (importer, star) in stars {
            if move_imports::points_at(importer, &relative(importer, star), &target)
                && reached.insert(importer.clone())
            {
                frontier.push(importer.clone());
            }
        }
    }
    reached
}

fn relative(importer: &str, target: &str) -> String {
    crate::specifier::between(importer, target)
}

/// The occurrences in one other script file that the plan accounts for.
fn explained_in(
    request: &Request<'_>,
    file: &str,
    occurrences: &[Occurrence],
    chain: &BTreeSet<String>,
    planned: &Planned,
) -> Vec<Occurrence> {
    let Some(source) = crate::evidence::read_source(request.state.root(), file) else {
        return Vec::new();
    };
    let Some(facts) = weavatrix_parse::extract_path(file, &source) else {
        return Vec::new();
    };
    let code = code_only(file, &source);
    let dynamic = code.contains("import(") || common_js(&code);
    let namespace = facts.imports.iter().any(|import| {
        move_imports::points_at(file, &import.specifier, request.from)
            && import
                .bindings
                .iter()
                .any(|binding| binding.imported == "*" || binding.imported == "default")
    });
    let rewritten = planned.rewritten.contains(file) || file == request.to;
    let imported_elsewhere = facts.imports.iter().find(|import| {
        import
            .bindings
            .iter()
            .any(|binding| binding.local == request.name)
    });
    let unprovable_import = imported_elsewhere.is_some_and(|import| {
        let through_chain = move_imports::resolve_script(file, &import.specifier)
            .is_some_and(|target| chain.iter().any(|barrel| same_target(barrel, &target)));
        let aliased = !crate::specifier::is_relative(&import.specifier)
            && import.specifier.starts_with(['@', '~', '#', '/'])
            && !import.specifier.starts_with("@types/");
        through_chain || aliased
    });
    occurrences
        .iter()
        .filter(|occurrence| match text::before(&source, occurrence.start) {
            Before::Member => !(namespace || dynamic),
            Before::Path | Before::Other => {
                if rewritten && !unprovable_import {
                    true
                } else if imported_elsewhere.is_some() {
                    !unprovable_import
                } else {
                    !dynamic
                }
            }
        })
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{assigns, clause_aliases, destructured, dialect, script_locals, writes};

    #[test]
    fn destructuring_declarations_bind_their_pattern_names() {
        let code = "export const { a, b: c, d = 1, e: { f }, ...rest } = x;\nconst [g, , h = [1], ...i] = y;\nfunction k() { const { local } = z; }\n";
        let found = destructured(code);
        let names = found
            .iter()
            .map(|binding| binding.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["a", "c", "d", "f", "rest", "g", "h", "i"]);
        assert!(found.iter().take(5).all(|binding| binding.exported));
        assert!(found.iter().skip(5).all(|binding| !binding.exported));
    }

    #[test]
    fn assignments_are_told_from_reads_and_declarations() {
        for written in [
            "counter = 1",
            "counter += 1",
            "counter++",
            "--counter",
            "counter ??= 2",
        ] {
            assert!(assigns(written, "counter"), "{written}");
        }
        for read in [
            "counter == 1",
            "counter === 1",
            "x = counter",
            "let counter = 1",
            "obj.counter = 1",
            "counter => counter",
            "counter >= 1",
        ] {
            assert!(!assigns(read, "counter"), "{read}");
        }
    }

    #[test]
    fn writes_are_found_in_every_assignment_form() {
        for written in [
            "[counter] = [0];",
            "({ counter } = { counter: 0 });",
            "({ value: counter } = { value: 0 });",
            "[, [counter = 1]] = [0, [0]];",
            "({ a: [counter] } = x);",
            "for (counter of [0]) {}",
            "for (counter in { x: 1 }) {}",
            "for await (counter of xs) {}",
            "for ([counter] of [[0]]) {}",
            "counter **= 2;",
            "(counter) = 0;",
            "((counter)) += 1;",
            "(counter)++;",
            "++(counter);",
            "x = (counter) = 2;",
            "while (counter = next()) {}",
            "if ([counter] = next()) {}",
            "for (counter = 0; counter < 3; counter++) {}",
            "[(counter)] = [1];",
            "({ a: (counter) } = o);",
            "for ((counter) of xs) {}",
        ] {
            assert!(writes(written, "counter"), "{written}");
        }
        for read in [
            "if (counter) ++x;",
            "while (counter) x--;",
            "f(counter) == 1;",
            "const h = (counter) => counter;",
            "function inner(counter = 1) { return counter; }",
            "class K { counter = 0; static counter = 1; }",
            "const L = class { counter = 2; };",
        ] {
            assert!(!writes(read, "counter"), "{read}");
        }
        for read in [
            "const [first] = [counter];",
            "values[counter] = 1;",
            "f()[counter] = 1;",
            "const { counter } = x;",
            "let [counter] = x;",
            "for (const counter of xs) {}",
            "for (let counter in xs) {}",
            "function f({ counter } = {}) {}",
            "const g = ([counter] = []) => counter;",
            "x = [counter] == 3;",
            "({ [counter]: v } = obj);",
        ] {
            assert!(!writes(read, "counter"), "{read}");
        }
    }

    #[test]
    fn a_moved_function_binds_its_parameters_and_top_level_declarations() {
        let locals = |code: &str| script_locals(code, "moved").into_iter().collect::<Vec<_>>();
        assert_eq!(
            locals(
                "export function moved(x, { a, b: c }, ...rest) {\n  const arm = x;\n  let [d] = rest;\n  function inner() {}\n  if (x) { const nested = 1; }\n}"
            ),
            ["a", "arm", "c", "d", "inner", "rest", "x"]
        );
        assert_eq!(locals("export const moved = (arm) => arm + 1;"), ["arm"]);
        assert_eq!(locals("export const moved = arm => arm + 1;"), ["arm"]);
        assert_eq!(
            locals("export const moved = async function (x: number): number { return x; };"),
            ["x"]
        );
        assert!(locals("export const moved = sum(low, high);").is_empty());
        assert!(locals("export class moved { m(arm) { return arm; } }").is_empty());
        // A named function or class expression binds its name inside itself only.
        assert_eq!(
            locals(
                "export function moved(x) {\n  const f = function arm() { return x; };\n  const L = class Helper {};\n  run(function inner() {});\n  return f() + arm();\n}"
            ),
            ["L", "f", "x"]
        );
        assert_eq!(
            locals(
                "export function moved() {\n  let a = 1\n  function arm() {}\n  async function later() {}\n  class Box {}\n  return a;\n}"
            ),
            ["Box", "a", "arm", "later"]
        );
    }

    #[test]
    fn aliased_clause_exports_map_the_binding_to_its_exported_name() {
        let aliases = clause_aliases("let counter = 1;\nexport { counter as count, other };\n");
        assert_eq!(aliases.get("counter").map(String::as_str), Some("count"));
        assert!(!aliases.contains_key("other"));
    }

    #[test]
    fn dialects_follow_the_extension() {
        assert_eq!(dialect("a.mjs"), "js");
        assert_eq!(dialect("a.mts"), "ts");
        assert_eq!(dialect("a.tsx"), "tsx");
        assert_eq!(dialect("a.jsx"), "jsx");
    }
}
