//! JavaScript and TypeScript scopes, read from blanked code.
//!
//! A function's parameters are visible over the function, parameter list included; `var` over
//! the innermost function; `let`, `const` and `class` over the innermost block (a `for` head's
//! over its loop); a function declaration over the block it is written in, which has to be a
//! function body or the module (in a nested block, sloppy code also hoists it). The binding forms
//! are enumerated, destructuring patterns included; a bare name in any other position is a read,
//! and so is an assignment to one, which writes the binding the name resolves to.
//!
//! Some positions bind nothing: an object or class member's own name, an object key, an export
//! alias, a label, a private name, and — in JSX — attribute names and intrinsic element names.
//! A component's tag (`<Widget />`) is a read.

use super::text::Text;
use super::{Scopes, Shape, Visible};
use crate::lexical::JsxLayout;

/// Keywords before a `(` that make it a control head, never a parameter list.
const CONTROL: [&str; 14] = [
    "if", "for", "while", "switch", "with", "return", "typeof", "await", "yield", "in", "of",
    "new", "else", "case",
];

/// Words after which a `function` keyword starts an expression, not a declaration.
const OPERAND_WORDS: [&str; 13] = [
    "return",
    "typeof",
    "new",
    "void",
    "await",
    "yield",
    "case",
    "in",
    "of",
    "delete",
    "throw",
    "instanceof",
    "extends",
];

/// Modifiers a class member's name may follow.
const MODIFIERS: [&str; 12] = [
    "static",
    "readonly",
    "public",
    "private",
    "protected",
    "abstract",
    "declare",
    "override",
    "async",
    "get",
    "set",
    "accessor",
];

/// A function: its parameter list (or single arrow parameter) and its body.
#[derive(Debug, Clone, Copy)]
struct Function {
    /// The parameter list's `(` and `)`; for `x => ...`, the parameter's own extent.
    params: (usize, usize),
    /// The body, from its `{` (or its expression) to past its end.
    body: (usize, usize),
    /// A `catch` clause: its parameter is scoped like a function's, but a `var` in it is not.
    catch: bool,
}

impl Function {
    fn scope(self) -> Visible {
        Visible::Range(self.params.0, self.body.1)
    }
}

/// What a destructuring pattern binds through.
#[derive(Debug, Clone, Copy)]
enum Root {
    /// `const`, `let` or `var`: a binding visible over this scope.
    Declaration(Option<Visible>),
    /// A parameter: visible over the function.
    Parameter(Visible),
    /// An assignment (`[a, b] = ...`, `({ a } = ...)`): it writes existing bindings.
    Assignment,
}

/// One script file's scopes.
pub(super) struct Script<'t> {
    text: &'t Text<'t>,
    typescript: bool,
    jsx: Option<JsxLayout>,
    functions: Vec<Function>,
}

