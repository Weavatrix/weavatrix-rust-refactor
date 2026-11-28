//! Which `{name}` field of a Rust string literal is a format capture.
//!
//! [`crate::lexical`] marks every `{name}` of a plain or raw Rust string as interpolation: it
//! cannot see what the string is handed to. Only a format string captures: the format argument
//! of a formatting macro (`format`, `println`, the second argument of `write`, the third of
//! `assert_eq`, the first lone string of a `log` or `tracing` call) or of a formatting attribute
//! (thiserror's `#[error("...")]`, `#[display("...")]`). A string that is an argument *value*
//! (`format!("{}", "{x}")`, the expected value of `assert_eq`, an element of `vec![...]`), or
//! that stands outside any macro, is text. A string inside a macro or attribute this module does
//! not know may be either; it is reported as such, never guessed.

use crate::lexical::Context;
use std::cmp::Reverse;

/// What a string literal with `{name}` fields is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    /// A format string: its fields are code.
    Format,
    /// A plain string: its fields are text.
    Text,
    /// It cannot be told from the source alone.
    Unknown,
}

/// Which argument of a formatting macro is its format string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    /// The argument at this index.
    At(usize),
    /// The first argument that is a string literal alone: `log` and `tracing` take
    /// `target: "t"` and `key = value` fields before it.
    FirstLiteral,
}

/// Where a formatting macro takes its format string; `None` for any other macro.
fn format_position(name: &str) -> Option<Position> {
    Some(match name {
        "format" | "format_args" | "print" | "println" | "eprint" | "eprintln" | "panic"
        | "unreachable" | "todo" | "unimplemented" | "anyhow" | "bail" | "eyre" | "format_err" => {
            Position::At(0)
        }
        "write" | "writeln" | "assert" | "debug_assert" | "ensure" => Position::At(1),
        "assert_eq"
        | "assert_ne"
        | "debug_assert_eq"
        | "debug_assert_ne"
        | "assert_matches"
        | "debug_assert_matches" => Position::At(2),
        "trace" | "debug" | "info" | "warn" | "error" | "log" | "event" => Position::FirstLiteral,
        _ => return None,
    })
}

/// Macros whose string arguments are values, never format strings, and macros that only wrap
/// items, whose strings are ordinary code.
const PLAIN_MACROS: [&str; 13] = [
    "vec",
    "matches",
    "dbg",
    "include_str",
    "include_bytes",
    "include",
    "env",
    "option_env",
    "compile_error",
    "cfg",
    "cfg_if",
    "lazy_static",
    "thread_local",
];

/// Attributes whose first argument is a format string over the item's fields: thiserror's
/// `error`, and `display` of `derive_more` and snafu.
const FORMAT_ATTRIBUTES: [&str; 2] = ["error", "display"];

/// Words that can stand before `!(` without naming a macro: `if !(a && b)`.
const NOT_MACROS: [&str; 16] = [
    "if", "while", "match", "return", "in", "break", "yield", "as", "else", "let", "mut", "move",
    "box", "await", "loop", "for",
];

/// What a bracket group is the argument list of.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    /// `name!(...)`, `name![...]`, `name!{...}`.
    Macro(String),
    /// `#[...]` or `#![...]`.
    Attribute,
    /// Anything else, with the identifier right before it: `error(` in `#[error("...")]`.
    Plain(Option<String>),
}

#[derive(Debug, Clone)]
struct Group {
    /// The opening bracket.
    open: usize,
    /// The closing bracket, or the end of the file when it is never closed.
    close: usize,
    call: Call,
}

/// One string literal: its bytes, the indices of its ranges, and whether any is a field.
struct Literal {
    start: usize,
    end: usize,
    first: usize,
    last: usize,
    fields: bool,
}

/// Settles the `{name}` fields of every Rust string literal in `ranges`: a plain string's
/// fields become [`Context::StringText`], a format string's stay interpolation, and the fields
/// of a string that cannot be told are returned (they stay interpolation in `ranges`).
pub(super) fn settle(source: &str, ranges: &mut [(usize, usize, Context)]) -> Vec<(usize, usize)> {
    let literals = literals(ranges);
    if !literals.iter().any(|literal| literal.fields) {
        return Vec::new();
    }
    let shape = Shape::new(source, ranges, &literals);
    let mut unknown = Vec::new();
    for literal in literals.iter().filter(|literal| literal.fields) {
        let role = shape.role(literal.start, literal.end);
        for range in ranges
            .get_mut(literal.first..=literal.last)
            .into_iter()
            .flatten()
        {
            if range.2 != Context::Interpolation {
                continue;
            }
            match role {
                Role::Format => {}
                Role::Text => range.2 = Context::StringText,
                Role::Unknown => unknown.push((range.0, range.1)),
            }
        }
    }
    unknown
}

