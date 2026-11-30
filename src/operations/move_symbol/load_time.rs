//! What an ES module reads while it loads.
//!
//! An import cycle is harmless as long as no module of it reads another's binding while the
//! cycle loads: whichever module loads first runs its top-level code before the others have run
//! theirs, and a `const`, `let` or `class` binding read then is a TDZ `ReferenceError` (a
//! function read then may itself read one). So the question a cycle asks of each of its modules
//! is which names its top-level code reads.
//!
//! The reading is conservative: code counts as load-time unless it is provably deferred. Deferred
//! are the parameters and body of a top-level function declaration, a function or arrow that is
//! a top-level binding's whole initializer, and a class body's members, `static` ones aside. A
//! deferred body joins the load-time code as soon as the load-time code names its binding — a
//! call, a `new`, or merely passing it on — until nothing new is named. Everything else is
//! load-time, an arrow passed to a call included (`.map(x => ..)` runs it now). Import and
//! export clauses read nothing, and neither do TypeScript `interface`, `type` and `declare`
//! statements.

use super::text::{self, Before};
use crate::lexical::code_only;
use std::collections::BTreeSet;

/// The free names `source`'s module code reads while the module loads.
pub(super) fn names(path: &str, source: &str) -> BTreeSet<String> {
    let code = code_only(path, source);
    let mut scan = Scan {
        code: &code,
        deferred: Vec::new(),
        erased: Vec::new(),
    };
    if let Some(facts) = weavatrix_parse::extract_path(path, source) {
        for import in &facts.imports {
            scan.erased.push((import.span.start, import.span.end));
        }
    }
    scan.statements();
    scan.load_time()
}

/// A span of the module that does not run while it loads.
struct Deferred {
    start: usize,
    end: usize,
    /// The top-level binding whose use at load time runs it.
    owner: Option<String>,
}

struct Scan<'c> {
    code: &'c str,
    deferred: Vec<Deferred>,
    /// Spans that read nothing: import and export clauses, TypeScript declarations, and the
    /// names declarations bind.
    erased: Vec<(usize, usize)>,
}