impl<'t> Script<'t> {
    pub(super) fn new(text: &'t Text<'t>, path: &str, source: &str) -> Self {
        let typescript = std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "ts" | "tsx" | "mts" | "cts"
                )
            });
        let mut script = Self {
            text,
            typescript,
            jsx: crate::lexical::jsx_layout(path, source),
            functions: Vec::new(),
        };
        script.functions = script.find_functions();
        script
    }

    /// Every function whose parameters and body this reading bounds.
    fn find_functions(&self) -> Vec<Function> {
        let text = self.text;
        let mut found = Vec::new();
        for &(open, close) in text.pairs() {
            if text.byte(open) != b'(' || close >= text.code.len() {
                continue;
            }
            if let Some(body) = self.parameter_body(open, close) {
                found.push(Function {
                    params: (open, close),
                    body,
                    catch: text.word_before(open) == "catch",
                });
            }
        }
        for (arrow, _) in text.code.match_indices("=>") {
            let word = text.word_before(arrow);
            if word.is_empty() {
                continue;
            }
            let start = text.head(arrow).len() - word.len();
            if text.head(start).ends_with(':') {
                // A TypeScript return type, `(x): T => ...`: the list is read above.
                continue;
            }
            if let Some(body) = self.arrow_body(arrow) {
                found.push(Function {
                    params: (start, start + word.len()),
                    body,
                    catch: false,
                });
            }
        }
        found
    }

    /// The body after the parameter list `open..=close`, when it is one: a `function`'s, a
    /// `catch` clause's, an arrow's, or a method's.
    fn parameter_body(&self, open: usize, close: usize) -> Option<(usize, usize)> {
        let text = self.text;
        let before = text.word_before(open);
        let head = text.head(open);
        let mut lead = text.head(head.len() - before.len());
        if let Some(rest) = lead.strip_suffix('*') {
            lead = rest.trim_end();
        }
        let function = before == "function" || text.word_before(lead.len()) == "function";
        if before == "catch" {
            let brace = text.next_code(close + 1);
            return (text.byte(brace) == b'{')
                .then(|| text.close_of(brace).map(|end| (brace, end + 1)))
                .flatten();
        }
        let after = self.after_return_type(close)?;
        if text.code[after..].starts_with("=>") {
            return self.arrow_body(after);
        }
        if text.byte(after) != b'{' {
            return None;
        }
        let method =
            (!before.is_empty() && !CONTROL.contains(&before)) || head.ends_with([']', '>', '*']);
        if function || method {
            return text.close_of(after).map(|end| (after, end + 1));
        }
        None
    }

    /// Past a parameter list's `)`: where its body or `=>` starts, past a TypeScript return type
    /// written on the same line. `None` when a return type cannot be read with certainty.
    fn after_return_type(&self, close: usize) -> Option<usize> {
        let text = self.text;
        let after = text.next_code(close + 1);
        if !(self.typescript && text.byte(after) == b':' && text.byte(after + 1) != b':') {
            return Some(after);
        }
        let start = text.next_code(after + 1);
        if text.byte(start) == b'{' {
            return None;
        }
        let end = text.line_end(start);
        let mut angles = 0_u32;
        let mut index = start;
        while index < end {
            match text.byte(index) {
                b'<' => angles += 1,
                b'>' if text.byte(index.saturating_sub(1)) == b'=' && angles == 0 => {
                    return Some(index - 1);
                }
                b'>' => angles = angles.saturating_sub(1),
                b'{' if angles == 0 => return Some(index),
                b'(' | b'[' | b'{' => {
                    index = text.close_of(index)? + 1;
                    continue;
                }
                b';' | b',' | b')' | b']' | b'}' => return None,
                _ => {}
            }
            index += 1;
        }
        None
    }

    /// The body of the arrow whose `=>` is at `arrow`: a block, or an expression ending at a `,`
    /// or `;` at its own level, at the bracket around it, or — outside every bracket — at a line
    /// break the next line does not continue.
    fn arrow_body(&self, arrow: usize) -> Option<(usize, usize)> {
        let text = self.text;
        let start = text.next_code(arrow + 2);
        if text.byte(start) == b'{' {
            return text.close_of(start).map(|end| (start, end + 1));
        }
        let limit = text
            .innermost(start)
            .map_or(text.code.len(), |(_, close)| close);
        let bracketed = text.bracketed(start);
        let end = text
            .scan_flat(start, limit, |index, byte| {
                matches!(byte, b',' | b';')
                    || (byte == b'\n' && !bracketed && !continues(text, index))
            })
            .unwrap_or(limit);
        Some((start, end))
    }

    /// The function whose parameter list opens at `open`.
    fn function_with_params(&self, open: usize) -> Option<Function> {
        self.functions
            .iter()
            .copied()
            .find(|function| function.params.0 == open)
    }

    /// The innermost function around `at`, or the module.
    fn function_scope(&self, at: usize) -> Visible {
        self.functions
            .iter()
            .filter(|function| !function.catch && function.params.0 <= at && at < function.body.1)
            .min_by_key(|function| function.body.1 - function.params.0)
            .map_or(Visible::Module, |function| function.scope())
    }

    /// The block a `let`, `const` or `class` declaration written at `keyword` is visible over.
    fn block_scope(&self, keyword: usize) -> Option<Visible> {
        let text = self.text;
        let Some((open, close)) = text.innermost(keyword) else {
            return Some(Visible::Module);
        };
        match text.byte(open) {
            b'{' => Some(Visible::Range(open, close + 1)),
            b'(' if text.word_before(open) == "for"
                || (text.word_before(open) == "await"
                    && text.word_before(text.head(open).len() - 5) == "for") =>
            {
                Some(Visible::Range(open, self.loop_end(close)))
            }
            _ => None,
        }
    }

    /// Where the loop whose head closes at `close` ends.
    fn loop_end(&self, close: usize) -> usize {
        let text = self.text;
        let body = text.next_code(close + 1);
        if text.byte(body) == b'{' {
            return text.close_of(body).map_or(text.code.len(), |end| end + 1);
        }
        text.scan_flat(body, text.code.len(), |_, byte| byte == b';')
            .map_or_else(|| text.line_end(body), |end| end + 1)
    }

    fn binds(visible: Option<Visible>) -> Shape {
        visible.map_or(Shape::Unknown, |visible| Shape::Binds {
            visible,
            write: false,
        })
    }

    /// A tag's own names in JSX: an element's (a component's is a read, an intrinsic element's
    /// binds nothing) and its attributes' (bind nothing).
    fn jsx_name(&self, at: usize) -> Option<Shape> {
        let layout = self.jsx.as_ref()?;
        let (start, _) = layout
            .tags
            .iter()
            .copied()
            .filter(|(start, end)| *start < at && at < *end)
            .max_by_key(|(start, _)| *start)?;
        let contained = layout
            .containers
            .iter()
            .any(|(open, close)| start < *open && *open < at && at < *close);
        if contained {
            return None;
        }
        let between = self.text.code[start..at].trim_start_matches('<');
        let between = between.trim_start_matches('/').trim();
        if between.contains('<') {
            // A type argument of the element (`<Select<Item> />`).
            return Some(Shape::Read);
        }
        if !between.is_empty() {
            return Some(Shape::Inert);
        }
        let component = self.text.code[at..]
            .chars()
            .next()
            .is_some_and(char::is_uppercase)
            || self.text.code[at..]
                .trim_start_matches(super::text::word_character)
                .starts_with('.');
        Some(if component { Shape::Read } else { Shape::Inert })
    }

    /// Whether the `{` at `open` opens a JSX expression container.
    fn container(&self, open: usize) -> bool {
        self.jsx
            .as_ref()
            .is_some_and(|layout| layout.containers.iter().any(|(start, _)| *start == open))
    }

    /// Whether the `{` at `open` opens a class, interface or enum body: reading back over its
    /// header (`class A extends B<C> implements D`) reaches one of those keywords.
    fn member_body(&self, open: usize) -> bool {
        let text = self.text;
        let mut cursor = open;
        for _ in 0..64 {
            let head = text.head(cursor);
            if head.ends_with([')', ']']) {
                let Some(start) = text.open_of(head.len() - 1) else {
                    return false;
                };
                cursor = start;
                continue;
            }
            let word = text.word_before(cursor);
            match word {
                "class" | "interface" | "enum" => return true,
                "" if head.ends_with(['<', '>', ',', '.', '&', '|']) => cursor = head.len() - 1,
                "" => return false,
                _ if CONTROL.contains(&word)
                    || matches!(word, "function" | "do" | "try" | "finally" | "return") =>
                {
                    return false;
                }
                _ => cursor = head.len() - word.len(),
            }
        }
        false
    }

    /// Whether the `{` at `open` opens an object literal (or a type literal) rather than a block.
    fn object_literal(&self, open: usize) -> bool {
        let text = self.text;
        let head = text.head(open);
        if head.ends_with("=>") {
            return false;
        }
        if head.ends_with(':') {
            let line = text.line_start(open);
            let statement = text.code[line..head.len()].trim_start();
            return !(statement.starts_with("case ")
                || statement.starts_with("default")
                || text.word_before(head.len() - 1) == "default");
        }
        head.ends_with([
            '=', '(', ',', '[', '?', '!', '&', '|', '.', '+', '-', '<', '>',
        ]) || matches!(
            text.word_before(open),
            "return" | "default" | "yield" | "await" | "typeof" | "in" | "of" | "throw"
        )
    }

    /// Whether the object literal at `open` is a module's public shape: `module.exports = {..}`,
    /// `exports.x = {..}`, `export default {..}`, an exported `const` / `let` / `var`.
    fn public_shape(&self, open: usize) -> bool {
        let text = self.text;
        let head = text.head(open);
        if text.word_before(open) == "default"
            && text.word_before(head.len() - "default".len()) == "export"
        {
            return true;
        }
        if !head.ends_with('=') || head.ends_with("==") {
            return false;
        }
        let line = text.line_start(head.len() - 1);
        let target = text.code[line..head.len() - 1].trim();
        let mut words = target.split_whitespace();
        target == "module.exports"
            || target.starts_with("module.exports.")
            || target.starts_with("exports.")
            || (words.next() == Some("export")
                && matches!(words.next(), Some("const" | "let" | "var")))
    }

    /// What destructuring pattern the bracket `open..=close` is, if it is one.
    fn pattern(&self, open: usize, close: usize) -> Option<Root> {
        let text = self.text;
        let head = text.head(open);
        let keyword_at = head.len() - text.word_before(open).len();
        match text.word_before(open) {
            "var" => return Some(Root::Declaration(Some(self.function_scope(open)))),
            "let" | "const" => return Some(Root::Declaration(self.block_scope(keyword_at))),
            _ => {}
        }
        if head.ends_with(['(', ','])
            && let Some((outer, _)) = text.innermost(open)
            && let Some(function) = self.function_with_params(outer)
        {
            return Some(Root::Parameter(function.scope()));
        }
        let after = text.tail(close + 1);
        let assigned =
            after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>");
        if assigned || matches!(text.word_after(close + 1), "of" | "in") {
            if head.ends_with(',')
                && let Some((keyword, word)) = self.declarator(open)
            {
                return Some(Root::Declaration(if word == "var" {
                    Some(self.function_scope(keyword))
                } else {
                    self.block_scope(keyword)
                }));
            }
            return Some(Root::Assignment);
        }
        None
    }

    /// An element of the destructuring pattern opening at `open`.
    fn pattern_element(&self, at: usize, end: usize, open: usize, root: Root) -> Shape {
        let text = self.text;
        let prefix = element_prefix(text, open, at);
        let tail = text.tail(end);
        if prefix.contains('=') {
            return Shape::Read;
        }
        let brace = text.byte(open) == b'{';
        let rest = prefix.is_empty() || prefix == "...";
        let shorthand = brace && rest && tail.starts_with([',', '}', '=']);
        let target = if brace {
            if rest && tail.starts_with(':') && !tail.starts_with("::") {
                return Shape::Inert;
            }
            shorthand || prefix.ends_with(':')
        } else {
            rest
        };
        if !target {
            return Shape::Unknown;
        }
        match root {
            Root::Declaration(visible) => Self::binds(visible),
            Root::Parameter(visible) => Self::binds(Some(visible)),
            Root::Assignment if shorthand => Shape::Unknown,
            Root::Assignment => Shape::Read,
        }
    }

    /// A name directly in a function's parameter list.
    fn parameter(&self, at: usize, end: usize, function: Function) -> Shape {
        let text = self.text;
        let prefix = element_prefix(text, function.params.0, at);
        if prefix.contains(['=', ':']) {
            return Shape::Read;
        }
        let bare = prefix
            .split_whitespace()
            .all(|word| word == "..." || MODIFIERS.contains(&word));
        let tail = text.tail(end);
        if bare && (tail.is_empty() || tail.starts_with([',', ')', '=', ':', '?'])) {
            return Self::binds(Some(function.scope()));
        }
        Shape::Unknown
    }

    /// A name in an object literal: a key, a method's name, a shorthand property, or a value.
    fn property(&self, at: usize, end: usize, open: usize) -> Shape {
        let text = self.text;
        let head = text.head(at);
        let tail = text.tail(end);
        let element_start = head.ends_with(['{', ',']);
        if element_start {
            if tail.starts_with(':') && !tail.starts_with("::") {
                return Shape::Inert;
            }
            if tail.starts_with(['(', '<']) {
                return Shape::Inert;
            }
            if tail.starts_with(['}', ',']) {
                return Shape::Shorthand {
                    public: self.public_shape(open),
                };
            }
            return Shape::Unknown;
        }
        if head.ends_with('*') || matches!(text.word_before(at), "get" | "set" | "async") {
            return Shape::Inert;
        }
        Shape::Read
    }

    /// A name in a class, interface or enum body: a member's own name, or a read in an
    /// initializer, a type or a decorator.
    fn member(&self, at: usize) -> Shape {
        let text = self.text;
        let head = text.head(at);
        let after_value = head.ends_with(|character: char| {
            super::text::word_character(character) || matches!(character, ')' | ']')
        });
        let named = head.ends_with(['{', ';', '}', ',', '*'])
            || MODIFIERS.contains(&text.word_before(at))
            || (text.line_break_before(at) && after_value);
        if named { Shape::Inert } else { Shape::Read }
    }

    /// Reading back from a `,` in a declaration: the `var` / `let` / `const` keyword the
    /// statement starts with, and where it is.
    fn declarator(&self, at: usize) -> Option<(usize, &'static str)> {
        let text = self.text;
        let floor = text.innermost(at).map_or(0, |(open, _)| open + 1);
        let mut cursor = at;
        for _ in 0..4096 {
            let head = text.head(cursor);
            if head.len() <= floor {
                return None;
            }
            if text.line_break_before(cursor) && !continues(text, head.len()) {
                return None;
            }
            if head.ends_with([')', ']', '}']) {
                cursor = text.open_of(head.len() - 1)?;
                continue;
            }
            if head.ends_with([';', '{', '(', '[', '<']) {
                return None;
            }
            let word = text.word_before(cursor);
            match word {
                "var" => return Some((head.len() - 3, "var")),
                "let" => return Some((head.len() - 3, "let")),
                "const" => return Some((head.len() - 5, "const")),
                "" => cursor = head.len() - head.chars().next_back().map_or(1, char::len_utf8),
                _ => cursor = head.len() - word.len(),
            }
        }
        None
    }

    /// The name after `function` (or `function*`) at `at`.
    fn function_name(&self, at: usize, keyword: usize) -> Shape {
        let text = self.text;
        let mut before = text.head(keyword);
        if text.word_before(keyword) == "async" {
            before = text.head(before.len() - "async".len());
        }
        let expression = before.ends_with([
            '=', '(', ',', ':', '?', '[', '!', '&', '|', '+', '-', '*', '/', '%', '^', '~', '<',
            '>',
        ]) || OPERAND_WORDS.contains(&text.word_before(before.len()));
        if expression {
            let own = text.code[at..]
                .find('(')
                .and_then(|offset| self.function_with_params(at + offset));
            return Self::binds(own.map(|function| Visible::Range(at, function.body.1)));
        }
        match text.innermost(keyword) {
            None => Shape::Binds {
                visible: Visible::Module,
                write: false,
            },
            Some((open, close))
                if self
                    .functions
                    .iter()
                    .any(|function| function.body.0 == open) =>
            {
                Shape::Binds {
                    visible: Visible::Range(open, close + 1),
                    write: false,
                }
            }
            Some(_) => Shape::Unknown,
        }
    }

    /// The name after `class` at `at`.
    fn class_name(&self, keyword: usize) -> Shape {
        let text = self.text;
        let before = text.head(keyword);
        let expression = before.ends_with(['=', '(', ',', ':', '?', '[', '!', '&', '|'])
            || OPERAND_WORDS.contains(&text.word_before(before.len()));
        if expression {
            return Shape::Unknown;
        }
        Self::binds(self.block_scope(keyword))
    }

    /// A name inside the bracket `open..=close`, when the bracket decides what it is.
    fn bracketed(&self, at: usize, end: usize, open: usize, close: usize) -> Option<Shape> {
        let text = self.text;
        match text.byte(open) {
            b'(' => self
                .function_with_params(open)
                .map(|function| self.parameter(at, end, function)),
            b'[' => self
                .pattern(open, close)
                .map(|root| self.pattern_element(at, end, open, root)),
            b'{' => {
                if self.container(open) {
                    return None;
                }
                if self.member_body(open) {
                    return Some(self.member(at));
                }
                if text.word_before(open) == "export" && text.word_after(close + 1) != "from" {
                    return Some(if text.word_before(at) == "as" {
                        Shape::Inert
                    } else {
                        Shape::Read
                    });
                }
                if let Some(root) = self.pattern(open, close) {
                    return Some(self.pattern_element(at, end, open, root));
                }
                self.object_literal(open)
                    .then(|| self.property(at, end, open))
            }
            _ => None,
        }
    }

    /// A name a keyword before it declares.
    fn declared(&self, at: usize) -> Option<Shape> {
        let text = self.text;
        let word = text.word_before(at);
        let keyword = text.head(at).len() - word.len();
        if text.head(keyword).ends_with('.') {
            // A member named like a keyword (`options.type`), not the keyword.
            return None;
        }
        let same_line = !text.line_break_before(at);
        Some(match word {
            "var" => Self::binds(Some(self.function_scope(at))),
            "let" | "const" => Self::binds(self.block_scope(keyword)),
            "function" => self.function_name(at, keyword),
            "class" => self.class_name(keyword),
            "enum" | "interface" | "namespace" | "module" | "type" | "declare" | "infer"
            | "import"
                if same_line =>
            {
                Shape::Unknown
            }
            "" if text.head(at).ends_with('*') => {
                let star = text.head(at).len() - 1;
                if text.word_before(star) == "function" {
                    self.function_name(at, star - "function".len())
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }

    fn classify(&self, at: usize, end: usize) -> Shape {
        let text = self.text;
        if let Some(shape) = self.jsx_name(at) {
            return shape;
        }
        if text.head(at).ends_with('#') {
            return Shape::Inert;
        }
        if matches!(text.word_before(at), "break" | "continue") && !text.line_break_before(at) {
            // The label a `break` or `continue` names lives in no scope of values.
            return Shape::Inert;
        }
        if let Some(shape) = self.declared(at) {
            return shape;
        }
        let tail = text.tail(end);
        if tail.starts_with("=>") {
            return Self::binds(
                self.functions
                    .iter()
                    .find(|function| function.params.0 == at)
                    .map(|function| function.scope()),
            );
        }
        let inner = text.innermost(at);
        if let Some((open, close)) = inner
            && let Some(shape) = self.bracketed(at, end, open, close)
        {
            return shape;
        }
        let head = text.head(at);
        let block = inner.is_none_or(|(open, _)| text.byte(open) == b'{');
        if block
            && tail.starts_with(':')
            && !tail.starts_with("::")
            && (head.is_empty()
                || head.ends_with([';', '{', '}'])
                || (text.line_break_before(at) && !continues(text, at)))
        {
            return Shape::Inert;
        }
        if head.ends_with(',')
            && let Some((keyword, word)) = self.declarator(at)
        {
            return if word == "var" {
                Self::binds(Some(self.function_scope(keyword)))
            } else {
                Self::binds(self.block_scope(keyword))
            };
        }
        if head.ends_with('<') {
            let before = text.head(head.len() - 1);
            let declaring = text.word_before(before.len() - text.word_before(head.len() - 1).len());
            if matches!(declaring, "function" | "class" | "interface" | "type") {
                return Shape::Unknown;
            }
        }
        Shape::Read
    }
}

impl Scopes for Script<'_> {
    fn shape(&self, at: usize, end: usize) -> Shape {
        self.classify(at, end)
    }

    fn covers(&self, visible: Visible, at: usize) -> bool {
        match visible {
            Visible::Module => true,
            Visible::Range(start, end)
            | Visible::ClassBody(start, end)
            | Visible::Comprehension(start, end) => start <= at && at < end,
        }
    }

    fn function_at(&self, at: usize) -> Visible {
        self.function_scope(at)
    }

    fn statement_scope(&self, _at: usize) -> Visible {
        Visible::Module
    }
}

/// Whether the line break at or just before `index` continues the statement: the code before
/// it ends with an operator or an opening, or the line after it starts with one.
fn continues(text: &Text<'_>, index: usize) -> bool {
    let before = text.head(index);
    let after = text.tail(index);
    before.ends_with([
        ',', '=', '(', '[', '{', '+', '-', '*', '/', '%', '&', '|', '^', '!', '?', ':', '<', '>',
        '.',
    ]) || after.starts_with([
        ',', '.', '?', ':', '+', '-', '*', '/', '%', '&', '|', '^', '=', '<', '>', ')', ']', '}',
    ])
}

/// The element `at` is in, inside the bracket opening at `open`: from after the last comma at
/// the bracket's own level (or the bracket) up to `at`, trimmed.
fn element_prefix<'a>(text: &Text<'a>, open: usize, at: usize) -> &'a str {
    let mut start = open + 1;
    let mut index = start;
    while let Some(comma) = text.scan_flat(index, at, |_, byte| byte == b',') {
        start = comma + 1;
        index = comma + 1;
    }
    text.code[start..at].trim()
}
