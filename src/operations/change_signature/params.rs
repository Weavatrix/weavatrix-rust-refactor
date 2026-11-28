//! The declaration whose signature changes: its parameter list, receiver, owner and body.

use super::source::{Family, Source};
use crate::operations::name_net::bare_name;
use crate::operations::signature::List;
use blazingly_json::{Value, json};
use weavatrix_graph::{Node, NodeIndex};
use weavatrix_rust::{EdgeKind, NodeKind, RepositoryState};

/// How a method receives the object it is called on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Receiver {
    /// A free function, a static method, or a method of an object literal.
    None,
    /// `self` / `&self` / `&mut self` (Rust) or an instance method's `self` (Python): passed by
    /// the call syntax in `x.m(a)`, and as the first argument in `T::m(x, a)` / `T.m(x, a)`.
    Instance,
    /// A Python `@classmethod`: `cls` is passed implicitly by every call form.
    Class,
}

/// One declared parameter.
#[derive(Debug)]
pub(super) struct Param {
    pub text: String,
    /// Every name the parameter binds (one, or several for a destructuring pattern).
    pub names: Vec<String>,
    /// `...rest`, `*args`, `**kwargs`, or a Python `*` / `/` marker.
    pub variadic: bool,
    /// A TypeScript parameter property (`private x: number`), which is also a class field.
    pub property: bool,
    /// Has a default, or is optional (`x?: T`).
    pub optional: bool,
}

/// The type or object a method belongs to.
pub(super) struct Owner {
    pub index: NodeIndex,
    pub label: String,
    pub file: String,
    /// Where the graph places its declaration (1-based line and byte column).
    pub line: u32,
    pub column: u32,
}

/// The declaration, read from the graph and its file.
pub(super) struct Declaration {
    pub id: String,
    pub index: NodeIndex,
    pub name: String,
    pub path: String,
    pub line: u32,
    pub source: Source,
    /// The declaring identifier's byte range.
    pub ident: (usize, usize),
    pub list: List,
    pub params: Vec<Param>,
    pub receiver: Receiver,
    pub owner: Option<Owner>,
    pub is_method: bool,
    /// The body's bytes, when its extent is proven.
    pub body: Option<(usize, usize)>,
}

fn refuse(status: &str, reason: impl Into<String>) -> Value {
    json!({"status": status, "operation": "change_signature", "reason": reason.into()})
}

impl Declaration {
    /// Reads the declaration behind graph node `index`, or the refusal that explains why its
    /// signature cannot be changed safely.
    pub(super) fn read(
        state: &RepositoryState,
        index: NodeIndex,
        node: &Node,
    ) -> Result<Self, Value> {
        let name = bare_name(&node.label).to_owned();
        let Some(span) = node.span.as_ref() else {
            return Err(crate::operations::not_found(
                state.graph(),
                node.id.as_str(),
            ));
        };
        let path = span.file.replace('\\', "/");
        let Some(family) = Family::of(&path) else {
            return Err(refuse(
                "NOT_SUPPORTED",
                format!(
                    "{path}: change_signature rewrites JavaScript/TypeScript, Python and Rust call \
                     sites only; calls in this language (overloads, named or default arguments) \
                     are not rewritten safely, so nothing was planned"
                ),
            ));
        };
        let Some(source) = Source::open(state.root(), &path) else {
            return Err(json!({
                "status": "SOURCE_UNAVAILABLE",
                "reason": format!("{path} could not be read"),
            }));
        };
        if is_implicitly_called(family, &name) {
            return Err(refuse(
                "NOT_SUPPORTED",
                format!(
                    "`{name}` is called implicitly (a constructor or a special method), so its \
                     call sites do not name it and cannot be found or rewritten"
                ),
            ));
        }
        let Some(name_token) = declaring_token(&source, &name, span.start.line, span.start.column)
        else {
            return Err(crate::operations::stale_graph(&path));
        };
        fixed_signature(&source, &name, name_token)?;
        let Some((list, arrow)) = parameter_list(&source, name_token)? else {
            return Err(json!({
                "status": "NOT_A_SYMBOL",
                "reason": format!(
                    "no parameter list was found for {name} at {path}:{}; a signature can only be \
                     changed on something that declares one",
                    span.start.line
                ),
            }));
        };
        let owner = owner_of(state, index);
        let is_method = node.kind == NodeKind::Method || owner.is_some();
        let params = list
            .items
            .iter()
            .map(|item| param(family, &item.text))
            .collect::<Vec<_>>();
        let leading = crate::declaration::locate(&source.text, &path, &name, span.start.line)
            .map(|range| source.text[range.leading..range.start].to_owned())
            .unwrap_or_default();
        let receiver = receiver(family, is_method, &params, &leading);
        let body = if arrow {
            arrow_body(&source, &list)
        } else {
            body_of(&source, &path, &name, span.start.line)
        };
        let token = &source.code[name_token];
        let ident = (token.start, token.end);
        Ok(Self {
            id: node.id.as_str().to_owned(),
            index,
            name,
            path,
            line: span.start.line,
            source,
            ident,
            list,
            params,
            receiver,
            owner,
            is_method,
            body,
        })
    }

