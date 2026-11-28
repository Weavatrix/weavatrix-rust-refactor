//! Which binding of a name is in effect where it is used.
//!
//! A receiver proves its type, and a bare call proves it names the declaration, only through the
//! binding that use actually sees. So every occurrence of the name in the file is read as either
//! a certain read, which binds nothing, or a binding: a declaration, a parameter, a pattern, an
//! import, an assignment. Each binding carries the region it may be visible in, over-approximated.
//! A binding that can prove something (a typed declaration, an import, the declaration itself)
//! also carries the region it is surely visible in, under-approximated.
//!
//! A use resolves to a binding only when that binding surely covers it, was made before it, and
//! every other binding that may cover it was made outside it, so the proven one shadows them. An
//! assignment (or a JavaScript `var`) can rebind the variable another binding introduced, so it
//! is never shadowed. Anything else resolves to nothing proven.
//!
//! Reading an occurrence as a binding when it is a read only loses a proof; the reverse would
//! prove a wrong call. So a "certain read" is recognised only in positions no binding can take.

use super::imports::{self, ImportLine};
use super::source::{Family, Source};

/// A function or method declared in a file, by its proven byte range.
#[derive(Clone)]
pub(super) struct Function {
    pub start: usize,
    pub end: usize,
    pub id: String,
}

/// The innermost function whose range holds `offset`.
pub(super) fn innermost(functions: &[Function], offset: usize) -> Option<&Function> {
    functions
        .iter()
        .filter(|function| function.start <= offset && offset < function.end)
        .min_by_key(|function| function.end - function.start)
}

/// What a binding binds the name to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A value of type `ty`, the type named at code token `token`: `new T()`, `T()`, `T { .. }`,
    /// `: T`.
    Typed { ty: String, token: usize },
    /// A value whose type is not proven.
    Untyped,
    /// An import or `use`.
    Import(Imported),
    /// One of the declarations the caller named (the declaration itself, its owner).
    Declared,
}

/// What an import binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Imported {
    /// The repository file the statement imports, when the graph resolved it.
    pub target: Option<String>,
    /// The name it imports, or `None` for a whole module.
    pub name: Option<String>,
    /// Python: the module text of the statement.
    pub module: Option<String>,
    /// A `CommonJS` `require`.
    pub required: bool,
}

/// One binding of the name.
pub(super) struct Binding {
    /// Byte offset of the binding token.
    pub at: usize,
    over: (usize, usize),
    under: Option<(usize, usize)>,
    pub kind: Kind,
    /// An assignment or a `var`: it may rebind a variable another binding introduced.
    rebinds: bool,
}

/// What a use resolves to.
pub(super) enum Resolution<'a> {
    /// No binding of the name may be visible here.
    Free,
    /// More than one may be, or none surely is.
    Unknown,
    /// This one surely is, and shadows every other that may be.
    To(&'a Binding),
}

/// Every binding of one name in one file.
pub(super) struct Bindings(Vec<Binding>);

impl Bindings {
    /// The bindings that may be visible at byte `use_at`.
    pub(super) fn candidates(&self, use_at: usize) -> impl Iterator<Item = &Binding> {
        self.0
            .iter()
            .filter(move |binding| binding.at != use_at && within(use_at, Some(binding.over)))
    }

    pub(super) fn resolve(&self, use_at: usize) -> Resolution<'_> {
        let candidates = self.candidates(use_at).collect::<Vec<_>>();
        if candidates.is_empty() {
            return Resolution::Free;
        }
        let proven = candidates
            .iter()
            .filter(|binding| binding.at < use_at && within(use_at, binding.under))
            .filter(|binding| {
                candidates.iter().all(|other| {
                    std::ptr::eq(*other, **binding)
                        || (!other.rebinds && !within(other.at, binding.under))
                })
            })
            .collect::<Vec<_>>();
        match proven.as_slice() {
            [only] => Resolution::To(only),
            _ => Resolution::Unknown,
        }
    }
}

fn within(offset: usize, region: Option<(usize, usize)>) -> bool {
    region.is_some_and(|(start, end)| start <= offset && offset < end)
}

/// What the analysis of one file needs besides the file.
pub(super) struct Context<'a> {
    pub source: &'a Source,
    pub functions: &'a [Function],
    /// The graph's import statements of this file.
    pub imports: &'a [ImportLine],
    /// Byte offsets of the tokens that declare what the caller named.
    pub own: &'a [usize],
}

