//! Which `{name}` of a Python string a `str.format` call fills.
//!
//! A plain string's `{name}` is text to the lexer, and it is text — until the string is the
//! receiver of `.format(...)` or `.format_map(...)`. Then `name` is the keyword argument or the
//! mapping key that fills the field: a replace that renames `name=` in the call and leaves
//! `"{name}"` raises `KeyError` when the line runs. Whether the name is a keyword the replace
//! also renames or a key it cannot see (`**options`, a dict built elsewhere) is not decidable
//! from the string, so such a field is reported, never edited.

use crate::lexical::Context;

/// The name of every replacement field of every string literal in `ranges` that `.format(` or
/// `.format_map(` is called on: `nwidget` in `"{nwidget}".format(nwidget=1)`, and in
/// `{nwidget.size}`, `{nwidget[0]}` and `{nwidget!r:>{width}}` (`width` too). Positional fields
/// (`{0}`, `{}`) name nothing. Sorted.
pub(super) fn fields(source: &str, ranges: &[(usize, usize, Context)]) -> Vec<(usize, usize)> {
    let mut fields = Vec::new();
    let mut index = 0;
    while let Some(&(start, _, context)) = ranges.get(index) {
        if context != Context::StringText {
            index += 1;
            continue;
        }
        // Adjacent literals (`"{a} " "{b}"`) are one string at run time: `.format` fills all.
        let last = chain_last(source, ranges, index);
        let group = &ranges[index..=last];
        index = last + 1;
        if !formatted(source, start, group[group.len() - 1].1) {
            continue;
        }
        for &(start, end, _) in group {
            // An f-string interpolates itself and bytes have no `format`; the prefix is the
            // range before this one.
            let prefix = source
                .get(..start)
                .unwrap_or_default()
                .bytes()
                .rev()
                .take_while(u8::is_ascii_alphabetic)
                .collect::<Vec<_>>();
            if prefix.iter().any(|byte| b"fFtTbB".contains(byte)) {
                continue;
            }
            if let Some((from, to)) = content(source, start, end) {
                names(source, from, to, &mut fields);
            }
        }
    }
    fields.sort_unstable();
    fields
}

/// The index of the last string literal of the run of adjacent literals that starts at `first`:
/// only blanks, line continuations and comments, then a prefix, lie between two of them.
fn chain_last(source: &str, ranges: &[(usize, usize, Context)], first: usize) -> usize {
    let mut last = first;
    let mut next = first + 1;
    while let (Some(&(_, end, _)), Some(&(start, _, context))) =
        (ranges.get(last), ranges.get(next))
    {
        if context == Context::Comment {
            // The comment is part of the gap that `skip_blank` reads.
            next += 1;
            continue;
        }
        let gap = source
            .get(end..start)
            .unwrap_or("x")
            .trim_end_matches(|character: char| character.is_ascii_alphabetic());
        if context != Context::StringText || skip_blank(gap, 0) != gap.len() {
            break;
        }
        last = next;
        next += 1;
    }
    last
}

/// The offset of the first byte of `text` from `from` that is not whitespace, a line
/// continuation or a `#` comment.
fn skip_blank(text: &str, from: usize) -> usize {
    let mut index = from;
    while let Some(rest) = text.get(index..) {
        let Some(character) = rest.chars().next() else {
            break;
        };
        if character.is_whitespace() || character == '\\' {
            index += character.len_utf8();
        } else if character == '#' {
            index += rest.find('\n').unwrap_or(rest.len());
        } else {
            break;
        }
    }
    index
}

/// Whether `.format(` or `.format_map(` is called on the string that is the literals ending at
/// `end` and starting at `start`: directly, or after the `)` of parentheses that only group them.
fn formatted(source: &str, start: usize, end: usize) -> bool {
    let prefix = source
        .get(..start)
        .unwrap_or_default()
        .bytes()
        .rev()
        .take_while(u8::is_ascii_alphabetic)
        .count();
    let mut before = start - prefix;
    let mut after = end;
    loop {
        after = skip_blank(source, after);
        let rest = source.get(after..).unwrap_or_default();
        if rest.starts_with(')')
            && let Some(open) = grouping_open(source, before)
        {
            before = open;
            after += 1;
            continue;
        }
        return format_call(rest);
    }
}

/// The offset of the `(` just before `at` when it only groups an expression: no callee, no
/// subscripted value, no tuple of one name before it.
fn grouping_open(source: &str, at: usize) -> Option<usize> {
    let head = source.get(..at)?.trim_end();
    let open = head.strip_suffix('(')?;
    let callee = open.trim_end();
    let grouping = match callee.chars().next_back() {
        Some(character) if character.is_alphanumeric() || character == '_' => {
            let word = callee
                .rsplit(|character: char| !(character.is_alphanumeric() || character == '_'))
                .next()
                .unwrap_or_default();
            matches!(
                word,
                "return"
                    | "in"
                    | "not"
                    | "and"
                    | "or"
                    | "if"
                    | "else"
                    | "elif"
                    | "yield"
                    | "await"
                    | "assert"
                    | "is"
                    | "while"
                    | "for"
                    | "lambda"
            )
        }
        Some(')' | ']' | '"' | '\'' | '}') => false,
        None | Some(_) => true,
    };
    grouping.then_some(open.len())
}