    pub(super) fn family(&self) -> Family {
        self.source.family
    }
}

/// Constructors and special methods: their callers never spell the name.
fn is_implicitly_called(family: Family, name: &str) -> bool {
    match family {
        Family::Script => name == "constructor",
        Family::Python => name.len() > 4 && name.starts_with("__") && name.ends_with("__"),
        Family::Rust => matches!(name, "drop" | "deref" | "deref_mut" | "fmt"),
    }
}

/// The code token of the declaring identifier: the first `name` at or after the graph's
/// position on that line.
fn declaring_token(source: &Source, name: &str, line: u32, column: u32) -> Option<usize> {
    let from = source.offset(line, column)?;
    let next_line = source.offset(line + 1, 1).unwrap_or(source.text.len());
    let first = source.code.partition_point(|token| token.start < from);
    (first..source.code.len())
        .take_while(|index| source.code[*index].start < next_line)
        .find(|index| source.is_identifier(*index) && source.text_of(*index) == name)
}

/// The declared parameter list, and whether it belongs to an arrow function or function
/// expression bound to the name (`const f = (a) => ...`). A binding whose type annotation fixes
/// the call signature (`const f: (a: A) => R = (a) => ...`) is refused: the annotation is what
/// callers are checked against, and it is not rewritten.
fn parameter_list(source: &Source, name: usize) -> Result<Option<(List, bool)>, Value> {
    if let Some(list) = source.list_after(name) {
        return Ok(Some((list, false)));
    }
    if source.family != Family::Script {
        return Ok(None);
    }
    // `name = ...` or `name: Type = ...`, then `async`?, then `function`? or `(`.
    let mut at = name + 1;
    let annotated = source.is(at, ":");
    if annotated {
        let mut depth = 0_i32;
        while at < source.code.len() && at < name + 100 {
            match source.text_of(at) {
                "(" | "[" | "{" | "<" => depth += 1,
                ")" | "]" | "}" | ">" => depth -= 1,
                "=" if depth == 0 => break,
                ";" => return Ok(None),
                _ => {}
            }
            at += 1;
        }
    }
    let Some(found) = bound_function(source, at) else {
        return Ok(None);
    };
    if annotated {
        return Err(refuse(
            "NOT_SUPPORTED",
            format!(
                "`{}` has a type annotation that fixes its call signature; the function and its \
                 calls would change while the annotation callers are checked against would not",
                source.text_of(name)
            ),
        ));
    }
    Ok(Some(found))
}

/// The list of the arrow function or function expression after the `=` at `at`.
fn bound_function(source: &Source, mut at: usize) -> Option<(List, bool)> {
    if !source.is(at, "=") {
        return None;
    }
    at += 1;
    if source.is(at, "async") {
        at += 1;
    }
    let function = source.is(at, "function");
    if function {
        at += 1;
        if source.is(at, "*") {
            at += 1;
        }
        if source.is_identifier(at) && !source.is(at, "(") {
            at += 1;
        }
    }
    // The list is read as if the token before it were the name.
    let list = source.list_after(at - 1)?;
    let close = source
        .code
        .partition_point(|token| token.start < list.close);
    let after = source.text_of(close + 1);
    (function || after == "=>" || after == ":").then_some((list, !function))
}