impl Scan<'_> {
    /// Classifies every top-level statement the scan understands.
    fn statements(&mut self) {
        let code = self.code;
        let mut resume = 0_usize;
        for (offset, word) in top_words(code) {
            if offset < resume || !statement_start(code, offset) {
                continue;
            }
            let end = match word {
                "function" => self.function(offset),
                "class" => self.class(offset, None),
                "const" | "let" | "var" => self.binding(offset, word),
                "export" => self.export_clause(offset),
                "interface" | "type" | "declare" => self.declaration(offset, word),
                _ => None,
            };
            if let Some(end) = end {
                resume = end;
            }
        }
    }

    /// `function name(..) { .. }`: its parameters and body are deferred under `name`; a
    /// signature without a body (an overload) reads nothing.
    fn function(&mut self, offset: usize) -> Option<usize> {
        let code = self.code;
        let after = offset + "function".len();
        let open = after + code.get(after..)?.find(['(', '{', ';'])?;
        if !code.get(open..)?.starts_with('(') {
            return None;
        }
        let head = code.get(after..open)?;
        let name = leading_name(head.trim_start().trim_start_matches('*').trim_start())
            .map(|name| (after + head.find(name).unwrap_or_default(), name));
        if let Some((at, name)) = name {
            self.erased.push((at, at + name.len()));
        }
        let close = text::closing(code, open)?;
        match first_at_depth(code, close + 1, &['{', ';'])? {
            (at, ';') => {
                self.erased.push((offset, at + 1));
                Some(at + 1)
            }
            (brace, _) => {
                let end = text::closing(code, brace)? + 1;
                self.deferred.push(Deferred {
                    start: open,
                    end,
                    owner: name.map(|(_, name)| name.to_owned()),
                });
                Some(end)
            }
        }
    }

    /// `class Name .. { .. }`: the heritage clause and `static` members run at load time, every
    /// other member is deferred under the class's binding (`owner`, or the class's own name).
    fn class(&mut self, offset: usize, owner: Option<String>) -> Option<usize> {
        let code = self.code;
        let after = offset + "class".len();
        let rest = code.get(after..)?;
        let named = leading_name(rest.trim_start())
            .filter(|name| !matches!(*name, "extends" | "implements"))
            .map(|name| (after + (rest.len() - rest.trim_start().len()), name));
        if let Some((at, name)) = named {
            self.erased.push((at, at + name.len()));
        }
        let owner = owner.or_else(|| named.map(|(_, name)| name.to_owned()));
        let (open, _) = first_at_depth(code, after, &['{'])?;
        let close = text::closing(code, open)?;
        let mut cursor = open + 1;
        for (start, end) in static_parts(code, open, close) {
            if start > cursor {
                self.deferred.push(Deferred {
                    start: cursor,
                    end: start,
                    owner: owner.clone(),
                });
            }
            cursor = cursor.max(end);
        }
        if cursor < close {
            self.deferred.push(Deferred {
                start: cursor,
                end: close,
                owner,
            });
        }
        Some(close + 1)
    }

    /// `const name = ..`: a function, arrow or class that is the whole initializer is deferred
    /// under `name`; any other initializer runs now. Destructuring binds names that are never
    /// deferred, so it is left to the load-time code.
    fn binding(&mut self, offset: usize, keyword: &str) -> Option<usize> {
        let code = self.code;
        let after = offset + keyword.len();
        let rest = code.get(after..)?;
        let at = after + (rest.len() - rest.trim_start().len());
        let name = leading_name(code.get(at..)?)?;
        self.erased.push((at, at + name.len()));
        let equals = assignment(code, at + name.len())?;
        let rest = code.get(equals + 1..)?;
        let init = equals + 1 + (rest.len() - rest.trim_start().len());
        if leading_name(code.get(init..)?) == Some("class") {
            return self.class(init, Some(name.to_owned()));
        }
        let end = function_end(code, init)?;
        // Called, indexed or chained right away (`(() => ..)()` aside, which is no function
        // initializer): it runs now.
        let tail = code.get(end..)?.trim_start();
        if tail.starts_with(['(', '.', '[', '`']) || tail.starts_with("?.") {
            return None;
        }
        self.deferred.push(Deferred {
            start: init,
            end,
            owner: Some(name.to_owned()),
        });
        Some(end)
    }

    /// `export { a, b as c }` (with or without `from`) reads nothing.
    fn export_clause(&mut self, offset: usize) -> Option<usize> {
        let code = self.code;
        let after = offset + "export".len();
        let rest = code.get(after..)?;
        let open = after + (rest.len() - rest.trim_start().len());
        if !code.get(open..)?.starts_with('{') {
            return None;
        }
        let end = text::closing(code, open)? + 1;
        self.erased.push((offset, end));
        Some(end)
    }

    /// TypeScript's `interface X {..}`, `type X = ..` and `declare ..` describe types only.
    fn declaration(&mut self, offset: usize, word: &str) -> Option<usize> {
        let code = self.code;
        let after = offset + word.len();
        let rest = code.get(after..)?;
        let next = rest.trim_start();
        let name = leading_name(next)?;
        let past = next.get(name.len()..).unwrap_or_default().trim_start();
        let end = match word {
            "interface" => {
                let (open, _) = first_at_depth(code, after, &['{'])?;
                text::closing(code, open)? + 1
            }
            "type" if past.starts_with(['=', '<']) => type_end(code, after),
            "declare" => match first_at_depth(code, after, &['{', ';', '\n'])? {
                (open, '{') => text::closing(code, open)? + 1,
                (at, _) => at + 1,
            },
            _ => return None,
        };
        self.erased.push((offset, end));
        Some(end)
    }

    /// The names the load-time code reads: every free name outside deferred and erased spans,
    /// then the names of each deferred span whose owner those name, until none is added.
    fn load_time(&self) -> BTreeSet<String> {
        let code = self.code;
        let mut names = BTreeSet::new();
        let mut by_span: Vec<Vec<&str>> = self.deferred.iter().map(|_| Vec::new()).collect();
        for (offset, word) in text::words(code) {
            if text::before(code, offset) != Before::Other
                || self
                    .erased
                    .iter()
                    .any(|(start, end)| (*start..*end).contains(&offset))
            {
                continue;
            }
            let within = self
                .deferred
                .iter()
                .position(|span| span.start <= offset && offset < span.end);
            match within.and_then(|index| by_span.get_mut(index)) {
                Some(words) => words.push(word),
                None => {
                    names.insert(word.to_owned());
                }
            }
        }
        let mut running = vec![false; self.deferred.len()];
        loop {
            let mut grew = false;
            for (index, span) in self.deferred.iter().enumerate() {
                let started = span
                    .owner
                    .as_ref()
                    .is_some_and(|owner| names.contains(owner));
                if !started || running.get(index).copied().unwrap_or(true) {
                    continue;
                }
                if let Some(flag) = running.get_mut(index) {
                    *flag = true;
                }
                names.extend(
                    by_span
                        .get(index)
                        .into_iter()
                        .flatten()
                        .map(|word| (*word).to_owned()),
                );
                grew = true;
            }
            if !grew {
                return names;
            }
        }
    }
}