/// The string literals of `ranges`: runs of adjacent string text and interpolation ranges.
fn literals(ranges: &[(usize, usize, Context)]) -> Vec<Literal> {
    let mut literals: Vec<Literal> = Vec::new();
    for (index, &(start, end, context)) in ranges.iter().enumerate() {
        if !matches!(context, Context::StringText | Context::Interpolation) {
            continue;
        }
        let fields = context == Context::Interpolation;
        match literals.last_mut() {
            Some(last) if last.end == start && last.last + 1 == index => {
                last.end = end;
                last.last = index;
                last.fields |= fields;
            }
            _ => literals.push(Literal {
                start,
                end,
                first: index,
                last: index,
                fields,
            }),
        }
    }
    literals
}

/// The bracket structure of one file's code, strings and comments blanked.
struct Shape {
    code: Vec<u8>,
    groups: Vec<Group>,
    literal_starts: Vec<usize>,
}

impl Shape {
    fn new(source: &str, ranges: &[(usize, usize, Context)], literals: &[Literal]) -> Self {
        let mut code = source.as_bytes().to_vec();
        for &(start, end, _) in ranges {
            if let Some(span) = code.get_mut(start..end) {
                span.fill(b' ');
            }
        }
        let groups = groups(&code);
        Self {
            code,
            groups,
            literal_starts: literals.iter().map(|literal| literal.start).collect(),
        }
    }

    /// The role of the literal `start..end`, decided by the innermost macro or attribute
    /// around it.
    fn role(&self, start: usize, end: usize) -> Role {
        let mut enclosing = self
            .groups
            .iter()
            .filter(|group| group.open < start && end <= group.close)
            .collect::<Vec<_>>();
        enclosing.sort_by_key(|group| Reverse(group.open));
        let innermost = enclosing.first().copied();
        for (depth, group) in enclosing.iter().enumerate() {
            match &group.call {
                Call::Macro(name) => {
                    return self.macro_role(name, group, depth == 0, start, end);
                }
                Call::Attribute => {
                    return innermost.map_or(Role::Unknown, |inner| {
                        self.attribute_role(inner, start, end)
                    });
                }
                Call::Plain(_) => {}
            }
        }
        Role::Text
    }

    fn macro_role(
        &self,
        name: &str,
        group: &Group,
        direct: bool,
        start: usize,
        end: usize,
    ) -> Role {
        let Some(position) = format_position(name) else {
            return if PLAIN_MACROS.contains(&name) {
                Role::Text
            } else {
                Role::Unknown
            };
        };
        // Inside a call, a block or a closure among the arguments: an argument value.
        if !direct {
            return Role::Text;
        }
        let Some(arguments) = self.arguments(group) else {
            return Role::Unknown;
        };
        let Some(index) = arguments
            .iter()
            .position(|argument| argument.0 <= start && end <= argument.1)
        else {
            return Role::Unknown;
        };
        if !self.alone(arguments[index]) {
            return Role::Text;
        }
        match position {
            Position::At(0) if index == 0 => Role::Format,
            Position::At(0) => Role::Text,
            Position::At(at) => {
                // A comma inside `::<A, B>` splits one argument in two here, which shifts the
                // index of every argument after it.
                if arguments[..index]
                    .iter()
                    .any(|argument| self.generic(*argument))
                {
                    Role::Unknown
                } else if index == at {
                    Role::Format
                } else {
                    Role::Text
                }
            }
            Position::FirstLiteral => {
                if arguments.iter().position(|argument| self.alone(*argument)) == Some(index) {
                    Role::Format
                } else {
                    Role::Text
                }
            }
        }
    }

