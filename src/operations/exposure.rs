//! Whether a JavaScript or TypeScript member is published through the type that holds it.
//!
//! The engine marks a declaration `exported` when the declaration itself carries `export`. A
//! member of a class, interface, enum or object literal never does, yet a consumer outside the
//! repository reaches every public member of a published type — `new Widget().render()`,
//! `config.port` — without naming anything this repository indexes. A member is published when
//!
//! * it is not `private` and not a `#private` name (a `protected` member is reachable by a
//!   subclass outside the repository, so it counts), and
//! * its owner — the class, interface, enum, object type or object literal whose body declares
//!   it, through any object literals nested in it as property values — is published: declared
//!   with `export` (`export class`, `export default class`, `export abstract class`,
//!   `export const api = {`, `export default {`), assigned to `module.exports` or
//!   `exports.name`, marked exported by the engine, or named by an export statement of the
//!   module — `export { Owner }`, `export { Owner as Alias }`, `export default Owner`,
//!   `export = Owner`, `module.exports = { Owner }`, `exports.Owner = Owner`, or an exported
//!   declaration that hands it out (`export class Child extends Owner`,
//!   `export const shared = new Owner()`).
//!
//! `export { Owner } from './elsewhere'` names another module's binding and publishes nothing
//! declared here, and a class declared inside a function body is a member of nothing.

use crate::operations::name_net::bare_name;
use weavatrix_graph::{AttributeValue, Graph, Node, NodeIndex};
use weavatrix_rust::EdgeKind;

const SCRIPTS: [&str; 8] = ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"];

/// How deep a member may sit in object literals nested as property values.
const MAX_NESTING: usize = 8;

/// How far past the graph's position the member's own name is looked for: a decorator or a
/// modifier may come first.
const NAME_WINDOW: usize = 512;

/// How a member leaves the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Publication {
    /// `public` or `protected`.
    visibility: &'static str,
    /// `class`, `interface`, `enum`, `type` or `object`.
    kind: &'static str,
    /// The owner's name; `None` for an anonymous default export.
    owner: Option<String>,
}

impl Publication {
    /// The way out in words, for a verdict's reason: "a public member of the exported class
    /// `Widget`".
    pub(crate) fn describe(&self) -> String {
        let owner = self.owner.as_deref().map_or_else(
            || format!("default-exported {}", self.kind),
            |name| format!("exported {} `{name}`", self.kind),
        );
        if self.visibility == "protected" {
            format!(
                "a protected member of the {owner}, which a subclass outside the repository may use"
            )
        } else {
            format!("a public member of the {owner}")
        }
    }
}

/// How consumers outside the repository reach `node`, a member declared in the script `file`,
/// or `None` when it is no member, a private one, or one of a type the module keeps to itself.
///
/// `code` is the declaring file with comments and strings blanked
/// ([`crate::lexical::code_only`]); `start` is the byte offset of the graph's position for the
/// declaration in it.
pub(crate) fn published_member(
    graph: &Graph,
    index: NodeIndex,
    node: &Node,
    file: &str,
    code: &str,
    start: usize,
) -> Option<Publication> {
    if !is_script(file) || !code.is_char_boundary(start) {
        return None;
    }
    let name = bare_name(&node.label);
    let at = name_at(code, start, name);
    let visibility = visibility(code, at, name)?;
    let owner = owner_of(code, at, 0)?;
    let engine = graph
        .incoming_at(index)
        .filter(|edge| edge.kind == EdgeKind::Method)
        .filter_map(|edge| {
            graph
                .node_index(edge.source.as_str())
                .and_then(|holder| graph.node_at(holder))
        })
        .find(|holder| {
            matches!(
                holder.attributes.get("exported"),
                Some(AttributeValue::Bool(true))
            )
        });
    let named = owner
        .name
        .or_else(|| engine.map(|holder| bare_name(&holder.label)));
    let published = owner.declared_exported
        || engine.is_some()
        || named.is_some_and(|name| published_by(code, name));
    published.then(|| Publication {
        visibility,
        kind: owner.kind,
        owner: named.map(str::to_owned),
    })
}