/// Every binding of `name` in the context's file.
pub(super) fn bindings(context: &Context, name: &str) -> Bindings {
    let source = context.source;
    let mut found = (0..source.code.len())
        .filter(|index| source.is_identifier(*index) && source.text_of(*index) == name)
        .filter_map(|index| binding(context, index))
        .collect::<Vec<_>>();
    // A `with (object)` statement makes every name in its body a possible property lookup.
    if source.family == Family::Script
        && (0..source.code.len()).any(|index| source.is(index, "with") && source.is(index + 1, "("))
    {
        found.push(rebinding(source, 0));
    }
    Bindings(found)
}

fn whole(source: &Source) -> (usize, usize) {
    (0, source.text.len() + 1)
}

fn rebinding(source: &Source, at: usize) -> Binding {
    Binding {
        at,
        over: whole(source),
        under: None,
        kind: Kind::Untyped,
        rebinds: true,
    }
}

fn text_before(source: &Source, index: usize, back: usize) -> &str {
    index.checked_sub(back).map_or("", |at| source.text_of(at))
}

/// The byte range from the bracket that encloses `index` to its end, or the whole file.
fn enclosing_end(source: &Source, index: usize) -> usize {
    source
        .enclosing(index)
        .and_then(|open| source.closing(open))
        .map_or(source.text.len() + 1, |close| source.code[close].end)
}

/// The innermost `{ .. }` around `index` (skipping `(` and `[`), or the whole file.
fn block_of(source: &Source, index: usize) -> (usize, usize) {
    let mut open = source.enclosing(index);
    while let Some(at) = open {
        if source.is(at, "{") {
            let end = source
                .closing(at)
                .map_or(source.text.len() + 1, |close| source.code[close].end);
            return (source.code[at].start, end);
        }
        open = source.enclosing(at);
    }
    whole(source)
}

/// The innermost graph function holding `at`, or the whole file.
fn function_or_whole(context: &Context, at: usize) -> (usize, usize) {
    innermost(context.functions, at).map_or(whole(context.source), |function| {
        (function.start, function.end)
    })
}

fn binding(context: &Context, index: usize) -> Option<Binding> {
    let source = context.source;
    let at = source.code[index].start;
    if let Some(specifier) = imports::specifier(source, index) {
        return specifier
            .binds
            .then(|| import_binding(context, index, specifier));
    }
    if index > 0 && matches!(source.text_of(index - 1), "." | "?." | "::") {
        return None;
    }
    if context.own.contains(&at) {
        let under = if source.family == Family::Python {
            python_statement_scope(context, index)
        } else {
            block_of(source, index)
        };
        return Some(Binding {
            at,
            over: whole(source),
            under: Some(under),
            kind: Kind::Declared,
            rebinds: false,
        });
    }
    if certain_read(source, index) {
        return None;
    }
    match source.family {
        Family::Script => script(context, index),
        Family::Python => python(context, index),
        Family::Rust => rust(context, index),
    }
}

fn import_binding(context: &Context, index: usize, specifier: imports::Specifier) -> Binding {
    let source = context.source;
    let at = source.code[index].start;
    let line = source.line_of(at);
    let target = context
        .imports
        .iter()
        .find(|import| (import.first..=import.last).contains(&line))
        .and_then(|import| import.target.clone());
    let under = match source.family {
        Family::Python => python_statement_scope(context, specifier.statement),
        _ => block_of(source, specifier.statement),
    };
    Binding {
        at,
        over: whole(source),
        under: Some(under),
        kind: Kind::Import(Imported {
            target,
            name: specifier.imported,
            module: specifier.module,
            required: specifier.required,
        }),
        rebinds: false,
    }
}

const SCRIPT_NOT_CALLED: [&str; 22] = [
    "if",
    "while",
    "for",
    "switch",
    "catch",
    "with",
    "return",
    "typeof",
    "void",
    "delete",
    "await",
    "yield",
    "in",
    "of",
    "case",
    "do",
    "else",
    "throw",
    "function",
    "async",
    "instanceof",
    "new",
];
const PYTHON_NOT_CALLED: [&str; 22] = [
    "if", "elif", "while", "for", "in", "not", "and", "or", "return", "yield", "with", "assert",
    "del", "lambda", "except", "is", "await", "else", "from", "import", "match", "case",
];
const RUST_NOT_CALLED: [&str; 20] = [
    "if", "while", "for", "match", "in", "return", "let", "fn", "loop", "as", "mut", "ref", "move",
    "else", "break", "impl", "where", "dyn", "unsafe", "await",
];
const DECLARING: [&str; 16] = [
    "function",
    "def",
    "fn",
    "class",
    "struct",
    "enum",
    "trait",
    "union",
    "type",
    "interface",
    "let",
    "const",
    "var",
    "mod",
    "macro_rules",
    "*",
];