    /// Inside an attribute, only the first argument of a formatting attribute is a format
    /// string; any other string of an attribute is unknown (`#[serde(rename = "...")]` is
    /// text, but an attribute this module does not know might format).
    fn attribute_role(&self, inner: &Group, start: usize, end: usize) -> Role {
        let Call::Plain(Some(name)) = &inner.call else {
            return Role::Unknown;
        };
        if !FORMAT_ATTRIBUTES.contains(&name.as_str()) {
            return Role::Unknown;
        }
        let first = self
            .arguments(inner)
            .and_then(|arguments| arguments.first().copied());
        if first.is_some_and(|argument| {
            argument.0 <= start && end <= argument.1 && self.alone(argument)
        }) {
            Role::Format
        } else {
            Role::Unknown
        }
    }

    /// The comma-separated arguments of a group, or `None` when a `;` separates them (log's
    /// key-value syntax), which this split cannot read.
    fn arguments(&self, group: &Group) -> Option<Vec<(usize, usize)>> {
        let inner = self.code.get(group.open + 1..group.close)?;
        let mut arguments = Vec::new();
        let mut depth = 0_usize;
        let mut from = group.open + 1;
        for (offset, byte) in inner.iter().enumerate() {
            let at = group.open + 1 + offset;
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    arguments.push((from, at));
                    from = at + 1;
                }
                b';' if depth == 0 => return None,
                _ => {}
            }
        }
        arguments.push((from, group.close));
        Some(arguments)
    }

    /// Whether an argument is one string literal and nothing else but whitespace and comments.
    fn alone(&self, (start, end): (usize, usize)) -> bool {
        let blank = self
            .code
            .get(start..end)
            .is_some_and(|text| text.iter().all(u8::is_ascii_whitespace));
        let next = self
            .literal_starts
            .partition_point(|literal| *literal < start);
        blank
            && self
                .literal_starts
                .get(next)
                .is_some_and(|literal| *literal < end)
    }

    /// Whether an argument may hold a generic argument list, whose commas this split misreads.
    fn generic(&self, (start, end): (usize, usize)) -> bool {
        let Some(text) = self.code.get(start..end) else {
            return false;
        };
        text.windows(3).any(|window| window == b"::<")
            || text.trim_ascii_start().starts_with(b"<")
            || (text.windows(4).any(|window| window == b" as ") && text.contains(&b'<'))
    }
}

/// Every bracket group of blanked Rust code, by opening offset.
fn groups(code: &[u8]) -> Vec<Group> {
    let mut open = Vec::new();
    let mut groups = Vec::new();
    for (index, byte) in code.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => open.push((index, call_before(code, index))),
            b')' | b']' | b'}' => {
                if let Some((start, call)) = open.pop() {
                    groups.push(Group {
                        open: start,
                        close: index,
                        call,
                    });
                }
            }
            _ => {}
        }
    }
    groups.extend(open.into_iter().map(|(start, call)| Group {
        open: start,
        close: code.len(),
        call,
    }));
    groups.sort_by_key(|group| group.open);
    groups
}

/// What the bracket at `open` opens the arguments of.
fn call_before(code: &[u8], open: usize) -> Call {
    let before = code.get(..open).unwrap_or_default().trim_ascii_end();
    let bracket = code.get(open) == Some(&b'[');
    if let Some(rest) = before.strip_suffix(b"!") {
        let rest = rest.trim_ascii_end();
        if bracket && rest.ends_with(b"#") {
            return Call::Attribute;
        }
        let name = identifier_before(rest);
        return if is_macro_name(name) {
            Call::Macro(String::from_utf8_lossy(name).into_owned())
        } else {
            Call::Plain(None)
        };
    }
    if bracket && before.ends_with(b"#") {
        return Call::Attribute;
    }
    let name = identifier_before(before);
    Call::Plain((!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned()))
}

