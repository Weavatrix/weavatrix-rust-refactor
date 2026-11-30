//! Python scopes, read from blanked code.
//!
//! A `def` body, a `lambda` body and a comprehension each have their own scope; a class body has
//! one its functions do not see. A name bound anywhere in a function is local to all of it, so a
//! binding's scope is the innermost of those around it. Blocks are bounded by indentation: a
//! block ends at the first line, neither blank nor continuing a bracket or a backslash, indented
//! no deeper than its header.
//!
//! The binding forms are enumerated: a `def` or `class` name, a parameter, an assignment or
//! augmented or annotated assignment target, a `for` target, a `with` / `except` `as` target, a
//! walrus, `del`, an `import`. `global` makes a function's bindings the module's; `nonlocal` and
//! a `case` pattern are not followed. Anything else written as a bare name is a read.

use super::text::{Text, word_character};
use super::{Scopes, Shape, Visible};

/// Statement keywords whose header ends at a `:`, after which a simple statement may follow on
/// the same line.
const COMPOUND: [&str; 14] = [
    "if", "elif", "else", "for", "while", "with", "try", "except", "finally", "def", "class",
    "async", "match", "case",
];

/// Keywords that end a target list when read backwards.
const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// A `def` or `class` block.
struct Block {
    /// A `def`'s parameter list, bracket to bracket.
    params: Option<(usize, usize)>,
    /// From just past the header's `:` to the end of the block.
    body: (usize, usize),
    class: bool,
}

/// A `lambda`: its parameters, from after the keyword to the `:`, and its body.
struct Lambda {
    params: (usize, usize),
    body: (usize, usize),
}

/// A comprehension: its brackets, and its first iterable, which the enclosing scope evaluates.
struct Comprehension {
    range: (usize, usize),
    iterable: (usize, usize),
}

/// One Python file's scopes.
pub(super) struct Python<'t> {
    text: &'t Text<'t>,
    blocks: Vec<Block>,
    lambdas: Vec<Lambda>,
    comprehensions: Vec<Comprehension>,
}

/// Whether the `length` bytes at `at` are a whole word.
fn whole_word(code: &str, at: usize, length: usize) -> bool {
    let before = code[..at].chars().next_back();
    let after = code[at + length..].chars().next();
    !before.is_some_and(word_character) && !after.is_some_and(word_character)
}

/// Every whole-word occurrence of `word` in `code`.
fn words<'c>(code: &'c str, word: &'c str) -> impl Iterator<Item = usize> + 'c {
    code.match_indices(word)
        .map(|(at, _)| at)
        .filter(move |at| whole_word(code, *at, word.len()))
}

impl<'t> Python<'t> {
    pub(super) fn new(text: &'t Text<'t>) -> Self {
        Self {
            text,
            blocks: blocks(text),
            lambdas: lambdas(text),
            comprehensions: comprehensions(text),
        }
    }

    /// The scope a binding written at `at` lives in.
    fn scope_at(&self, at: usize) -> Visible {
        let block = self
            .blocks
            .iter()
            .filter(|block| block.body.0 <= at && at < block.body.1)
            .map(|block| {
                let (start, end) = block.body;
                (end - start, block.class, start, end)
            });
        let lambda = self
            .lambdas
            .iter()
            .filter(|lambda| lambda.body.0 <= at && at < lambda.body.1)
            .map(|lambda| {
                (
                    lambda.body.1 - lambda.body.0,
                    false,
                    lambda.body.0,
                    lambda.body.1,
                )
            });
        match block.chain(lambda).min_by_key(|(size, ..)| *size) {
            Some((_, true, start, end)) => Visible::ClassBody(start, end),
            Some((_, false, start, end)) => Visible::Range(start, end),
            None => Visible::Module,
        }
    }

    /// The offset where the simple statement holding `at` starts: past the logical line's
    /// indentation, a `;` and a compound statement's header.
    fn statement_start(&self, at: usize) -> usize {
        let text = self.text;
        let mut line = text.line_start(at);
        while line > 0 && (text.bracketed(line) || continued(text.code, line)) {
            line = text.line_start(line - 1);
        }
        let mut start = text.next_code(line);
        let mut index = start;
        while let Some(found) = text.scan_flat(index, at, |_, byte| byte == b';' || byte == b':') {
            let header = text.byte(found) == b':'
                && text.byte(found + 1) != b'='
                && COMPOUND.contains(&text.word_after(start));
            if text.byte(found) == b';' || header {
                start = text.next_code(found + 1);
            }
            index = found + 1;
        }
        start
    }