/// Whether the `(` at `open` starts call arguments, which are expressions and never binding
/// targets.
fn is_call(source: &Source, open: usize) -> bool {
    let Some(callee) = open.checked_sub(1) else {
        return false;
    };
    let before = source.text_of(callee);
    let two_before = text_before(source, open, 2);
    let named = source.is_identifier(callee);
    match source.family {
        Family::Script => {
            !is_parameter_list(source, open)
                && ((named && !SCRIPT_NOT_CALLED.contains(&before) && two_before != "function")
                    || matches!(before, ")" | "]" | "?." | ">"))
        }
        Family::Python => {
            // A new line outside brackets ends the statement: `(a, b) = pair` after `f(x)`.
            (same_line(source, callee, open) || source.enclosing(open).is_some())
                && ((named
                    && !PYTHON_NOT_CALLED.contains(&before)
                    && !matches!(two_before, "def" | "class"))
                    || matches!(before, ")" | "]"))
        }
        Family::Rust => {
            before == "!"
                || (named
                    && !RUST_NOT_CALLED.contains(&before)
                    && two_before != "fn"
                    && (two_before == "." || !before.chars().any(char::is_uppercase)))
        }
    }
}

/// Whether the `(` at `open` starts a parameter list (JavaScript/TypeScript, Python `def`, Rust
/// `fn`), including a `catch` clause.
fn is_parameter_list(source: &Source, open: usize) -> bool {
    let before = text_before(source, open, 1);
    let two_before = text_before(source, open, 2);
    match source.family {
        Family::Script => {
            if before == "catch" || before == "function" || two_before == "function" {
                return true;
            }
            // A statement header's `)` is followed by its body, which is not a function's.
            if matches!(before, "if" | "while" | "for" | "switch" | "with") {
                return false;
            }
            source
                .closing(open)
                .is_some_and(|close| matches!(source.text_of(close + 1), "=>" | "{" | ":"))
        }
        Family::Python => two_before == "def",
        Family::Rust => {
            if two_before == "fn" {
                return true;
            }
            // `fn name<T: Bound>(`: step back over the generic list.
            if before != ">" {
                return false;
            }
            let mut depth = 0_i32;
            let mut at = open - 1;
            loop {
                match source.text_of(at) {
                    ">" => depth += 1,
                    "<" => depth -= 1,
                    ";" | "{" | "}" => return false,
                    _ => {}
                }
                if depth == 0 {
                    return text_before(source, at, 2) == "fn";
                }
                let Some(previous) = at.checked_sub(1) else {
                    return false;
                };
                at = previous;
            }
        }
    }
}

/// Whether the name at `index` is surely read, in a position no binding can take.
fn certain_read(source: &Source, index: usize) -> bool {
    let previous = text_before(source, index, 1);
    let next = source.text_of(index + 1);
    if source.family == Family::Python && starts_line_with(source, index, &["case", "match"]) {
        return false;
    }
    if matches!(next, "." | "?." | "::") || (next == "?" && source.is(index + 2, ".")) {
        return true;
    }
    if matches!(next, "(" | "[" | "!") && !DECLARING.contains(&previous) {
        return true;
    }
    let opener = source
        .enclosing(index)
        .map(|open| (open, source.text_of(open)));
    // An object key, a struct field or a type member names a property, not the variable.
    if opener.is_some_and(|(_, text)| text == "{") && matches!(previous, "{" | ",") && next == ":" {
        return true;
    }
    // A Python keyword argument names a parameter of the callee.
    if source.family == Family::Python
        && next == "="
        && matches!(previous, "(" | ",")
        && opener.is_some_and(|(open, text)| text == "(" && is_call(source, open))
        && !in_lambda_parameters(source, index)
    {
        return true;
    }
    if in_call_arguments(source, index) {
        return true;
    }
    reads_after(source.family, previous) && ends_expression(source, index, previous)
}

/// Whether the name is one whole argument of a call, prefixes (`&mut`, `*`, `...`) aside.
fn in_call_arguments(source: &Source, index: usize) -> bool {
    let mut head = index;
    while head > 0
        && matches!(
            source.text_of(head - 1),
            "&" | "&&" | "*" | "**" | "..." | "mut"
        )
    {
        head -= 1;
    }
    let Some(open) = source.enclosing(index) else {
        return false;
    };
    source.is(open, "(")
        && matches!(text_before(source, head, 1), "(" | ",")
        && matches!(source.text_of(index + 1), "," | ")")
        && is_call(source, open)
        && !(source.family == Family::Python && in_lambda_parameters(source, index))
}

fn reads_after(family: Family, previous: &str) -> bool {
    matches!(
        previous,
        "=" | "=="
            | "==="
            | "!="
            | "!=="
            | "&&"
            | "||"
            | "??"
            | "+"
            | "-"
            | "/"
            | "%"
            | "<"
            | ">"
            | "<="
            | ">="
            | "!"
            | "return"
            | "typeof"
            | "await"
            | "yield"
            | "throw"
            | "in"
            | "of"
            | "not"
            | "and"
            | "or"
            | "is"
            | "if"
            | "elif"
            | "while"
            | "assert"
            | "=>"
    ) || (previous == "?" && family == Family::Script)
}