/// Identifier words of `code` outside every bracket, with their offsets.
fn top_words(code: &str) -> Vec<(usize, &str)> {
    let mut depth = 0_i64;
    let mut cursor = 0_usize;
    let mut found = Vec::new();
    for (offset, word) in text::words(code) {
        depth += bracket_balance(code.get(cursor..offset).unwrap_or_default());
        cursor = offset;
        if depth == 0 && text::before(code, offset) != Before::Member {
            found.push((offset, word));
        }
    }
    found
}

fn bracket_balance(text: &str) -> i64 {
    text.bytes()
        .map(|byte| match byte {
            b'(' | b'[' | b'{' => 1,
            b')' | b']' | b'}' => -1,
            _ => 0,
        })
        .sum()
}

/// Whether the word at `offset` starts a statement: after `;`, a brace, the start, a modifier
/// (`export`, `default`, `async`, `declare`, `abstract`) that does, or a line break that no
/// operator or expression keyword continues.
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
            "export" | "default" | "async" | "declare" | "abstract" => statement_start(code, *at),
            "return" | "yield" | "await" | "typeof" | "void" | "new" | "delete" | "in" | "of"
            | "instanceof" | "extends" | "case" | "else" | "do" => false,
            _ => line_break,
        };
    }
    line_break && !trimmed.ends_with(OPERATORS)
}

/// Characters that leave an expression open at the end of a line.
const OPERATORS: [char; 19] = [
    '=', '(', '[', ',', ':', '?', '+', '-', '*', '/', '%', '&', '|', '^', '!', '~', '<', '>', '.',
];

/// The identifier `text` starts with.
fn leading_name(text: &str) -> Option<&str> {
    let end = text
        .char_indices()
        .find(|(_, character)| {
            !(*character == '_' || *character == '$' || character.is_alphanumeric())
        })
        .map_or(text.len(), |(index, _)| index);
    let name = text.get(..end)?;
    (!name.is_empty() && !name.starts_with(|first: char| first.is_ascii_digit())).then_some(name)
}

