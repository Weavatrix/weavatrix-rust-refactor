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
    for &(start, end, context) in ranges {
        if context != Context::StringText || !formatted(source, end) {
            continue;
        }
        // An f-string interpolates itself and bytes have no `format`; the prefix is the range
        // before this one.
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
    fields.sort_unstable();
    fields
}

/// Whether `.format(` or `.format_map(` follows the literal that ends at `end`, across
/// whitespace and line continuations.
fn formatted(source: &str, end: usize) -> bool {
    let rest = source.get(end..).unwrap_or_default();
    let rest =
        rest.trim_start_matches(|character: char| character.is_whitespace() || character == '\\');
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
}