/// Whether the expression ends right after the name, so it cannot be a binding target.
fn ends_expression(source: &Source, index: usize, previous: &str) -> bool {
    let Some(token) = source.code.get(index + 1) else {
        return true;
    };
    let next = token.text(&source.text);
    if source.line_of(token.start) != source.line_of(source.code[index].start) {
        return !(next == "=" || next == "=>" || is_compound_assignment(next));
    }
    matches!(
        next,
        ";" | ")"
            | "]"
            | "}"
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "=="
            | "==="
            | "!="
            | "!=="
            | "&&"
            | "||"
            | "??"
            | "<="
            | ">="
            | "<"
            | ">"
            | "and"
            | "or"
            | "if"
            | "else"
            | "is"
            | "not"
            | "in"
            | "instanceof"
            | "as"
            | "?"
    ) || (next == "," && !(source.family == Family::Python && previous == "="))
        || (next == ":" && source.family == Family::Python)
        || (next == "{" && source.family == Family::Rust)
}

fn is_compound_assignment(text: &str) -> bool {
    text.len() >= 2
        && text.ends_with('=')
        && !matches!(text, "==" | "!=" | "<=" | ">=" | "===" | "!==" | "=>")
}

/// Whether code tokens `first` and `second` start on the same line.
fn same_line(source: &Source, first: usize, second: usize) -> bool {
    source.line_of(source.code[first].start) == source.line_of(source.code[second].start)
}

/// TypeScript: whether the `:` before `index` annotates a declaration or a class field
/// (`const t: T = ..`, `private t: T = ..`), so `T =` is not an assignment to `T`.
fn script_annotation(source: &Source, index: usize) -> bool {
    let Some(mut target) = index.checked_sub(2) else {
        return false;
    };
    if source.is(target, "?") || source.is(target, "!") {
        let Some(previous) = target.checked_sub(1) else {
            return false;
        };
        target = previous;
    }
    if !source.is_identifier(target) {
        return false;
    }
    let first_on_line = target == 0 || !same_line(source, target - 1, target);
    first_on_line
        || matches!(
            text_before(source, target, 1),
            "const"
                | "let"
                | "var"
                | "readonly"
                | "private"
                | "public"
                | "protected"
                | "static"
                | "declare"
                | "override"
                | "accessor"
                | "abstract"
                | "{"
                | ";"
                | "}"
        )
}

/// Whether the line holding `index` starts with one of `words`.
fn starts_line_with(source: &Source, index: usize, words: &[&str]) -> bool {
    let line = source.line_of(source.code[index].start);
    let mut first = index;
    while first > 0 && source.line_of(source.code[first - 1].start) == line {
        first -= 1;
    }
    words.contains(&source.text_of(first))
}

/// Python: whether `index` is a parameter of a `lambda` (between `lambda` and its `:`).
fn in_lambda_parameters(source: &Source, index: usize) -> bool {
    let depth_of = |at: usize| source.enclosing(at);
    let home = depth_of(index);
    let mut at = index;
    while let Some(previous) = at.checked_sub(1) {
        if depth_of(previous) == home {
            match source.text_of(previous) {
                "lambda" => return true,
                ":" | "(" | "[" | "{" | "=" => return false,
                _ => {}
            }
        } else if Some(previous) == home {
            return false;
        }
        at = previous;
        if index - at > 64 {
            return false;
        }
    }
    false
}

fn script(context: &Context, index: usize) -> Option<Binding> {
    let source = context.source;
    let at = source.code[index].start;
    let previous = text_before(source, index, 1);
    let next = source.text_of(index + 1);
    if matches!(previous, "const" | "let" | "var" | "using") {
        return Some(script_declaration(context, index, previous));
    }
    if matches!(previous, "function" | "class" | "enum" | "namespace")
        || (previous == "*" && text_before(source, index, 2) == "function")
    {
        return Some(untyped(at, whole(source)));
    }
    if next == "=>" {
        let end = if source.is(index + 2, "{") {
            source
                .closing(index + 2)
                .map_or(source.text.len() + 1, |close| source.code[close].end)
        } else {
            enclosing_end(source, index)
        };
        return Some(untyped(at, (at, end)));
    }
    if let Element::Pattern(binding) = script_pattern(context, index) {
        return binding;
    }
    if let Some(open) = parameter_list_of(source, index) {
        return parameter(context, index, open);
    }
    let assigned = next == "=" || is_compound_assignment(next) || matches!(next, "++" | "--");
    if previous == ":" && (!assigned || (next == "=" && script_annotation(source, index))) {
        // A type annotation, an object value, a ternary branch or a `case` label's operand.
        return None;
    }
    let for_head = source
        .enclosing(index)
        .is_some_and(|open| source.is(open, "(") && text_before(source, open, 1) == "for");
    (assigned || matches!(previous, "++" | "--") || (for_head && matches!(next, "of" | "in")))
        .then(|| rebinding(source, at))
}