fn is_script(file: &str) -> bool {
    file.rsplit_once('.')
        .is_some_and(|(_, extension)| SCRIPTS.contains(&extension))
}

fn is_identifier(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

/// Whether `code[at..at + length]` is a whole word.
fn whole_word(code: &str, at: usize, length: usize) -> bool {
    !code[..at].chars().next_back().is_some_and(is_identifier)
        && !code[at + length..]
            .chars()
            .next()
            .is_some_and(is_identifier)
}

fn has_word(text: &str, word: &str) -> bool {
    !word.is_empty()
        && text
            .match_indices(word)
            .any(|(at, _)| whole_word(text, at, word.len()))
}

/// The member's own name at or shortly after the graph's position, or that position.
fn name_at(code: &str, start: usize, name: &str) -> usize {
    if name.is_empty() {
        return start;
    }
    code[start..]
        .match_indices(name)
        .map(|(offset, _)| start + offset)
        .take_while(|at| at - start < NAME_WINDOW)
        .find(|at| whole_word(code, *at, name.len()))
        .unwrap_or(start)
}

/// `public` or `protected` for a member reachable from outside its type, `None` for a
/// `private` or `#private` one. The modifiers are read on the member's own line, after the
/// last member that ended on it.
fn visibility(code: &str, at: usize, name: &str) -> Option<&'static str> {
    if name.starts_with('#') || code[..at].ends_with('#') {
        return None;
    }
    let begin = code[..at]
        .rfind([';', '{', '}', '\n'])
        .map_or(0, |boundary| boundary + 1);
    let modifiers = &code[begin..at];
    if has_word(modifiers, "private") {
        return None;
    }
    Some(if has_word(modifiers, "protected") {
        "protected"
    } else {
        "public"
    })
}

/// The type or object whose body declares what is at `at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner<'code> {
    kind: &'static str,
    name: Option<&'code str>,
    /// Declared with `export`, or assigned to `module.exports` / `exports.name`.
    declared_exported: bool,
}

/// What the block opening a member's body is.
enum Shape<'code> {
    Owner(Owner<'code>),
    /// An object literal that is itself a property value: `key: {`, `static defaults = {`.
    Nested,
}

fn owner_of(code: &str, at: usize, depth: usize) -> Option<Owner<'_>> {
    let open = open_brace(code, at)?;
    let header = header_before(code, open);
    let tokens = top_tokens(header);
    let shape = classify(&tokens).or_else(|| identity_call(header, &tokens))?;
    match shape {
        Shape::Owner(owner) => Some(owner),
        Shape::Nested if depth < MAX_NESTING => owner_of(code, open, depth + 1),
        Shape::Nested => None,
    }
}

/// The object literal handed straight to a call that returns it as it is
/// (`Object.freeze({`, `defineConfig({`): the binding the call initialises holds that object.
fn identity_call<'code>(header: &str, tokens: &[&'code str]) -> Option<Shape<'code>> {
    if !header.trim_end().ends_with('(') {
        return None;
    }
    // The callee: a name, then any number of `.name` before it.
    let mut callee = tokens.len().checked_sub(1)?;
    if !is_name(tokens[callee]) {
        return None;
    }
    while callee >= 2 && tokens[callee - 1] == "." && is_name(tokens[callee - 2]) {
        callee -= 2;
    }
    let chain = &tokens[callee..];
    let identity = matches!(
        chain,
        [
            "Object",
            ".",
            "freeze" | "seal" | "preventExtensions" | "assign"
        ]
    ) || matches!(chain, [.., last] if last.starts_with("define"));
    identity.then(|| classify(&tokens[..callee])).flatten()
}