/// The first of `wanted` at bracket depth 0 from `from` on (a closing bracket that would leave
/// the depth ends the search), with the character found.
fn first_at_depth(code: &str, from: usize, wanted: &[char]) -> Option<(usize, char)> {
    let mut depth = 0_i64;
    for (index, character) in code.get(from..)?.char_indices() {
        if depth == 0 && wanted.contains(&character) {
            return Some((from + index, character));
        }
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// The `=` that starts a declarator's initializer, past the name and any type annotation:
/// `None` when the declarator has none (`let x;`, `let x, y`, a line that ends it).
fn assignment(code: &str, from: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut depth = 0_i64;
    for (index, character) in code.get(from..)?.char_indices() {
        let at = from + index;
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '=' if depth == 0 => {
                let next = bytes.get(at + 1).copied();
                let previous = at
                    .checked_sub(1)
                    .and_then(|before| bytes.get(before))
                    .copied();
                if !matches!(next, Some(b'=' | b'>'))
                    && !matches!(previous, Some(b'=' | b'!' | b'<' | b'>'))
                {
                    return Some(at);
                }
            }
            ';' | ',' if depth == 0 => return None,
            '\n' if depth == 0 => {
                let head = code.get(from..at).unwrap_or_default().trim_end();
                let next = code.get(at..).unwrap_or_default().trim_start();
                if !head.ends_with([':', '|', '&', '<']) && !next.starts_with(['=', '|', '&', ':'])
                {
                    return None;
                }
            }
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    None
}

/// Where the function or arrow that starts at `init` ends: `function (..) {..}`, `async`
/// forms, `(..) => ..`, `x => ..`, `<T>(..) => ..`. `None` when `init` starts no function.
fn function_end(code: &str, init: usize) -> Option<usize> {
    let mut at = init;
    let rest = code.get(at..)?;
    if leading_name(rest) == Some("async") {
        let tail = rest.get("async".len()..)?;
        if tail.starts_with(char::is_whitespace) || tail.starts_with('(') {
            at += "async".len() + (tail.len() - tail.trim_start().len());
        }
    }
    let rest = code.get(at..)?;
    if leading_name(rest) == Some("function") {
        let open = at + rest.find(['(', '{', ';'])?;
        if !code.get(open..)?.starts_with('(') {
            return None;
        }
        let close = text::closing(code, open)?;
        let (brace, found) = first_at_depth(code, close + 1, &['{', ';'])?;
        return (found == '{')
            .then(|| text::closing(code, brace).map(|end| end + 1))
            .flatten();
    }
    if rest.starts_with('<') {
        at += rest.find('>')? + 1;
        let tail = code.get(at..)?;
        at += tail.len() - tail.trim_start().len();
    }
    let rest = code.get(at..)?;
    let arrow = if rest.starts_with('(') {
        let close = text::closing(code, at)?;
        arrow_after(code, close + 1)?
    } else {
        let name = leading_name(rest)?;
        let tail = rest.get(name.len()..)?;
        let gap = tail.len() - tail.trim_start().len();
        tail.trim_start()
            .starts_with("=>")
            .then_some(at + name.len() + gap)?
    };
    let body = code.get(arrow + 2..)?;
    let start = arrow + 2 + (body.len() - body.trim_start().len());
    if code.get(start..)?.starts_with('{') {
        return text::closing(code, start).map(|end| end + 1);
    }
    Some(expression_end(code, start))
}

/// The `=>` after a parameter list that ends just before `from`, past a return type
/// annotation: `None` when no arrow follows.
fn arrow_after(code: &str, from: usize) -> Option<usize> {
    let rest = code.get(from..)?;
    let trimmed = rest.trim_start();
    let at = from + (rest.len() - trimmed.len());
    if trimmed.starts_with("=>") {
        return Some(at);
    }
    if !trimmed.starts_with(':') {
        return None;
    }
    let bytes = code.as_bytes();
    let mut depth = 0_i64;
    for (index, character) in code.get(at + 1..)?.char_indices() {
        let here = at + 1 + index;
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            '=' if depth == 0 => {
                return (bytes.get(here + 1) == Some(&b'>')).then_some(here);
            }
            ';' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// Where an arrow's expression body that starts at `start` ends, read as early as it can: the
/// first `;`, `,` or line break outside brackets, or the bracket that closes around it. A body
/// read too short leaves the rest as load-time code, which only makes the reading stricter.
fn expression_end(code: &str, start: usize) -> usize {
    let mut depth = 0_i64;
    for (index, character) in code.get(start..).unwrap_or_default().char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return start + index;
                }
            }
            ';' | ',' | '\n' if depth == 0 => return start + index,
            _ => {}
        }
    }
    code.len()
}

/// Where a `type X = ..` alias ends: its `;`, or the line break no `|`, `&`, `=` or `,`
/// continues. Read short, the rest counts as load-time code, which is only stricter.
fn type_end(code: &str, from: usize) -> usize {
    let mut depth = 0_i64;
    for (index, character) in code.get(from..).unwrap_or_default().char_indices() {
        let at = from + index;
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return at;
                }
            }
            ';' if depth == 0 => return at + 1,
            '\n' if depth == 0 => {
                let head = code.get(from..at).unwrap_or_default().trim_end();
                let next = code.get(at..).unwrap_or_default().trim_start();
                if !head.ends_with(['=', '|', '&', ',']) && !next.starts_with(['|', '&']) {
                    return at;
                }
            }
            _ => {}
        }
    }
    code.len()
}

/// The spans of a class body (`open`..`close`, its braces) that run when the class is defined:
/// decorators, computed keys, `static { .. }` blocks and `static` field initializers. A
/// `static` method runs only when called, so it stays with the deferred members.
fn static_parts(code: &str, open: usize, close: usize) -> Vec<(usize, usize)> {
    let bytes = code.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0_i64;
    let mut at = open + 1;
    while at < close {
        let byte = bytes.get(at).copied().unwrap_or_default();
        if depth == 0 {
            let part = match byte {
                b'@' => Some((at, decorator_end(code, at))),
                b'[' if member_start(code, open, at) => {
                    text::closing(code, at).map(|end| (at, end + 1))
                }
                b's' if word_at(code, at, "static") => Some((at, static_end(code, at, close))),
                _ => None,
            };
            if let Some((start, end)) = part.filter(|(_, end)| *end > at) {
                parts.push((start, end.min(close)));
                at = end;
                continue;
            }
        }
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        at += 1;
    }
    parts
}