    /// Where the simple statement starting at `start` ends.
    fn statement_end(&self, start: usize) -> usize {
        let text = self.text;
        let end = logical_line_end(text, start);
        text.scan_flat(start, end, |_, byte| byte == b';')
            .unwrap_or(end)
    }

    /// The outermost tuple or list display around `at` that a target list may be written as:
    /// a bracket, no comprehension, opening a statement or written after `=`, `,`, `*`, `for`,
    /// `as` or another such bracket, with `at` one of its elements.
    fn target_root(&self, at: usize, statement: usize) -> (usize, usize) {
        let text = self.text;
        let (mut start, mut end) = (at, at);
        while let Some((open, close)) = text.innermost(start) {
            let head = text.head(open);
            let opener = matches!(text.byte(open), b'(' | b'[');
            let display = open == statement
                || head.ends_with([',', '=', '(', '[', '*'])
                || matches!(text.word_before(open), "for" | "as");
            let element = text.head(start).ends_with([',', '(', '[', '*']);
            let comprehension = self
                .comprehensions
                .iter()
                .any(|found| found.range == (open, close));
            if !opener || !display || !element || comprehension || open < statement {
                break;
            }
            start = open;
            end = close + 1;
        }
        (start, end.max(at))
    }

    fn parameter(&self, at: usize) -> Option<Shape> {
        let text = self.text;
        let (open, close) = text.innermost(at)?;
        let block = self
            .blocks
            .iter()
            .find(|block| block.params == Some((open, close)))?;
        let prefix = element_prefix(text, open, at);
        if prefix.contains(['=', ':']) {
            // A default or an annotation, evaluated in the scope around the `def`.
            return Some(Shape::Read);
        }
        if prefix.chars().all(|character| character == '*') {
            let (start, end) = block.body;
            return Some(Shape::Binds {
                visible: Visible::Range(start, end),
                write: false,
            });
        }
        Some(Shape::Unknown)
    }

    fn lambda_parameter(&self, at: usize) -> Option<Shape> {
        let text = self.text;
        let lambda = self
            .lambdas
            .iter()
            .filter(|lambda| lambda.params.0 <= at && at < lambda.params.1)
            .max_by_key(|lambda| lambda.params.0)?;
        if text.innermost(at) != text.innermost(lambda.params.0) {
            return Some(Shape::Read);
        }
        let prefix = text.code[lambda.params.0..at]
            .rsplit(',')
            .next()
            .unwrap_or_default()
            .trim();
        if prefix.contains('=') {
            return Some(Shape::Read);
        }
        Some(Shape::Binds {
            visible: Visible::Range(lambda.body.0, lambda.body.1),
            write: false,
        })
    }

    /// A `for` target, of a statement or of a comprehension.
    fn for_target(&self, at: usize, statement: usize) -> Option<Shape> {
        let text = self.text;
        let (root, _) = self.target_root(at, statement);
        let (at_for, keyword) = self.target_keyword(root)?;
        if keyword != "for" {
            return None;
        }
        let limit = text
            .innermost(at_for)
            .map_or(text.code.len(), |(_, close)| close);
        let in_at = text.scan_flat(at_for + 3, limit, |index, _| {
            text.code[index..].starts_with("in") && whole_word(text.code, index, 2)
        })?;
        if in_at < at {
            return None;
        }
        if at_for == statement
            || (text.word_after(statement) == "async" && text.next_code(statement + 5) == at_for)
        {
            return Some(Shape::Binds {
                visible: self.scope_at(at),
                write: true,
            });
        }
        let (open, close) = text.innermost(at_for)?;
        if self
            .comprehensions
            .iter()
            .any(|found| found.range == (open, close))
        {
            return Some(Shape::Binds {
                visible: Visible::Comprehension(open, close),
                write: false,
            });
        }
        Some(Shape::Unknown)
    }