/// The innermost `{` still open at `at`.
fn open_brace(code: &str, at: usize) -> Option<usize> {
    let mut depth = 0_u32;
    for (index, character) in code[..at].char_indices().rev() {
        match character {
            '}' => depth += 1,
            '{' if depth == 0 => return Some(index),
            '{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The statement text that opens the block at `open`: back to the last `;`, `{` or `}` outside
/// parentheses and generic arguments, so `@Dec({ a: 1 }) export class A` and
/// `class Box<T extends { a: number }>` are read whole.
fn header_before(code: &str, open: usize) -> &str {
    let mut round = 0_i32;
    let mut angle = 0_i32;
    for (index, character) in code[..open].char_indices().rev() {
        match character {
            ')' | ']' => round += 1,
            // An `(` with no `)` behind it opens the call the block is an argument of.
            '(' | '[' => round = (round - 1).max(0),
            '>' if round == 0 && !code[..index].ends_with(['=', '-']) => angle += 1,
            '<' if round == 0 && angle > 0 => angle -= 1,
            ';' | '{' | '}' if round == 0 && angle == 0 => return &code[index + 1..open],
            _ => {}
        }
    }
    &code[..open]
}

/// The header's words and punctuation outside brackets, braces and generic arguments.
fn top_tokens(header: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut round = 0_i32;
    let mut angle = 0_i32;
    let mut word: Option<usize> = None;
    let mut after_word = false;
    for (index, character) in header.char_indices() {
        if is_identifier(character) {
            word.get_or_insert(index);
            continue;
        }
        if let Some(begin) = word.take() {
            if round == 0 && angle == 0 {
                tokens.push(&header[begin..index]);
            }
            after_word = true;
        }
        match character {
            '(' | '[' | '{' => round += 1,
            ')' | ']' | '}' => round -= 1,
            '<' if after_word && round == 0 => angle += 1,
            '>' if angle > 0 && !header[..index].ends_with(['=', '-']) => angle -= 1,
            _ if character.is_whitespace() => {}
            _ if round == 0 && angle == 0 => {
                tokens.push(&header[index..index + character.len_utf8()]);
            }
            _ => {}
        }
        after_word = false;
    }
    if let Some(begin) = word
        && round == 0
        && angle == 0
    {
        tokens.push(&header[begin..]);
    }
    tokens
}

fn is_name(token: &str) -> bool {
    token
        .chars()
        .next()
        .is_some_and(|first| is_identifier(first) && !first.is_ascii_digit())
}

fn classify<'code>(tokens: &[&'code str]) -> Option<Shape<'code>> {
    let keyword = tokens.iter().enumerate().rposition(|(at, token)| {
        matches!(*token, "class" | "interface" | "enum")
            && tokens.get(at + 1) != Some(&":")
            && (at == 0 || tokens[at - 1] != ".")
    });
    if let Some(keyword) = keyword {
        return Some(Shape::Owner(type_owner(tokens, keyword)));
    }
    let (last, before) = tokens.split_last()?;
    match *last {
        ":" => Some(Shape::Nested),
        "=" if before
            .last()
            .is_none_or(|token| !matches!(*token, "=" | "!" | "<" | ">")) =>
        {
            binding(before)
        }
        "default" if before.last() == Some(&"export") => Some(Shape::Owner(Owner {
            kind: "object",
            name: None,
            declared_exported: true,
        })),
        _ => None,
    }
}

/// A `class`, `interface` or `enum` header, its name and its own `export`.
fn type_owner<'code>(tokens: &[&'code str], keyword: usize) -> Owner<'code> {
    let kind = match tokens[keyword] {
        "class" => "class",
        "interface" => "interface",
        _ => "enum",
    };
    let name = tokens
        .get(keyword + 1)
        .copied()
        .filter(|token| is_name(token) && !matches!(*token, "extends" | "implements"));
    let exported = tokens[..keyword]
        .iter()
        .rev()
        .take_while(|token| {
            matches!(
                **token,
                "export" | "default" | "declare" | "abstract" | "const"
            )
        })
        .any(|token| *token == "export");
    if exported {
        return Owner {
            kind,
            name,
            declared_exported: true,
        };
    }
    // A class expression: `export const Widget = class {`, `module.exports = class {`.
    if keyword > 0
        && tokens[keyword - 1] == "="
        && let Some(Shape::Owner(bound)) = binding(&tokens[..keyword - 1])
    {
        return Owner {
            kind,
            name: bound.name.or(name),
            declared_exported: bound.declared_exported,
        };
    }
    Owner {
        kind,
        name,
        declared_exported: false,
    }
}