/// Refuses a declaration whose signature something else fixes: a JavaScript accessor (read as a
/// property, never called) or a Rust trait method (the trait and every implementation share it).
fn fixed_signature(source: &Source, name: &str, name_token: usize) -> Result<(), Value> {
    if source.family == Family::Script
        && matches!(source.text_of(name_token.wrapping_sub(1)), "get" | "set")
        && source.opens_call(name_token)
    {
        return Err(refuse(
            "NOT_SUPPORTED",
            format!("`{name}` is an accessor; it is read as a property, never called"),
        ));
    }
    if source.family == Family::Rust
        && let Some(context) = rust_trait_context(source, name_token)
    {
        return Err(refuse(
            "NOT_SUPPORTED",
            format!(
                "`{name}` is declared in {context}; the trait fixes its signature, so the trait \
                 and every implementation of it would have to change together, and they are not \
                 rewritten"
            ),
        ));
    }
    Ok(())
}

/// `Some` when the Rust item named at code token `name` sits directly in a `trait` block or in an
/// `impl Trait for Type` block, read back from the block's `{` to the keyword that opened it.
/// A `for<'a>` bound in a `where` clause also reads as a trait implementation, which only ever
/// refuses an inherent method, never plans a trait one.
fn rust_trait_context(source: &Source, name: usize) -> Option<&'static str> {
    let open = source.enclosing(name)?;
    if !source.is(open, "{") {
        return None;
    }
    let mut depth = 0_i32;
    let mut trait_impl = false;
    for at in (0..open).rev() {
        match source.text_of(at) {
            ")" | "]" | ">" => depth += 1,
            "(" | "[" | "<" => depth -= 1,
            "for" if depth == 0 => trait_impl = true,
            "impl" if depth == 0 => return trait_impl.then_some("a trait implementation"),
            "trait" if depth == 0 => return Some("a trait"),
            ";" | "{" | "}" => return None,
            _ => {}
        }
    }
    None
}

/// The method edge's source, when this declaration is a member of a type or object.
fn owner_of(state: &RepositoryState, index: NodeIndex) -> Option<Owner> {
    let graph = state.graph();
    let edge = graph
        .incoming_at(index)
        .find(|edge| edge.kind == EdgeKind::Method)?;
    let owner_index = graph.node_index(edge.source.as_str())?;
    let owner = graph.node_at(owner_index)?;
    let span = owner.span.as_ref()?;
    Some(Owner {
        index: owner_index,
        label: bare_name(&owner.label).to_owned(),
        file: span.file.replace('\\', "/"),
        line: span.start.line,
        column: span.start.column,
    })
}

const MODIFIERS: [&str; 6] = [
    "public",
    "private",
    "protected",
    "readonly",
    "override",
    "declare",
];
const PATTERN_WORDS: [&str; 4] = ["mut", "ref", "self", "this"];

/// Splits off the part of a parameter before the first top-level `:` or `=`, and says whether
/// a top-level `=` (a default) appears at all. `::`, `=>`, `==` and comparisons are not split on.
fn pattern_part(text: &str) -> (&str, bool) {
    let bytes = text.as_bytes();
    let mut depth = 0_i32;
    let mut split: Option<usize> = None;
    let mut defaulted = false;
    for (index, &byte) in bytes.iter().enumerate() {
        let next = bytes.get(index + 1).copied();
        let previous = index.checked_sub(1).and_then(|at| bytes.get(at)).copied();
        match byte {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'>' if previous != Some(b'=') && previous != Some(b'-') => depth -= 1,
            b':' if depth == 0 && next != Some(b':') && previous != Some(b':') => {
                split.get_or_insert(index);
            }
            b'=' if depth == 0
                && !matches!(next, Some(b'>' | b'='))
                && !matches!(previous, Some(b'=' | b'!' | b'<' | b'>')) =>
            {
                defaulted = true;
                split.get_or_insert(index);
            }
            _ => {}
        }
    }
    (split.map_or(text, |at| &text[..at]), defaulted)
}

/// The identifiers a pattern binds, without modifiers.
fn identifiers(pattern: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut current = String::new();
    for character in pattern.chars().chain(std::iter::once(' ')) {
        if character.is_alphanumeric() || character == '_' || character == '$' {
            current.push(character);
        } else if !current.is_empty() {
            let word = std::mem::take(&mut current);
            let keyword =
                MODIFIERS.contains(&word.as_str()) || PATTERN_WORDS.contains(&word.as_str());
            let numeric = word
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_digit());
            if !keyword && !numeric && word != "_" {
                found.push(word);
            }
        }
    }
    found
}