    /// Reading back from a target root over target-list syntax (names, commas, `*`, bracketed
    /// groups): the keyword it reaches, `for` or `as`, and where.
    fn target_keyword(&self, root: usize) -> Option<(usize, &'static str)> {
        let text = self.text;
        let mut cursor = root;
        for _ in 0..256 {
            let head = text.head(cursor);
            if let Some(rest) = head.strip_suffix([',', '*']) {
                cursor = rest.len();
                continue;
            }
            if head.ends_with([')', ']']) {
                cursor = text.open_of(head.len() - 1)?;
                continue;
            }
            let word = text.word_before(cursor);
            match word {
                "for" => return Some((head.len() - 3, "for")),
                "as" => return Some((head.len() - 2, "as")),
                "" => return None,
                _ if KEYWORDS.contains(&word) => return None,
                _ => cursor = head.len() - word.len(),
            }
            if text.head(cursor).ends_with('.') {
                return None;
            }
        }
        None
    }

    /// An assignment target: a name in the target list before a statement-level `=` or an
    /// augmented assignment operator, not inside a subscript or a call.
    fn assigned(&self, at: usize, end: usize, statement: usize) -> bool {
        let text = self.text;
        if text.tail(end).starts_with(['.', '[', '(']) {
            return false;
        }
        let (root, root_end) = self.target_root(at, statement);
        if text
            .innermost(root)
            .is_some_and(|(open, _)| open >= statement)
        {
            // Inside a call, a subscript or a display that is no target list.
            return false;
        }
        if root != statement && !self.only_targets_before(statement, root) {
            return false;
        }
        let stop = self.statement_end(statement);
        let after = root_end.max(end);
        text.scan_flat(after, stop, |index, byte| {
            assignment_operator(text, index, byte)
        })
        .is_some()
    }

    /// Whether only earlier targets of a chained assignment (`a = b = name = ...`) stand between
    /// the statement start and `root`: no annotation `:`, no `lambda`.
    fn only_targets_before(&self, statement: usize, root: usize) -> bool {
        let text = self.text;
        let head = text.head(root);
        if !(head.ends_with('=') || head.ends_with(',')) {
            return false;
        }
        text.scan_flat(statement, root, |index, byte| {
            byte == b':' || (byte == b'l' && text.code[index..].starts_with("lambda"))
        })
        .is_none()
    }

    /// A plain `import a`, `import a.b`, `import a as b` statement.
    fn plain_import(&self, at: usize, end: usize) -> Shape {
        let text = self.text;
        if text.word_after(end) == "as" {
            return Shape::Inert;
        }
        Shape::Binds {
            visible: self.scope_at(at),
            write: false,
        }
    }

    fn classify(&self, at: usize, end: usize) -> Shape {
        let text = self.text;
        let code = text.code;
        if super::super::rename_scripts::inert(code, at, end, true) {
            return Shape::Inert;
        }
        let statement = self.statement_start(at);
        match text.word_after(statement) {
            "global" => return Shape::Global,
            "nonlocal" => return Shape::Unknown,
            "import" => return self.plain_import(at, end),
            "case" if code[at..self.statement_end(statement)].contains(':') => {
                return Shape::Unknown;
            }
            _ => {}
        }
        if matches!(text.word_before(at), "def" | "class") {
            return Shape::Binds {
                visible: self.scope_at(at),
                write: false,
            };
        }
        if let Some(shape) = self
            .parameter(at)
            .or_else(|| self.lambda_parameter(at))
            .or_else(|| self.for_target(at, statement))
        {
            return shape;
        }
        let (root, _) = self.target_root(at, statement);
        if text.word_before(root) == "as" && !text.tail(end).starts_with(['.', '[', '(']) {
            return Shape::Binds {
                visible: self.scope_at(at),
                write: true,
            };
        }
        if text.tail(end).starts_with(":=") {
            return Shape::Binds {
                visible: self.function_at(at),
                write: true,
            };
        }
        let annotated =
            at == statement && text.tail(end).starts_with(':') && !text.tail(end).starts_with(":=");
        let deleted = text.word_after(statement) == "del"
            && !text.tail(end).starts_with(['.', '[', '('])
            && text.innermost(at).is_none_or(|(open, _)| open < statement);
        if annotated || deleted || self.assigned(at, end, statement) {
            return Shape::Binds {
                visible: self.scope_at(at),
                write: true,
            };
        }
        Shape::Read
    }