/// What the left side of `= {` binds: an exported or local name, `module.exports`, or a
/// property initialised with an object.
fn binding<'code>(tokens: &[&'code str]) -> Option<Shape<'code>> {
    let commonjs = tokens.iter().enumerate().any(|(at, token)| {
        *token == "exports"
            && (at == 0 || tokens[at - 1] != "." || (at >= 2 && tokens[at - 2] == "module"))
    });
    if commonjs {
        return Some(Shape::Owner(Owner {
            kind: "object",
            name: None,
            declared_exported: true,
        }));
    }
    if let Some(at) = tokens
        .iter()
        .rposition(|token| matches!(*token, "const" | "let" | "var" | "type"))
    {
        let exported = tokens[..at]
            .iter()
            .rev()
            .take_while(|token| matches!(**token, "export" | "declare"))
            .any(|token| *token == "export");
        return Some(Shape::Owner(Owner {
            kind: if tokens[at] == "type" {
                "type"
            } else {
                "object"
            },
            name: tokens.get(at + 1).copied().filter(|token| is_name(token)),
            declared_exported: exported,
        }));
    }
    let property = tokens.first().is_some_and(|token| is_name(token))
        && !tokens
            .iter()
            .any(|token| matches!(*token, "." | "private" | "return" | "this"));
    property.then_some(Shape::Nested)
}

/// Whether an export statement of the module names `name`.
fn published_by(code: &str, name: &str) -> bool {
    words(code).any(|(at, word)| match word {
        "export" => export_names(code, at, name),
        "exports" => commonjs_names(code, at, name),
        _ => false,
    })
}

/// Every identifier of `code` with its offset.
fn words(code: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut begin: Option<usize> = None;
    code.char_indices()
        .chain(std::iter::once((code.len(), ' ')))
        .filter_map(move |(index, character)| {
            if is_identifier(character) {
                begin.get_or_insert(index);
                None
            } else {
                begin.take().map(|start| (start, &code[start..index]))
            }
        })
}

/// Whether the `export` statement at `at` names `name`: in its local clause, or in what an
/// exported declaration hands out — a class or function header, a binding's initialiser, a
/// default or `export =` expression.
fn export_names(code: &str, at: usize, name: &str) -> bool {
    if code[..at].trim_end().ends_with('.') {
        return false;
    }
    let after = &code[at + "export".len()..];
    let rest = after.trim_start();
    let clause = rest
        .strip_prefix("type")
        .map(str::trim_start)
        .filter(|tail| tail.starts_with('{'))
        .unwrap_or(rest);
    if let Some(clause) = clause.strip_prefix('{') {
        let Some(close) = clause.find('}') else {
            return false;
        };
        if clause[close + 1..].trim_start().starts_with("from") {
            return false;
        }
        return clause[..close].split(',').any(|entry| {
            let entry = entry.trim();
            let entry = entry
                .strip_prefix("type")
                .filter(|tail| tail.starts_with(char::is_whitespace))
                .map_or(entry, str::trim_start);
            entry.split_whitespace().next() == Some(name)
        });
    }
    if rest.starts_with('*') {
        return false;
    }
    let declaration = words(rest)
        .map(|(_, word)| word)
        .find(|word| !matches!(*word, "default" | "declare" | "abstract" | "async"));
    let end = if matches!(
        declaration,
        Some("class" | "interface" | "function" | "namespace" | "module" | "enum")
    ) {
        head_end(code, at)
    } else {
        statement_end(code, at)
    };
    has_word(&code[at..end], name)
}

/// Whether the `CommonJS` assignment through `exports` at `at` names `name`:
/// `module.exports = Owner`, `module.exports = { Owner }`, `exports.Owner = Owner`.
fn commonjs_names(code: &str, at: usize, name: &str) -> bool {
    let before = code[..at].trim_end();
    if let Some(receiver) = before.strip_suffix('.') {
        let receiver = receiver.trim_end();
        let through_module = receiver.strip_suffix("module").is_some_and(|ahead| {
            !ahead
                .chars()
                .next_back()
                .is_some_and(|c| is_identifier(c) || c == '.')
        });
        if !through_module {
            return false;
        }
    }
    has_word(&code[at..statement_end(code, at)], name)
}