fn untyped(at: usize, over: (usize, usize)) -> Binding {
    Binding {
        at,
        over,
        under: None,
        kind: Kind::Untyped,
        rebinds: false,
    }
}

/// `const|let|var name = ..` / `name: T`.
fn script_declaration(context: &Context, index: usize, keyword: &str) -> Binding {
    let source = context.source;
    let at = source.code[index].start;
    let typed = match source.text_of(index + 1) {
        "=" => typed_value(source, index + 2),
        ":" => typed_annotation(source, index + 2),
        _ => None,
    };
    let block = match source.enclosing(index) {
        None => Some(whole(source)),
        Some(open) if source.is(open, "{") => Some(block_of(source, index)),
        Some(_) => None,
    };
    let kind = match (typed, block) {
        (Some((ty, token)), Some(_)) => Kind::Typed { ty, token },
        _ => Kind::Untyped,
    };
    Binding {
        at,
        over: function_or_whole(context, at),
        under: block,
        kind,
        rebinds: keyword == "var",
    }
}

/// What a name inside `{ .. }` / `[ .. ]` brackets is.
enum Element {
    /// Not an element of a destructuring pattern; decided elsewhere.
    Undecided,
    /// An element of a declaration, assignment or parameter pattern. `None` when it sits in a
    /// parameter's type or default, which binds nothing.
    Pattern(Option<Binding>),
}

/// A name that may be an element of a destructuring pattern.
fn script_pattern(context: &Context, index: usize) -> Element {
    let source = context.source;
    let at = source.code[index].start;
    let previous = text_before(source, index, 1);
    let next = source.text_of(index + 1);
    if !matches!(previous, "{" | "," | "[" | ":" | "...") || !matches!(next, "," | "}" | "]" | "=")
    {
        return Element::Undecided;
    }
    let Some(mut node) = source
        .enclosing(index)
        .filter(|open| matches!(source.text_of(*open), "{" | "["))
    else {
        return Element::Undecided;
    };
    loop {
        let Some(close) = source.closing(node) else {
            return Element::Undecided;
        };
        let before = text_before(source, node, 1);
        let after = source.text_of(close + 1);
        if matches!(before, "const" | "let" | "var") {
            let mut binding = untyped(at, function_or_whole(context, at));
            binding.rebinds = before == "var";
            return Element::Pattern(Some(binding));
        }
        let for_head = source
            .enclosing(node)
            .is_some_and(|open| source.is(open, "(") && text_before(source, open, 1) == "for");
        if after == "=" || (for_head && matches!(after, "of" | "in")) {
            return Element::Pattern(Some(rebinding(source, at)));
        }
        match source.enclosing(node) {
            Some(open) if source.is(open, "(") && is_parameter_list(source, open) => {
                return Element::Pattern(parameter(context, index, open));
            }
            Some(open)
                if matches!(source.text_of(open), "{" | "[")
                    && matches!(before, "," | "{" | "[" | ":" | "...") =>
            {
                node = open;
            }
            _ => return Element::Undecided,
        }
    }
}

/// The parameter list `index` sits in, directly or through destructuring brackets.
fn parameter_list_of(source: &Source, index: usize) -> Option<usize> {
    let mut open = source.enclosing(index)?;
    loop {
        match source.text_of(open) {
            "(" => return is_parameter_list(source, open).then_some(open),
            "{" | "[" => open = source.enclosing(open)?,
            _ => return None,
        }
    }
}

/// A parameter: visible in its function. `None` when the name is in the parameter's type
/// annotation or default value rather than its pattern.
fn parameter(context: &Context, index: usize, open: usize) -> Option<Binding> {
    let source = context.source;
    let at = source.code[index].start;
    // The top-level item of the list that holds the name.
    let mut child = index;
    while let Some(parent) = source.enclosing(child) {
        if parent == open {
            break;
        }
        child = parent;
    }
    let item_start = (open + 1..child)
        .rev()
        .find(|token| source.enclosing(*token) == Some(open) && source.is(*token, ","))
        .map_or(open + 1, |comma| comma + 1);
    if (item_start..child).any(|token| {
        source.enclosing(token) == Some(open) && matches!(source.text_of(token), ":" | "=")
    }) {
        return None;
    }
    let (region, own) = function_region(context, open);
    let direct = child == index;
    let typed = (own && direct && source.is(index + 1, ":"))
        .then(|| typed_annotation(source, index + 2))
        .flatten();
    Some(Binding {
        at,
        over: region,
        under: own.then_some(region),
        kind: typed.map_or(Kind::Untyped, |(ty, token)| Kind::Typed { ty, token }),
        rebinds: false,
    })
}