    /// The innermost function (a `def` or `lambda` body) around `at`, or the module.
    fn function_at(&self, at: usize) -> Visible {
        let block = self
            .blocks
            .iter()
            .filter(|block| !block.class && block.body.0 <= at && at < block.body.1)
            .map(|block| block.body);
        let lambda = self
            .lambdas
            .iter()
            .filter(|lambda| lambda.body.0 <= at && at < lambda.body.1)
            .map(|lambda| lambda.body);
        block
            .chain(lambda)
            .min_by_key(|(start, end)| end - start)
            .map_or(Visible::Module, |(start, end)| Visible::Range(start, end))
    }

    /// Whether `at` is in a function, lambda, comprehension or nested class inside the class body
    /// `start..end`: a scope of its own, which does not see the class's names.
    fn nested_in_class(&self, start: usize, end: usize, at: usize) -> bool {
        let inside = |range: (usize, usize)| {
            start <= range.0 && range.1 <= end && (range.0, range.1) != (start, end)
        };
        self.blocks
            .iter()
            .map(|block| block.body)
            .chain(self.lambdas.iter().map(|lambda| lambda.body))
            .chain(self.comprehensions.iter().map(|found| found.range))
            .any(|range| inside(range) && range.0 <= at && at < range.1)
    }
}

impl Scopes for Python<'_> {
    fn shape(&self, at: usize, end: usize) -> Shape {
        self.classify(at, end)
    }

    fn covers(&self, visible: Visible, at: usize) -> bool {
        match visible {
            Visible::Module => true,
            Visible::Range(start, end) => start <= at && at < end,
            Visible::ClassBody(start, end) => {
                start <= at && at < end && !self.nested_in_class(start, end, at)
            }
            Visible::Comprehension(open, close) => {
                open < at
                    && at < close
                    && !self.comprehensions.iter().any(|found| {
                        found.range == (open, close)
                            && found.iterable.0 <= at
                            && at < found.iterable.1
                    })
            }
        }
    }

    fn function_at(&self, at: usize) -> Visible {
        Python::function_at(self, at)
    }

    fn statement_scope(&self, at: usize) -> Visible {
        self.scope_at(at)
    }
}

/// Whether the byte at `index` is the `=` of an assignment or augmented assignment: not `==`,
/// `!=`, `<=`, `>=`, `:=` or `=>`.
fn assignment_operator(text: &Text<'_>, index: usize, byte: u8) -> bool {
    if byte != b'=' || text.byte(index + 1) == b'=' {
        return false;
    }
    let previous = if index == 0 { 0 } else { text.byte(index - 1) };
    match previous {
        b'=' | b'!' | b':' => false,
        b'<' | b'>' => index >= 2 && text.byte(index - 2) == previous,
        _ => true,
    }
}

/// The text of the element `at` is in, inside the bracket opening at `open`: from after the
/// last comma at the bracket's own level (or the bracket) up to `at`, trimmed.
fn element_prefix<'a>(text: &Text<'a>, open: usize, at: usize) -> &'a str {
    let mut start = open + 1;
    let mut index = start;
    while let Some(comma) = text.scan_flat(index, at, |_, byte| byte == b',') {
        start = comma + 1;
        index = comma + 1;
    }
    text.code[start..at].trim()
}

/// Whether the line starting at `line` continues the previous one through a backslash.
fn continued(code: &str, line: usize) -> bool {
    line > 0 && code[..line - 1].trim_end_matches('\r').ends_with('\\')
}

/// The line break ending the logical line that holds `from`: one outside every bracket and not
/// escaped by a backslash; the code's length on the last line.
fn logical_line_end(text: &Text<'_>, from: usize) -> usize {
    let code = text.code;
    let mut at = from;
    loop {
        let end = text.line_end(at);
        if end >= code.len() {
            return code.len();
        }
        let escaped = code[..end].trim_end_matches('\r').ends_with('\\');
        if !text.bracketed(end) && !escaped {
            return end;
        }
        at = end + 1;
    }
}

