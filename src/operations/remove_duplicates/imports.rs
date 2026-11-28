//! The import statements an occurrence of a name can sit in, and the module each one names.
//!
//! A name inside an import is never a use of whichever copy happens to be in scope: it binds the
//! copy the import's module declares, wherever the import is written. `use
//! crate::side_b::{other, util};` as the first item of `mod tests {` or of a function body,
//! `from side_b import _helper` inside a function, `import { util } from './side_b.mjs'` and
//! `const { util } = require('./side_b')` each mean `side_b`'s copy, even in the file that
//! declares the copy that stays.
//!
//! The readers work over [`crate::lexical::code_only`] text, so nothing inside a string or a
//! comment is read as syntax. The module of a JavaScript import is a string, so it is read from
//! the source text at the same offsets.

use super::scope::{Qualifier, module_name};

pub(super) fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

/// The first byte of the last whole-word `keyword` in `text`. A raw identifier (`r#use`) is not
/// the keyword.
fn last_keyword(text: &str, keyword: &str) -> Option<usize> {
    let mut end = text.len();
    while let Some(at) = text.get(..end)?.rfind(keyword) {
        let before = text[..at].chars().next_back();
        let after = text[at + keyword.len()..].chars().next();
        if !before.is_some_and(|character| is_word(character) || character == '#')
            && !after.is_some_and(is_word)
        {
            return Some(at);
        }
        end = at;
    }
    None
}

/// The first byte of the first whole-word `keyword` in `text`.
fn first_keyword(text: &str, keyword: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = text.get(from..)?.find(keyword) {
        let at = from + found;
        let before = text[..at].chars().next_back();
        let after = text[at + keyword.len()..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return Some(at);
        }
        from = at + keyword.len();
    }
    None
}

/// The use tree written between a Rust `use` keyword and `offset`, when `offset` sits in a `use`
/// item: `" crate::side_b::{other, "` for `util` in `use crate::side_b::{other, util};`.
///
/// The item is found from its keyword rather than from the item before it, so a `use` right
/// after a block's `{`, an inner attribute or a doc comment is found as well. A use tree holds
/// only paths, groups, `self`, `as` and `*`; anything else between the keyword and `offset`
/// (a `;`, a call, a precise-capturing `use<'a>`) means `offset` is not in it.
pub(super) fn rust_use_tree(code: &str, offset: usize) -> Option<&str> {
    let before = code.get(..offset)?;
    let at = last_keyword(before, "use")?;
    let tree = &before[at + "use".len()..];
    tree.chars()
        .all(|character| {
            is_word(character) || character.is_whitespace() || ":{},*#".contains(character)
        })
        .then_some(tree)
}

/// The module a use tree imports its next name from: the segment before the `::` that precedes
/// it, directly (`side_b::util`) or through the group it sits in (`side_b::{other, util}`).
///
/// `crate`, `self` and `super`, a leading name (`use util::x`, a module rather than the
/// function) and an alias (`other as util`) prove no module.
pub(super) fn use_tree_module(tree: &str) -> Qualifier {
    let tree = tree.trim_end();
    let prefix = if let Some(rest) = tree.strip_suffix("::") {
        rest
    } else if tree.ends_with(['{', ',']) {
        let Some(open) = innermost_open(tree) else {
            return Qualifier::Unknown;
        };
        match tree[..open].trim_end().strip_suffix("::") {
            Some(rest) => rest,
            None => return Qualifier::Unknown,
        }
    } else {
        return Qualifier::Unknown;
    };
    path_segment(prefix)
}

/// The last path segment of `prefix`, when it names a module.
fn path_segment(prefix: &str) -> Qualifier {
    let segment = prefix
        .trim_end()
        .rsplit(|character: char| !is_word(character))
        .next()
        .unwrap_or_default();
    if segment.is_empty() || ["crate", "self", "super"].contains(&segment) {
        Qualifier::Unknown
    } else {
        Qualifier::Path(segment.to_owned())
    }
}