/// The region of the function whose parameter list opens at `open`, and whether it is a graph
/// function's own (exactly known) range. Otherwise the list to the end of what encloses it.
fn function_region(context: &Context, open: usize) -> ((usize, usize), bool) {
    let source = context.source;
    let at = source.code[open].start;
    if let Some(function) = innermost(context.functions, at) {
        let first = source
            .code
            .partition_point(|token| token.start < function.start);
        if (first..open).all(|token| !source.is(token, "(")) {
            return ((function.start, function.end), true);
        }
    }
    ((at, enclosing_end(source, open)), false)
}

/// Python: the scope a `def`/`class` statement at `index` binds its name in.
fn python_statement_scope(context: &Context, index: usize) -> (usize, usize) {
    let source = context.source;
    let at = source.code[index].start;
    let line_start = source.line_start(at);
    context
        .functions
        .iter()
        .filter(|function| function.start < line_start && at < function.end)
        .min_by_key(|function| function.end - function.start)
        .map_or(whole(source), |function| (function.start, function.end))
}

fn python(context: &Context, index: usize) -> Option<Binding> {
    let source = context.source;
    let at = source.code[index].start;
    let previous = text_before(source, index, 1);
    let next = source.text_of(index + 1);
    if starts_line_with(source, index, &["global", "nonlocal"]) {
        return Some(rebinding(source, at));
    }
    let scope = function_or_whole(context, at);
    if matches!(previous, "def" | "class" | "as" | "del" | "for")
        || next == ":="
        || starts_line_with(source, index, &["del", "case"])
    {
        return Some(untyped(at, scope));
    }
    if let Some(open) = source
        .enclosing(index)
        .filter(|open| source.is(*open, "(") && is_parameter_list(source, *open))
    {
        return parameter(context, index, open);
    }
    if in_lambda_parameters(source, index) {
        let end = enclosing_end(source, index).min(
            source.text[at..]
                .find('\n')
                .map_or(source.text.len() + 1, |newline| at + newline),
        );
        return Some(untyped(at, (at, end)));
    }
    if previous == ":" && python_annotation(source, index) {
        return None;
    }
    if for_target(source, index) {
        return Some(untyped(at, scope));
    }
    python_assignment(context, index)
}

/// Whether `index` follows the `:` of an annotated statement (`name: T`), not a block colon.
fn python_annotation(source: &Source, index: usize) -> bool {
    source.enclosing(index).is_none()
        && index > 0
        && same_line(source, index - 1, index)
        && !starts_line_with(
            source,
            index,
            &[
                "if", "elif", "else", "for", "while", "with", "try", "except", "finally", "def",
                "class", "async", "lambda",
            ],
        )
}

/// Whether `index` is a loop target: `for a, name in` (a statement or a comprehension).
fn for_target(source: &Source, index: usize) -> bool {
    let mut at = index;
    while let Some(previous) = at.checked_sub(1) {
        let text = source.text_of(previous);
        if text == "for" {
            return true;
        }
        let keyword = matches!(
            text,
            "in" | "if" | "else" | "and" | "or" | "not" | "lambda" | "return" | "yield" | "is"
        );
        if keyword
            || !(source.is_identifier(previous)
                || matches!(text, "," | "(" | ")" | "[" | "]" | "*"))
        {
            return false;
        }
        at = previous;
        if index - at > 64 {
            return false;
        }
    }
    false
}