/// Whether a class member starts at `at` (the body opening at `open`): after the brace, a `;`,
/// a member's closing brace, a modifier, or a line break that no operator leaves open. A `[`
/// there is a computed key, not an array literal in an initializer.
fn member_start(code: &str, open: usize, at: usize) -> bool {
    let head = code.get(open + 1..at).unwrap_or_default();
    let trimmed = head.trim_end();
    if trimmed.is_empty() || trimmed.ends_with([';', '{', '}']) {
        return true;
    }
    let modifier = text::words(trimmed)
        .last()
        .filter(|(start, word)| start + word.len() == trimmed.len())
        .is_some_and(|(_, word)| {
            matches!(
                *word,
                "static" | "async" | "get" | "set" | "readonly" | "override" | "accessor"
            )
        });
    let line_break = head
        .get(trimmed.len()..)
        .is_some_and(|gap| gap.contains('\n'));
    modifier || (line_break && !trimmed.ends_with(OPERATORS))
}

/// Whether the word `word` starts at `at` (not inside a longer identifier or a member).
fn word_at(code: &str, at: usize, word: &str) -> bool {
    let part = |byte: Option<u8>| {
        byte.is_some_and(|byte| byte == b'_' || byte == b'$' || byte.is_ascii_alphanumeric())
    };
    let bytes = code.as_bytes();
    code.get(at..).is_some_and(|rest| rest.starts_with(word))
        && !part(
            at.checked_sub(1)
                .and_then(|before| bytes.get(before))
                .copied(),
        )
        && at.checked_sub(1).and_then(|before| bytes.get(before)) != Some(&b'.')
        && !part(bytes.get(at + word.len()).copied())
}

/// The end of a decorator that starts at `at`: `@name`, `@a.b`, `@factory(..)`.
fn decorator_end(code: &str, at: usize) -> usize {
    let mut end = at + 1;
    let bytes = code.as_bytes();
    while bytes.get(end).is_some_and(|byte| {
        *byte == b'_' || *byte == b'$' || *byte == b'.' || byte.is_ascii_alphanumeric()
    }) {
        end += 1;
    }
    if bytes.get(end) == Some(&b'(') {
        return text::closing(code, end).map_or(end, |close| close + 1);
    }
    end
}

/// The end of the `static` member that starts at `at`: a `static { .. }` block through its
/// brace; a static method nowhere (it is deferred, so the span is empty); a static field
/// through its `;`, or the line break that nothing continues, read long rather than short.
fn static_end(code: &str, at: usize, close: usize) -> usize {
    let after = at + "static".len();
    let rest = code.get(after..).unwrap_or_default();
    let next = after + (rest.len() - rest.trim_start().len());
    if code.get(next..).is_some_and(|tail| tail.starts_with('{')) {
        return text::closing(code, next).map_or(close, |end| end + 1);
    }
    if static_method(code, next) {
        return at;
    }
    let mut depth = 0_i64;
    for (index, character) in code.get(after..close).unwrap_or_default().char_indices() {
        let here = after + index;
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ';' if depth == 0 => return here + 1,
            '\n' if depth == 0 => {
                let head = code.get(after..here).unwrap_or_default().trim_end();
                let tail = code.get(here..close).unwrap_or_default().trim_start();
                let open = head.ends_with(OPERATORS) || head.ends_with("static");
                let continued = tail.starts_with(OPERATORS) || tail.starts_with('`');
                if !open && !continued {
                    return here;
                }
            }
            _ => {}
        }
    }
    close
}