fn param(family: Family, text: &str) -> Param {
    let trimmed = text.trim();
    let variadic = trimmed.starts_with("...")
        || trimmed.starts_with('*')
        || (family == Family::Python && trimmed == "/");
    let property = family == Family::Script
        && trimmed
            .split_whitespace()
            .next()
            .is_some_and(|word| MODIFIERS.contains(&word));
    let (pattern, defaulted) = pattern_part(trimmed.trim_start_matches(['.', '*']));
    let optional = defaulted || pattern.trim_end().ends_with('?');
    Param {
        text: trimmed.to_owned(),
        names: identifiers(pattern.trim_end_matches('?')),
        variadic,
        property,
        optional,
    }
}

fn receiver(family: Family, is_method: bool, params: &[Param], leading: &str) -> Receiver {
    let Some(first) = params.first() else {
        return Receiver::None;
    };
    match family {
        Family::Rust => {
            // `self`, `mut self`, `&self`, `&'a mut self`, `self: Box<Self>`.
            let head = first
                .text
                .split(|character: char| character.is_whitespace() || character == '&')
                .find(|word| !word.is_empty() && *word != "mut" && !word.starts_with('\''));
            if head.is_some_and(|word| word == "self" || word.starts_with("self:")) {
                Receiver::Instance
            } else {
                Receiver::None
            }
        }
        Family::Python if is_method => {
            if leading.contains("@staticmethod") {
                Receiver::None
            } else if leading.contains("@classmethod") {
                Receiver::Class
            } else {
                Receiver::Instance
            }
        }
        Family::Python | Family::Script => Receiver::None,
    }
}

/// The body of a declaration with a brace or indented body, when its extent is proven.
fn body_of(source: &Source, path: &str, name: &str, line: u32) -> Option<(usize, usize)> {
    let range = crate::declaration::locate(&source.text, path, name, line)?;
    crate::declaration::body_range(&source.text, path, &range)
}

/// An arrow function's body: a braced block, or the expression up to the end of the statement.
///
/// The expression is over-read rather than under-read: it runs to a `;`, a bracket that closes
/// an enclosing one, or a new top-level statement. Reading too far can only find a use that is
/// not there (a refusal); reading too little could miss one.
fn arrow_body(source: &Source, list: &List) -> Option<(usize, usize)> {
    let close = source
        .code
        .partition_point(|token| token.start < list.close);
    let mut at = close + 1;
    let mut depth = 0_i32;
    while at < source.code.len() {
        match source.text_of(at) {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            "=>" if depth == 0 => break,
            ";" if depth == 0 => return None,
            _ => {}
        }
        at += 1;
    }
    let arrow = at;
    if !source.is(arrow, "=>") {
        return None;
    }
    let first = arrow + 1;
    if source.is(first, "{") {
        let end = source.closing(first)?;
        return Some((source.code[first].end, source.code[end].start));
    }
    let start = source.code.get(first)?.start;
    let mut depth = 0_i32;
    let mut end = source.code.get(first)?.end;
    for index in first..source.code.len() {
        let token = &source.code[index];
        let text = token.text(&source.text);
        match text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth -= 1;
                if depth < 0 {
                    break;
                }
            }
            ";" | "," if depth == 0 => break,
            _ => {}
        }
        if depth == 0
            && index > first
            && token.start == source.line_start(token.start)
            && matches!(
                text,
                "export"
                    | "const"
                    | "let"
                    | "var"
                    | "function"
                    | "class"
                    | "import"
                    | "type"
                    | "interface"
            )
        {
            break;
        }
        end = token.end;
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::{Family, identifiers, param};

    #[test]
    fn a_parameter_binds_the_names_of_its_pattern_only() {
        assert_eq!(identifiers("{ a, b }"), ["a", "b"]);
        assert_eq!(identifiers("mut value"), ["value"]);
        assert_eq!(identifiers("private readonly x"), ["x"]);
        let typed = param(Family::Script, "legacy: number = 0");
        assert_eq!(typed.names, ["legacy"]);
        assert!(typed.optional && !typed.variadic);
        let rest = param(Family::Script, "...rest: number[]");
        assert!(rest.variadic);
        assert_eq!(rest.names, ["rest"]);
        let keyword = param(Family::Python, "**kwargs");
        assert!(keyword.variadic);
        assert!(param(Family::Script, "private x: number").property);
        assert!(param(Family::Script, "x?: number").optional);
    }
}