/// A Python name on the left of a statement's `=` (or `+=`), directly or inside a tuple or list
/// target, is bound in its function; a statement-level `name = T(..)` / `name: T` is typed.
fn python_assignment(context: &Context, index: usize) -> Option<Binding> {
    let source = context.source;
    let at = source.code[index].start;
    let scope = function_or_whole(context, at);
    // Every bracket around the name must be a tuple or list display, not a call or subscript.
    let mut open = source.enclosing(index);
    let mut statement_level = index;
    while let Some(bracket) = open {
        let before = text_before(source, bracket, 1);
        let display = source.is(bracket, "(") || source.is(bracket, "[");
        let joined = bracket > 0
            && (same_line(source, bracket - 1, bracket) || source.enclosing(bracket).is_some());
        let applied = joined
            && ((source.is_identifier(bracket - 1) && !PYTHON_NOT_CALLED.contains(&before))
                || matches!(before, ")" | "]"));
        if !display || applied {
            return None;
        }
        statement_level = bracket;
        open = source.enclosing(bracket);
    }
    let line = source.line_of(source.code[statement_level].start);
    let mut assigned = false;
    let mut at_token = statement_level + 1;
    while let Some(token) = source.code.get(at_token) {
        if source.enclosing(at_token).is_none() && source.line_of(token.start) != line {
            break;
        }
        let text = token.text(&source.text);
        if source.enclosing(at_token).is_none() && (text == "=" || is_compound_assignment(text)) {
            assigned = true;
            break;
        }
        if text == ";" {
            break;
        }
        at_token += 1;
    }
    if !(assigned || (statement_level == index && source.is(index + 1, ":"))) {
        return None;
    }
    let first_on_line = statement_level == index
        && (index == 0 || source.line_of(source.code[index - 1].start) != source.line_of(at));
    let typed = if first_on_line {
        match source.text_of(index + 1) {
            "=" => typed_value(source, index + 2),
            ":" => typed_annotation(source, index + 2),
            _ => None,
        }
    } else {
        None
    };
    let trusted = innermost(context.functions, at).is_some() || source.line_start(at) == at;
    let kind = match typed {
        Some((ty, token)) if trusted => Kind::Typed { ty, token },
        _ => Kind::Untyped,
    };
    Some(Binding {
        at,
        over: scope,
        under: first_on_line.then_some(scope),
        kind,
        rebinds: false,
    })
}

fn rust(context: &Context, index: usize) -> Option<Binding> {
    let source = context.source;
    let at = source.code[index].start;
    let previous = text_before(source, index, 1);
    let to_function_end = (
        at,
        innermost(context.functions, at).map_or(source.text.len() + 1, |function| function.end),
    );
    let keyword = match previous {
        "let" => index.checked_sub(1),
        "mut" if text_before(source, index, 2) == "let" => index.checked_sub(2),
        _ => None,
    };
    if let Some(keyword) = keyword {
        let statement = keyword == 0 || matches!(text_before(source, keyword, 1), ";" | "{" | "}");
        let typed = match source.text_of(index + 1) {
            "=" => typed_value(source, index + 2),
            ":" => typed_annotation(source, index + 2),
            _ => None,
        };
        let under = source
            .enclosing(index)
            .filter(|open| statement && source.is(*open, "{"))
            .map(|_| (at, enclosing_end(source, index)));
        let kind = match (typed, under) {
            (Some((ty, token)), Some(_)) => Kind::Typed { ty, token },
            _ => Kind::Untyped,
        };
        return Some(Binding {
            at,
            over: to_function_end,
            under,
            kind,
            rebinds: false,
        });
    }
    if let Some(open) = source
        .enclosing(index)
        .filter(|open| source.is(*open, "(") && is_parameter_list(source, *open))
    {
        return parameter(context, index, open);
    }
    // A pattern (closure, `if let`, `match` arm, `for`, tuple) or an assignment: visible from
    // here to the end of the function at most.
    Some(untyped(at, to_function_end))
}

/// `T` in `= new T(..)`, `= T(..)`, `= T { .. }`, `= T::new(..)`, and its token, when that
/// expression is the whole initializer: `new T().other()` is whatever `other` returns.
pub(super) fn typed_value(source: &Source, at: usize) -> Option<(String, usize)> {
    let (name, close) = match source.family {
        Family::Script => {
            if !source.is(at, "new") || !source.is_identifier(at + 1) {
                return None;
            }
            let open = source.past_generics(at + 2)?;
            if !source.is(open, "(") {
                return None;
            }
            (at + 1, source.closing(open)?)
        }
        Family::Python => {
            if !source.is_identifier(at) || !source.is(at + 1, "(") {
                return None;
            }
            (at, source.closing(at + 1)?)
        }
        Family::Rust => {
            if !source.is_identifier(at) {
                return None;
            }
            match source.text_of(at + 1) {
                "{" | "(" => (at, source.closing(at + 1)?),
                "::" if matches!(source.text_of(at + 2), "new" | "default")
                    && source.is(at + 3, "(") =>
                {
                    (at, source.closing(at + 3)?)
                }
                _ => return None,
            }
        }
    };
    let mut after = close + 1;
    if source.family == Family::Rust && source.is(after, "?") {
        after += 1;
    }
    source
        .ends_statement(after)
        .then(|| (source.text_of(name).to_owned(), name))
}