/// Whether `rest` opens with a call of `.format` or `.format_map`.
fn format_call(rest: &str) -> bool {
    let Some(rest) = rest.strip_prefix('.') else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(rest) = rest
        .strip_prefix("format_map")
        .or_else(|| rest.strip_prefix("format"))
    else {
        return false;
    };
    rest.trim_start().starts_with('(')
}

/// The text between the quotes of the literal `start..end`.
fn content(source: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let text = source.get(start..end)?;
    let quote = text
        .chars()
        .next()
        .filter(|quote| matches!(quote, '"' | '\''))?;
    let triple = quote.to_string().repeat(3);
    let width = if text.len() >= 6 && text.starts_with(&triple) && text.ends_with(&triple) {
        3
    } else {
        1
    };
    (text.len() >= 2 * width && text.ends_with(quote)).then(|| (start + width, end - width))
}

/// The field names in the format string `from..to`.
fn names(source: &str, from: usize, to: usize, fields: &mut Vec<(usize, usize)>) {
    let bytes = source.as_bytes();
    let mut index = from;
    while index < to {
        match bytes.get(index) {
            Some(b'{') if bytes.get(index + 1) == Some(&b'{') => index += 2,
            Some(b'}') if bytes.get(index + 1) == Some(&b'}') => index += 2,
            Some(b'{') => index = field(source, index + 1, to, fields),
            _ => index += 1,
        }
    }
}

/// One replacement field whose name starts at `from`, with the fields nested in its format
/// spec; the offset after its `}`.
fn field(source: &str, from: usize, to: usize, fields: &mut Vec<(usize, usize)>) -> usize {
    let bytes = source.as_bytes();
    let name = source
        .get(from..to)
        .unwrap_or_default()
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80)
        .count();
    if name > 0 && bytes.get(from).is_some_and(|first| !first.is_ascii_digit()) {
        fields.push((from, from + name));
    }
    let mut index = from + name;
    while index < to {
        match bytes.get(index) {
            Some(b'{') => index = field(source, index + 1, to, fields),
            Some(b'}') => return index + 1,
            _ => index += 1,
        }
    }
    to
}

#[cfg(test)]
mod tests {
    use super::fields;
    use crate::lexical::context_ranges;

    fn named(source: &str) -> Vec<&str> {
        fields(source, &context_ranges("a.py", source))
            .into_iter()
            .map(|(from, to)| &source[from..to])
            .collect()
    }

    #[test]
    fn only_the_fields_of_a_formatted_string_are_named() {
        assert_eq!(named("c = \"{w}\".format(w=3)\n"), ["w"]);
        assert_eq!(
            named("c = '{w.size} {0} {} {w[1]!r:>{width}} {{w}}'.format_map(m)\n"),
            ["w", "w", "width"]
        );
        assert_eq!(named("c = (\"{w}\"\n     .format(w=1))\n"), ["w"]);
        assert_eq!(named("c = \"\"\"{w}\"\"\" .format(w=1)\n"), ["w"]);
        assert_eq!(named("c = r'{w}'.format(w=1)\n"), ["w"]);
        assert!(named("c = \"{w}\"\nd = c.format(w=1)\n").is_empty());
        assert!(named("c = f\"{{w}}\".format(w=1)\n").is_empty());
        assert!(named("c = b\"{w}\".format\n").is_empty());
        assert!(named("c = \"{w}\".formatter(w=1)\n").is_empty());
    }

    #[test]
    fn adjacent_literals_and_grouping_parentheses_are_one_formatted_string() {
        // implicit concatenation, bare and parenthesized, across lines and comments
        assert_eq!(named("c = \"{a} \" \"{b}\".format(a=1, b=2)\n"), ["a", "b"]);
        assert_eq!(
            named("c = (\"{a} \"  # first\n     \"{b}\").format(a=1, b=2)\n"),
            ["a", "b"]
        );
        assert_eq!(
            named("c = (\r\n    \"{a} \"\r\n    \"{b}\"\r\n).format(a=1, b=2)\r\n"),
            ["a", "b"]
        );
        assert_eq!(named("return ((\"{a}\")).format(a=1)\n"), ["a"]);
        assert_eq!(named("c = x if y else (\"{a}\").format(a=1)\n"), ["a"]);
        assert_eq!(
            named("c = \"{a}\" \\\n    \"{b}\".format_map(m)\n"),
            ["a", "b"]
        );
        // a call's own parentheses, a string no call reaches, and a literal not adjacent
        assert!(named("c = str(\"{a}\").format(a=1)\n").is_empty());
        assert!(named("c = f(\"{a}\" \"{b}\").format(a=1)\n").is_empty());
        assert!(named("c = (\"{a}\", \"{b}\").format(a=1)\n").is_empty());
        assert!(named("c = (\"{a}\" % x).format(a=1)\n").is_empty());
        assert_eq!(named("c = (\"{a}\"), \"{b}\".format(a=1)\n"), ["b"]);
    }
}