/// Every `def` and `class` block, its header read to the `:` and its body to the end of its
/// indentation.
fn blocks(text: &Text<'_>) -> Vec<Block> {
    let code = text.code;
    let mut found = Vec::new();
    for keyword in ["def", "class"] {
        for at in words(code, keyword) {
            let line = text.line_start(at);
            let lead = code[line..at].trim();
            if !(lead.is_empty() || (keyword == "def" && lead == "async")) || text.bracketed(at) {
                continue;
            }
            if let Some(block) = block(text, at, keyword == "class") {
                found.push(block);
            }
        }
    }
    found
}

fn block(text: &Text<'_>, at: usize, class: bool) -> Option<Block> {
    let code = text.code;
    let name = text.next_code(at + if class { 5 } else { 3 });
    let length = text.word_after(name).len();
    if length == 0 {
        return None;
    }
    let mut after = text.next_code(name + length);
    if text.byte(after) == b'[' {
        // PEP 695 type parameters.
        after = text.next_code(text.close_of(after)? + 1);
    }
    let params = if class {
        None
    } else {
        if text.byte(after) != b'(' {
            return None;
        }
        Some((after, text.close_of(after)?))
    };
    let from = params.map_or(after, |(_, close)| close + 1);
    let colon = text.scan_flat(from, code.len(), |_, byte| byte == b':' || byte == b'\n')?;
    if text.byte(colon) != b':' {
        return None;
    }
    let line = text.line_start(at);
    let indent = code[line..].len() - code[line..].trim_start().len();
    let end = block_end(text, colon + 1, indent);
    Some(Block {
        params,
        body: (colon + 1, end),
        class,
    })
}

/// Where the block whose header ends at `header_end` ends: with its line when the body follows
/// the header there, else at the first line indented no deeper than `indent`.
fn block_end(text: &Text<'_>, header_end: usize, indent: usize) -> usize {
    let code = text.code;
    if !code[header_end..text.line_end(header_end)]
        .trim()
        .is_empty()
    {
        return logical_line_end(text, header_end);
    }
    let mut cursor = text.line_end(header_end);
    while cursor < code.len() {
        let start = cursor + 1;
        let end = text.line_end(start);
        cursor = end;
        let line = &code[start..end];
        if line.trim().is_empty() || text.bracketed(start) || continued(code, start) {
            continue;
        }
        if line.len() - line.trim_start().len() <= indent {
            return start;
        }
    }
    code.len()
}

/// Every `lambda`, its parameters read to the `:` at its own level and its body to the end of
/// its expression.
fn lambdas(text: &Text<'_>) -> Vec<Lambda> {
    let code = text.code;
    let mut found = Vec::new();
    for at in words(code, "lambda") {
        let params = at + 6;
        let Some(colon) = text.scan_flat(params, code.len(), |_, byte| byte == b':') else {
            continue;
        };
        let bracketed = text.bracketed(at);
        let limit = text.innermost(at).map_or(code.len(), |(_, close)| close);
        let end = text
            .scan_flat(colon + 1, limit, |index, byte| {
                matches!(byte, b',' | b';')
                    || (byte == b'\n' && !bracketed)
                    || (bracketed && code[index..].starts_with("for") && whole_word(code, index, 3))
            })
            .unwrap_or(limit);
        found.push(Lambda {
            params: (params, colon),
            body: (colon + 1, end),
        });
    }
    found
}

/// Every bracket holding a `for` clause at its own level: a list, set or dict comprehension or a
/// generator expression.
fn comprehensions(text: &Text<'_>) -> Vec<Comprehension> {
    let code = text.code;
    let mut found = Vec::new();
    for &(open, close) in text.pairs() {
        if close >= code.len() {
            continue;
        }
        let word_at = |word: &'static str| {
            move |index: usize, _| {
                code[index..].starts_with(word) && whole_word(code, index, word.len())
            }
        };
        let Some(at_for) = text.scan_flat(open + 1, close, word_at("for")) else {
            continue;
        };
        let Some(at_in) = text.scan_flat(at_for + 3, close, word_at("in")) else {
            continue;
        };
        let start = at_in + 2;
        let end = text
            .scan_flat(start, close, |index, byte| {
                word_at("for")(index, byte) || word_at("if")(index, byte)
            })
            .unwrap_or(close);
        found.push(Comprehension {
            range: (open, close),
            iterable: (start, end),
        });
    }
    found
}