/// The identifier `text` ends with, possibly empty.
fn identifier_before(text: &[u8]) -> &[u8] {
    let start = text
        .iter()
        .rposition(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
        .map_or(0, |position| position + 1);
    text.get(start..).unwrap_or_default()
}

fn is_macro_name(name: &[u8]) -> bool {
    name.first().is_some_and(|first| !first.is_ascii_digit())
        && !NOT_MACROS.iter().any(|keyword| keyword.as_bytes() == name)
}

#[cfg(test)]
mod tests {
    use super::{Call, Role, groups, settle};
    use crate::lexical::{Context, context_ranges};

    /// The role of the string literal holding the `nth` `{name}` field spelled `needle`, read
    /// from what [`settle`] leaves of the name.
    fn role_of(source: &str, needle: &str, nth: usize) -> Role {
        let at = source
            .match_indices(needle)
            .nth(nth)
            .map(|(index, _)| index + 1)
            .expect("needle");
        let mut ranges = context_ranges("a.rs", source);
        let unknown = settle(source, &mut ranges);
        let field = ranges
            .iter()
            .find(|range| range.0 <= at && at < range.1)
            .copied()
            .expect("the needle is in a classified range");
        if unknown.iter().any(|range| range.0 == field.0) {
            Role::Unknown
        } else if field.2 == Context::Interpolation {
            Role::Format
        } else {
            Role::Text
        }
    }

    #[test]
    fn only_the_format_argument_of_a_formatting_macro_captures() {
        let source = concat!(
            "fn f(w: u32, out: &mut String) {\n",
            "    let a = format!(\"{}\", \"{w}\");\n",
            "    assert_eq!(a, \"{w}\");\n",
            "    assert_eq!(a, a, \"{w}\");\n",
            "    let v = vec![\"{w}\"];\n",
            "    let _ = write!(out, \"{w}\");\n",
            "    println!(\"{}\", g(\"{w}\"));\n",
            "    assert!(w < 3, \"{w}\");\n",
            "    let s = \"{w}\";\n",
            "    format!(\"{w}{s}\");\n",
            "}\n",
        );
        let roles = (0..9)
            .map(|nth| role_of(source, "{w}", nth))
            .collect::<Vec<_>>();
        assert_eq!(
            roles,
            vec![
                Role::Text,
                Role::Text,
                Role::Format,
                Role::Text,
                Role::Format,
                Role::Text,
                Role::Format,
                Role::Text,
                Role::Format,
            ]
        );
    }

    #[test]
    fn log_and_tracing_format_the_first_lone_string() {
        let source = "fn f(w: u32) {\n    info!(target: \"t {w}\", \"{w}\");\n    warn!(k = \"{w}\", \"m {w}\");\n    log::debug!(\"{w}\", w = w);\n}\n";
        assert_eq!(role_of(source, "{w}", 0), Role::Text);
        assert_eq!(role_of(source, "{w}", 1), Role::Format);
        assert_eq!(role_of(source, "{w}", 2), Role::Text);
        assert_eq!(role_of(source, "{w}", 3), Role::Format);
        assert_eq!(role_of(source, "{w}", 4), Role::Format);
    }

    #[test]
    fn unknown_macros_generic_commas_and_attributes_are_told_apart() {
        let source = concat!(
            "#[derive(Debug, thiserror::Error)]\n",
            "enum E {\n",
            "    #[error(\"bad {w}\")]\n",
            "    Bad { w: u32 },\n",
            "    #[serde(rename = \"{w}\")]\n",
            "    Other { w: u32 },\n",
            "    #[snafu(display(\"snafu {w}\"))]\n",
            "    Third { w: u32 },\n",
            "}\n",
            "fn f(w: u32) {\n",
            "    my_macro!(\"{w}\");\n",
            "    assert_eq!(Vec::<u8, A>::new(), b, \"{w}\");\n",
            "    concat!(\"{w}\", \"x\");\n",
            "}\n",
        );
        assert_eq!(role_of(source, "{w}", 0), Role::Format, "thiserror");
        assert_eq!(role_of(source, "{w}", 1), Role::Unknown, "serde");
        assert_eq!(role_of(source, "{w}", 2), Role::Format, "snafu display");
        assert_eq!(role_of(source, "{w}", 3), Role::Unknown, "an unknown macro");
        assert_eq!(
            role_of(source, "{w}", 4),
            Role::Unknown,
            "a turbofish comma"
        );
        assert_eq!(
            role_of(source, "{w}", 5),
            Role::Unknown,
            "concat may feed a format"
        );
    }

    #[test]
    fn if_not_is_not_a_macro_but_a_spaced_invocation_is() {
        let macros = groups(b"if !(a) { x } m ! [b] n!{c} #[d] #![e]")
            .into_iter()
            .map(|group| group.call)
            .filter(|call| matches!(call, Call::Macro(_) | Call::Attribute))
            .collect::<Vec<_>>();
        assert_eq!(
            macros,
            vec![
                Call::Macro("m".to_owned()),
                Call::Macro("n".to_owned()),
                Call::Attribute,
                Call::Attribute,
            ]
        );
    }
}