/// The byte offset of the innermost `{` that is still open at the end of `text`.
fn innermost_open(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, character) in text.char_indices().rev() {
        match character {
            '}' => depth += 1,
            '{' if depth == 0 => return Some(index),
            '{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The module a Python import statement around `offset` reads the name from, or `None` when
/// `offset` is not among an import's names.
///
/// `from side_b import (x, _helper)` and `from .pkg.side_b import _helper` give `side_b`.
/// `from . import _helper` proves no module, and in `import _helper` the name is a module, not
/// the function: both give [`Qualifier::Unknown`].
pub(super) fn python_import(code: &str, offset: usize) -> Option<Qualifier> {
    let before = code.get(..offset)?;
    let at = last_keyword(before, "import")?;
    let names = &before[at + "import".len()..];
    let listed = names.chars().all(|character| {
        is_word(character) || character.is_whitespace() || ",(.\\".contains(character)
    });
    let continued = names
        .split('\n')
        .rev()
        .skip(1)
        .all(|line| line.trim_end().ends_with('\\'));
    if !listed || (names.contains('\n') && !names.contains('(') && !continued) {
        return None;
    }
    let line_start = before[..at].rfind('\n').map_or(0, |index| index + 1);
    let head = before[line_start..at]
        .rsplit(';')
        .next()
        .unwrap_or_default()
        .trim();
    if head.is_empty() {
        return Some(Qualifier::Unknown);
    }
    let module = head.strip_prefix("from")?;
    if !module.starts_with(char::is_whitespace) {
        return None;
    }
    let module = module.trim();
    if !module
        .chars()
        .all(|character| is_word(character) || character == '.')
    {
        return None;
    }
    Some(
        module
            .trim_start_matches('.')
            .rsplit('.')
            .next()
            .filter(|segment| !segment.is_empty())
            .map_or(Qualifier::Unknown, |segment| {
                Qualifier::Path(segment.to_owned())
            }),
    )
}

/// The module an ES `import ... from` or `export ... from` statement around `start..end` binds
/// the name from, or `None` when the name is not among such a statement's names. `text` is the
/// source `code` was projected from: the module path is a string.
pub(super) fn script_import(code: &str, text: &str, start: usize, end: usize) -> Option<Qualifier> {
    let before = code.get(..start)?;
    let at = last_keyword(before, "import")
        .into_iter()
        .chain(last_keyword(before, "export"))
        .max()?;
    let clause = |part: &str| {
        part.chars().all(|character| {
            is_word(character) || character.is_whitespace() || "{},*".contains(character)
        })
    };
    // `import` and `export` are both six bytes.
    if !clause(&before[at + 6..]) {
        return None;
    }
    let after = code.get(end..)?;
    let from = first_keyword(after, "from")?;
    if !clause(&after[..from]) {
        return None;
    }
    let rest = text.get(end + from + "from".len()..)?.trim_start();
    let quote = rest
        .chars()
        .next()
        .filter(|quote| "'\"`".contains(*quote))?;
    let body = &rest[1..];
    let path = &body[..body.find(quote)?];
    Some(module_name(path).map_or(Qualifier::Unknown, Qualifier::Path))
}

/// Whether the name at `start..end` is a key of a JavaScript destructuring pattern
/// (`const { util } = require('./side_b')`, `({ util } = await import(x))`): a new binding read
/// from whatever the right-hand side is, never the copy that happens to be in scope.
pub(super) fn destructured(code: &str, start: usize, end: usize) -> bool {
    let (Some(before), Some(after)) = (code.get(..start), code.get(end..)) else {
        return false;
    };
    if !before.trim_end().ends_with(['{', ',']) {
        return false;
    }
    let mut depth = 0_usize;
    for (index, character) in after.char_indices() {
        match character {
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' if depth > 0 => depth -= 1,
            '}' => {
                let rest = after[index + 1..].trim_start();
                return rest.starts_with('=') && !rest.starts_with("==") && !rest.starts_with("=>");
            }
            ']' | ')' | ';' => return false,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{
        Qualifier, destructured, python_import, rust_use_tree, script_import, use_tree_module,
    };

    fn module_at(code: &str, nth: usize) -> Option<Qualifier> {
        let at = code.match_indices("util").nth(nth).expect("util").0;
        rust_use_tree(code, at).map(use_tree_module)
    }

    fn path(segment: &str) -> Qualifier {
        Qualifier::Path(segment.to_owned())
    }

    #[test]
    fn a_rust_use_item_is_found_wherever_it_starts() {
        assert_eq!(
            module_at("mod tests {\n    use crate::side_b::{other, util};\n}\n", 0),
            Some(path("side_b"))
        );
        assert_eq!(
            module_at(
                "fn f() -> u32 {\n    use crate::side_b::{other, util};\n    util()\n}\n",
                0
            ),
            Some(path("side_b"))
        );
        assert_eq!(
            module_at(
                "fn f() -> u32 {\n    use crate::side_b::{other, util};\n    util()\n}\n",
                1
            ),
            None
        );
        assert_eq!(
            module_at(
                "#![allow(clippy::all)]\nuse crate::{side_a::{run_a}, side_b::{x, util}};\n",
                0
            ),
            Some(path("side_b"))
        );
        assert_eq!(
            module_at("use crate::{a::{b}, side_g::util};\n", 0),
            Some(path("side_g"))
        );
        assert_eq!(
            module_at("use crate::{other, util};\n", 0),
            Some(Qualifier::Unknown)
        );
        assert_eq!(module_at("use util::x;\n", 0), Some(Qualifier::Unknown));
        assert_eq!(
            module_at("use crate::g::other as util;\n", 0),
            Some(Qualifier::Unknown)
        );
        assert_eq!(
            module_at("fn f() -> impl Sized + use<> { util() }\n", 0),
            None
        );
        assert_eq!(module_at("let reuse = util();\n", 0), None);
    }

    #[test]
    fn a_python_import_names_the_module_it_reads_from() {
        let at = |code: &str| python_import(code, code.find("_helper").expect("name"));
        assert_eq!(
            at("def f():\n    from side_b import _helper\n"),
            Some(path("side_b"))
        );
        assert_eq!(
            at("from .pkg.side_b import (\n    x,\n    _helper,\n)\n"),
            Some(path("side_b"))
        );
        assert_eq!(
            at("from side_b import x, \\\n    _helper\n"),
            Some(path("side_b"))
        );
        assert_eq!(at("from . import _helper\n"), Some(Qualifier::Unknown));
        assert_eq!(at("import _helper\n"), Some(Qualifier::Unknown));
        assert_eq!(at("import os\n_helper(1)\n"), None);
        assert_eq!(at("from x import (a, b)\n_helper(1)\n"), None);
    }

    #[test]
    fn a_script_import_names_the_module_it_reads_from() {
        let at = |text: &str| {
            let code = crate::lexical::code_only("a.mjs", text);
            let start = text.find("util").expect("name");
            script_import(&code, text, start, start + 4)
        };
        assert_eq!(
            at("import { other, util } from './side_b.mjs'\n"),
            Some(path("side_b"))
        );
        assert_eq!(
            at("export { util } from \"../lib/side_b.js\"\n"),
            Some(path("side_b"))
        );
        assert_eq!(
            at("import util from './side_b.mjs'\n"),
            Some(path("side_b"))
        );
        assert_eq!(at("export { util }\n"), None);
        assert_eq!(at("export function util() {}\n"), None);
        assert_eq!(at("const x = await import('./a.mjs')\nutil()\n"), None);
    }

    #[test]
    fn a_destructuring_key_is_a_new_binding() {
        let at = |code: &str| {
            let start = code.find("util").expect("name");
            destructured(code, start, start + 4)
        };
        assert!(at("const { other, util } = require('./side_b')\n"));
        assert!(at("({ util: u } = await import('./side_b.mjs'))\n"));
        assert!(!at("const box = { util, other: 1 }\n"));
        assert!(!at("f(a, util)\n"));
    }
}
