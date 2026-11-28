//! Declarations the language itself calls, with no call site anywhere in the code.
//!
//! `impl Drop for Guard { fn drop(&mut self) }` has no caller: the compiler calls it, and
//! deleting it leaves an impl that is missing a required item (E0046) — which `syn` still
//! parses — or, for a provided method, silently swaps in the trait's default. A Python
//! `__eq__` and a JavaScript `constructor` are the same: the runtime calls them by role, not
//! by name, so neither the graph nor the name net can see the use.

use std::path::Path;
use weavatrix_parse::Language;

/// JavaScript methods the runtime calls by role.
const JS_IMPLICIT: [&str; 4] = ["constructor", "toString", "valueOf", "toJSON"];

/// Why the language calls the declaration named `name` starting at byte `start` of `file`,
/// or `None` when only code that names it can call it.
pub(super) fn implicit(file: &str, source: &str, name: &str, start: usize) -> Option<String> {
    let language = Path::new(file)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(Language::from_extension)?;
    match language {
        Language::Rust => trait_impl(file, source, start).map(|implemented| {
            format!(
                "`{name}` implements the trait `{implemented}`; the compiler calls it through the \
                 trait, and the impl needs it or would fall back to the trait's default"
            )
        }),
        Language::Python => (name.len() > 4 && name.starts_with("__") && name.ends_with("__"))
            .then(|| format!("`{name}` is a special method the Python runtime calls by role")),
        Language::JavaScript | Language::TypeScript => JS_IMPLICIT
            .contains(&name)
            .then(|| format!("`{name}` is a method the JavaScript runtime calls by role")),
        _ => None,
    }
}

/// The trait of the `impl Trait for Type` block whose body directly holds byte `start`.
fn trait_impl(file: &str, source: &str, start: usize) -> Option<String> {
    let code = crate::lexical::code_only(file, source);
    let before = code.get(..start)?;
    let mut depth = 0_u32;
    let mut open = None;
    for (index, character) in before.char_indices().rev() {
        match character {
            '}' => depth += 1,
            '{' if depth == 0 => {
                open = Some(index);
                break;
            }
            '{' => depth -= 1,
            _ => {}
        }
    }
    let open = open?;
    let head_start = before[..open]
        .rfind([';', '{', '}'])
        .map_or(0, |index| index + 1);
    let header = without_attributes(before[head_start..open].trim());
    let header = header
        .strip_prefix("unsafe")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map_or(header, str::trim_start);
    let rest = header.strip_prefix("impl")?;
    if !rest.starts_with(|character: char| character.is_whitespace() || character == '<') {
        return None;
    }
    let rest = skip_generics(rest.trim_start());
    let split = top_level_for(rest)?;
    let implemented = rest[..split].trim();
    (!implemented.is_empty()).then(|| implemented.to_owned())
}

/// `header` past its outer attributes (`#[...]`).
fn without_attributes(mut header: &str) -> &str {
    while let Some(rest) = header.strip_prefix("#[") {
        let mut depth = 1_u32;
        let mut end = None;
        for (index, character) in rest.char_indices() {
            match character {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(index + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            return header;
        };
        header = rest[end..].trim_start();
    }
    header
}

/// `text` past a leading `<...>` parameter list.
fn skip_generics(text: &str) -> &str {
    if !text.starts_with('<') {
        return text;
    }
    let mut depth = 0_i32;
    let mut previous = ' ';
    for (index, character) in text.char_indices() {
        match character {
            '<' => depth += 1,
            '>' if previous != '-' => {
                depth -= 1;
                if depth == 0 {
                    return text[index + 1..].trim_start();
                }
            }
            _ => {}
        }
        previous = character;
    }
    text
}

/// The offset of the `for` that separates the trait from the self type: a whole word outside
/// every `<...>` and `(...)`, and not a higher-ranked `for<'a>`.
fn top_level_for(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_i32;
    let mut previous = b' ';
    for (index, byte) in bytes.iter().copied().enumerate() {
        match byte {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' if previous != b'-' => depth -= 1,
            b')' | b']' => depth -= 1,
            b'f' if depth == 0 && text[index..].starts_with("for") => {
                let before = index
                    .checked_sub(1)
                    .and_then(|at| bytes.get(at))
                    .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_');
                let after = bytes.get(index + 3);
                let word_end =
                    after.is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_');
                let higher_ranked = text[index + 3..].trim_start().starts_with('<');
                if before && word_end && !higher_ranked {
                    return Some(index);
                }
            }
            _ => {}
        }
        previous = byte;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::implicit;

    fn at(source: &str, needle: &str) -> usize {
        source.find(needle).expect("needle")
    }

    #[test]
    fn a_method_of_a_trait_impl_is_called_by_the_compiler() {
        let source = "pub struct G;\n\n#[automatically_derived]\nunsafe impl<T: Fn() -> u32> Drop for G {\n    fn drop(&mut self) {}\n}\n\nimpl G {\n    fn plain(&self) {}\n}\n";
        let found = implicit("src/a.rs", source, "drop", at(source, "fn drop")).expect("bound");
        assert!(found.contains("`Drop`"), "{found}");
        assert_eq!(
            implicit("src/a.rs", source, "plain", at(source, "fn plain")),
            None
        );
    }

    #[test]
    fn a_function_nested_in_a_trait_method_is_not_the_trait_method() {
        let source = "impl Drop for G {\n    fn drop(&mut self) {\n        fn inner() {}\n        inner();\n    }\n}\n";
        assert_eq!(
            implicit("src/a.rs", source, "inner", at(source, "fn inner")),
            None
        );
        let generic =
            "impl<F> Run<F> for Task where F: for<'a> Fn(&'a u8) {\n    fn run(&self) {}\n}\n";
        let found = implicit("src/a.rs", generic, "run", at(generic, "fn run")).expect("bound");
        assert!(found.contains("`Run<F>`"), "{found}");
    }

    #[test]
    fn dunders_and_constructors_are_called_by_role() {
        assert!(implicit("a.py", "", "__eq__", 0).is_some());
        assert!(implicit("a.py", "", "_private", 0).is_none());
        assert!(implicit("a.ts", "", "constructor", 0).is_some());
        assert!(implicit("a.ts", "", "build", 0).is_none());
    }
}