/// `T` in `: T`, `: &T`, `: &mut T`, `: &'a T`, `: a::b::T`, and its token.
pub(super) fn typed_annotation(source: &Source, mut at: usize) -> Option<(String, usize)> {
    while matches!(source.text_of(at), "&" | "&&" | "mut" | "dyn" | "impl")
        || source.text_of(at).starts_with('\'')
    {
        at += 1;
    }
    while source.is_identifier(at)
        && matches!(source.text_of(at + 1), "::" | ".")
        && source.is_identifier(at + 2)
    {
        at += 2;
    }
    if !source.is_identifier(at) {
        return None;
    }
    let after = source.text_of(at + 1);
    let next_line = source
        .code
        .get(at + 1)
        .is_none_or(|token| source.line_of(token.start) != source.line_of(source.code[at].start));
    (next_line || matches!(after, "," | ")" | "=" | ";" | "<" | "{"))
        .then(|| (source.text_of(at).to_owned(), at))
}

#[cfg(test)]
mod tests {
    use super::{Context, Kind, Resolution, bindings};
    use crate::operations::change_signature::source::{Family, Source};

    fn resolve(text: &str, path: &str, name: &str, nth: usize) -> Option<Kind> {
        let source = Source::new(text.to_owned(), path, Family::of(path).expect("family"));
        let context = Context {
            source: &source,
            functions: &[],
            imports: &[],
            own: &[],
        };
        let found = bindings(&context, name);
        let use_at = (0..source.code.len())
            .filter(|index| source.text_of(*index) == name)
            .nth(nth)
            .map(|index| source.code[index].start)
            .expect("use");
        match found.resolve(use_at) {
            Resolution::To(binding) => Some(binding.kind.clone()),
            _ => None,
        }
    }

    fn typed(kind: Option<Kind>) -> Option<String> {
        match kind {
            Some(Kind::Typed { ty, .. }) => Some(ty),
            _ => None,
        }
    }

    #[test]
    fn an_arrow_parameter_shadows_only_inside_the_arrow() {
        let text = "const v = new T()\nv.a()\nxs.map(v => v.a())\nv.b()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 1)).as_deref(), Some("T"));
        assert_eq!(typed(resolve(text, "a.js", "v", 3)), None);
        assert_eq!(typed(resolve(text, "a.js", "v", 4)).as_deref(), Some("T"));
    }

    #[test]
    fn an_assignment_anywhere_unproves_the_variable() {
        let text = "let v = new T()\nfunction f() {\n  v = other()\n}\nv.a()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 2)), None);
    }

    #[test]
    fn a_chained_constructor_is_not_the_type() {
        let text = "const v = new T().pen()\nv.a()\nconst w = new T()\nw.a()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 1)), None);
        assert_eq!(typed(resolve(text, "a.js", "w", 1)).as_deref(), Some("T"));
    }

    #[test]
    fn a_call_argument_and_a_return_are_reads() {
        let text = "const v = new T()\nuse(v)\nconst x = v\nv.a()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 3)).as_deref(), Some("T"));
    }

    #[test]
    fn python_tuple_targets_and_loops_bind() {
        let text = "box = Box()\nbox.a()\nbox, other = pair\nbox.a()\n";
        assert_eq!(typed(resolve(text, "a.py", "box", 1)), None);
        let text = "box = Box()\nprint(box)\nbox.a()\n";
        assert_eq!(
            typed(resolve(text, "a.py", "box", 2)).as_deref(),
            Some("Box")
        );
        let text = "box = Box()\nfor box in boxes:\n    pass\nbox.a()\n";
        assert_eq!(typed(resolve(text, "a.py", "box", 2)), None);
    }

    #[test]
    fn a_typescript_annotation_is_a_type_not_a_binding() {
        let text =
            "import { T } from './t'\nconst v: T = make()\nv.a()\nlet w: T | U = make()\nw.a()\n";
        assert_eq!(typed(resolve(text, "a.ts", "v", 1)).as_deref(), Some("T"));
        assert_eq!(typed(resolve(text, "a.ts", "w", 1)), None);
        assert!(matches!(
            resolve(text, "a.ts", "T", 1),
            Some(Kind::Import(_))
        ));
    }

    #[test]
    fn a_for_of_head_and_a_destructuring_assignment_rebind() {
        let text = "let v = new T()\nfor (v of xs) {}\nv.a()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 2)), None);
        let text = "let v = new T()\n;[v] = [other]\nv.a()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 2)), None);
        let text = "let v = new T()\nconst o = { v }\nv.a()\n";
        assert_eq!(typed(resolve(text, "a.js", "v", 2)).as_deref(), Some("T"));
    }

    #[test]
    fn a_rust_pattern_shadows_from_where_it_binds() {
        let text = "fn f() {\n    let mut acc = A { n: 0 };\n    acc.b();\n    if let Some(acc) = m() {\n        acc.b();\n    }\n}\n";
        assert_eq!(typed(resolve(text, "a.rs", "acc", 1)).as_deref(), Some("A"));
        assert_eq!(typed(resolve(text, "a.rs", "acc", 3)), None);
    }
}