/// Whether the member after `static` (from `at`) is a method: its name, past modifiers, is
/// followed by `(` or a generic `<`.
fn static_method(code: &str, mut at: usize) -> bool {
    loop {
        let rest = code.get(at..).unwrap_or_default();
        let trimmed = rest.trim_start_matches(|character: char| {
            character.is_whitespace() || character == '*' || character == '#'
        });
        at += rest.len() - trimmed.len();
        if trimmed.starts_with('[') {
            let Some(close) = text::closing(code, at) else {
                return false;
            };
            let tail = code.get(close + 1..).unwrap_or_default().trim_start();
            return tail.starts_with(['(', '<']);
        }
        let Some(name) = leading_name(trimmed) else {
            return false;
        };
        let tail = trimmed.get(name.len()..).unwrap_or_default().trim_start();
        let modifier = matches!(
            name,
            "async"
                | "get"
                | "set"
                | "readonly"
                | "override"
                | "accessor"
                | "declare"
                | "public"
                | "private"
                | "protected"
                | "abstract"
        ) && !tail.starts_with(['(', '<', '=', ':', ';', '?', '!']);
        if !modifier {
            return tail.starts_with(['(', '<']);
        }
        at += name.len();
    }
}

#[cfg(test)]
mod tests {
    use super::names;

    fn read(source: &str) -> Vec<String> {
        names("src/m.ts", source).into_iter().collect()
    }

    fn reads(source: &str, name: &str) -> bool {
        names("src/m.ts", source).contains(name)
    }

    #[test]
    fn top_level_initializers_and_calls_read_at_load_time() {
        assert!(reads(
            "import { f } from './b';\nexport const X = f() * 2;\n",
            "f"
        ));
        assert!(reads("import { S } from './b';\nconsole.log(S);\n", "S"));
        assert!(reads(
            "import { B } from './b';\nexport class K extends B {}\n",
            "B"
        ));
        assert!(reads(
            "import { S } from './b';\nexport const xs = [1].map((x) => x * S);\n",
            "S"
        ));
        assert!(reads("import { S } from './b';\nexport default S;\n", "S"));
        assert!(reads(
            "import { S } from './b';\nconst v = (() => S)();\n",
            "S"
        ));
        assert!(reads(
            "import { S } from './b';\nconst v = function () { return S; }();\n",
            "S"
        ));
    }

    #[test]
    fn function_bodies_and_class_members_are_deferred() {
        for source in [
            "import { S } from './b';\nexport function f() {\n  return S;\n}\n",
            "import { S } from './b';\nexport const f = () => S;\n",
            "import { S } from './b';\nexport const f = (x: number): number => x + S;\n",
            "import { S } from './b';\nexport const f = async function (x = S) { return x; };\n",
            "import { S } from './b';\nexport function f(x = S) {}\n",
            "import { S } from './b';\nexport class K {\n  v = S;\n  m() { return S; }\n  static n() { return S; }\n}\n",
            "import { S } from './b';\nexport const K = class {\n  m() { return S; }\n};\n",
            "import type { S } from './b';\nexport interface I { s: S }\nexport type T = S | null;\n",
        ] {
            assert!(!reads(source, "S"), "{source}: {:?}", read(source));
        }
    }

    #[test]
    fn a_deferred_body_runs_once_its_binding_is_used_at_load_time() {
        let source = "import { S } from './b';\nfunction g() { return S; }\nfunction h() { return g(); }\nexport const X = h();\n";
        assert!(reads(source, "S"));
        let class = "import { S } from './b';\nclass K { v = S; }\nexport const k = new K();\n";
        assert!(reads(class, "S"));
        let unused =
            "import { S } from './b';\nfunction g() { return S; }\nfunction h() { return g(); }\n";
        assert!(!reads(unused, "S"));
    }

    #[test]
    fn static_members_and_decorators_run_when_the_class_is_defined() {
        for source in [
            "import { S } from './b';\nclass K {\n  static v = S;\n}\n",
            "import { S } from './b';\nclass K {\n  static {\n    console.log(S);\n  }\n}\n",
            "import { S } from './b';\nclass K {\n  static v =\n    S;\n  m() {}\n}\n",
            "import { S } from './b';\nclass K {\n  [S] = 1;\n}\n",
            "import { dec } from './b';\nclass K {\n  @dec m() {}\n}\n",
        ] {
            let name = if source.contains("dec") { "dec" } else { "S" };
            assert!(reads(source, name), "{source}: {:?}", read(source));
        }
    }

    #[test]
    fn crlf_and_semicolon_free_modules_read_the_same() {
        let lf =
            "import { S } from './b'\nexport function f() {\n  return S\n}\nexport const X = f()\n";
        assert!(reads(lf, "S"));
        assert!(reads(&lf.replace('\n', "\r\n"), "S"));
        let lazy = "import { S } from './b'\nexport function f() {\n  return S\n}\n";
        assert!(!reads(&lazy.replace('\n', "\r\n"), "S"));
    }
}