/// Where a class, function or namespace header that starts at `from` opens its body.
fn head_end(code: &str, from: usize) -> usize {
    let mut round = 0_i32;
    let mut angle = 0_i32;
    let mut after_word = false;
    for (offset, character) in code[from..].char_indices() {
        let at = from + offset;
        match character {
            '(' | '[' => round += 1,
            ')' | ']' => round -= 1,
            '<' if round == 0 && after_word => angle += 1,
            '>' if angle > 0 && !code[..at].ends_with(['=', '-']) => angle -= 1,
            '{' | ';' if round <= 0 && angle == 0 => return at,
            _ => {}
        }
        after_word = is_identifier(character);
    }
    code.len()
}

/// Where the statement that starts at `from` ends: a `;` or a line break outside brackets that
/// nothing continues, or the close of the enclosing block.
fn statement_end(code: &str, from: usize) -> usize {
    let mut depth = 0_i32;
    let mut last = ' ';
    for (offset, character) in code[from..].char_indices() {
        let at = from + offset;
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return at;
                }
            }
            ';' if depth == 0 => return at,
            '\n' if depth == 0 && !continues(last) && !continued(&code[at + 1..]) => return at,
            _ => {}
        }
        if !character.is_whitespace() {
            last = character;
        }
    }
    code.len()
}

/// A line ending in an operator or an opening goes on.
const fn continues(last: char) -> bool {
    matches!(
        last,
        '=' | ','
            | '('
            | '['
            | '{'
            | ':'
            | '?'
            | '+'
            | '-'
            | '*'
            | '/'
            | '|'
            | '&'
            | '.'
            | '>'
            | '<'
            | '!'
    )
}

/// A next line starting with `.`, `?` or `:` continues the expression above it.
fn continued(next: &str) -> bool {
    next.trim_start().starts_with(['.', '?', ':'])
}

#[cfg(test)]
mod tests {
    use super::{
        Shape, classify, header_before, identity_call, open_brace, published_by, top_tokens,
        visibility,
    };

    fn owner_at(code: &str, marker: &str) -> Option<(&'static str, Option<String>, bool)> {
        let at = code.find(marker)?;
        let open = open_brace(code, at)?;
        let header = header_before(code, open);
        let tokens = top_tokens(header);
        match classify(&tokens).or_else(|| identity_call(header, &tokens))? {
            Shape::Owner(owner) => Some((
                owner.kind,
                owner.name.map(str::to_owned),
                owner.declared_exported,
            )),
            Shape::Nested => Some(("nested", None, false)),
        }
    }

    #[test]
    fn headers_name_their_owner_and_its_export() {
        let class = |name: Option<&'static str>, exported: bool| Some(("class", name, exported));
        let cases = [
            ("export class A {\n  zz() {}\n}\n", class(Some("A"), true)),
            (
                "@Dec({ a: 1 })\nexport class A {\n  zz() {}\n}\n",
                class(Some("A"), true),
            ),
            (
                "export class Box<T extends { a: number }> extends B<Map<string, number>> {\n  zz() {}\n}\n",
                class(Some("Box"), true),
            ),
            ("export default class {\n  zz() {}\n}\n", class(None, true)),
            (
                "export const W = class {\n  zz() {}\n}\n",
                class(Some("W"), true),
            ),
            (
                "module.exports = class {\n  zz() {}\n}\n",
                class(None, true),
            ),
            (
                "class A extends B {\n  zz() {}\n}\n",
                class(Some("A"), false),
            ),
            (
                "export interface I {\n  zz: string\n}\n",
                Some(("interface", Some("I"), true)),
            ),
            (
                "export const api = {\n  zz() {},\n}\n",
                Some(("object", Some("api"), true)),
            ),
            (
                "export type T = {\n  zz: number\n}\n",
                Some(("type", Some("T"), true)),
            ),
            (
                "export default {\n  zz() {},\n}\n",
                Some(("object", None, true)),
            ),
            (
                "const local = {\n  zz() {},\n}\n",
                Some(("object", Some("local"), false)),
            ),
            (
                "export const x = 1\nconst local = {\n  zz() {},\n}\n",
                Some(("object", Some("local"), false)),
            ),
            (
                "const o = {\n  inner: {\n    zz() {},\n  },\n}\n",
                Some(("nested", None, false)),
            ),
            (
                "class A {\n  static defaults = {\n    zz() {},\n  }\n}\n",
                Some(("nested", None, false)),
            ),
            ("export function f() {\n  function zz() {}\n}\n", None),
            ("function f() {\n  this.x = {\n    zz() {},\n  }\n}\n", None),
            (
                "export default defineThing({\n  zz() {},\n})\n",
                Some(("object", None, true)),
            ),
            (
                "export const o = Object.freeze({\n  zz() {},\n})\n",
                Some(("object", Some("o"), true)),
            ),
            (
                "const o = Object.freeze({\n  zz() {},\n})\n",
                Some(("object", Some("o"), false)),
            ),
            (
                "function f() {\n  register({\n    zz() {},\n  })\n}\n",
                None,
            ),
            ("export const o = register({\n  zz() {},\n})\n", None),
            (
                "register({ a() {} })\nexport const o = {\n  zz() {},\n}\n",
                Some(("object", Some("o"), true)),
            ),
            (
                "register({ a() {} })\nexport class A {\n  zz() {}\n}\n",
                Some(("class", Some("A"), true)),
            ),
            ("if (a > b) {\n  function zz() {}\n}\n", None),
        ];
        for (code, expected) in cases {
            let expected =
                expected.map(|(kind, name, exported)| (kind, name.map(str::to_owned), exported));
            assert_eq!(owner_at(code, "zz"), expected, "{code}");
        }
    }

    #[test]
    fn export_statements_publish_what_they_name() {
        for code in [
            "class A {}\nexport { A }\n",
            "class A {}\nexport { B, A as C }\n",
            "class A {}\nexport type { A }\n",
            "class A {}\nexport { type A }\n",
            "class A {}\nexport default A\n",
            "class A {}\nexport = A\n",
            "class A {}\nexport default { A }\n",
            "class A {}\nexport class B extends A {}\n",
            "class A {}\nexport const shared = new A()\n",
            "class A {}\nmodule.exports = A\n",
            "class A {}\nmodule.exports = {\n  A,\n}\n",
            "class A {}\nmodule.exports.B = A\n",
            "class A {}\nexports.A = A\n",
            "class A {}\nObject.assign(module.exports, { A })\n",
        ] {
            assert!(published_by(code, "A"), "{code}");
        }
        for code in [
            "class A {}\nexport { A } from './elsewhere'\n",
            "class A {}\nexport * from './elsewhere'\n",
            "class A {}\nexport { B }\n",
            "class A {}\nexport class B {\n  zz() { return new A() }\n}\n",
            "class A {}\nexport function f() {\n  return new A()\n}\n",
            "class A {}\nthing.exports = A\n",
            "class AB {}\nexport { AB }\n",
        ] {
            assert!(!published_by(code, "A"), "{code}");
        }
    }

    #[test]
    fn private_and_hash_members_are_not_reachable_and_protected_ones_are() {
        let code = "class A {\n  private p() {}\n  #h() {}\n  protected q() {}\n  r() {}\n  private s = 1; t = 2\n}\n";
        let at = |name: &str| code.find(name).unwrap_or_default();
        assert_eq!(visibility(code, at("p()"), "p"), None);
        assert_eq!(visibility(code, at("h()"), "h"), None);
        assert_eq!(visibility(code, at("q()"), "q"), Some("protected"));
        assert_eq!(visibility(code, at("r()"), "r"), Some("public"));
        assert_eq!(visibility(code, at("s ="), "s"), None);
        assert_eq!(visibility(code, at("t ="), "t"), Some("public"));
    }
}
