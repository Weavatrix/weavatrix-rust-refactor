//! Markup files: HTML pages and Vue and Svelte components.
//!
//! The tokenizer reads these with HTML's quotes and comments only. The text of a page is code
//! there, an apostrophe in it (`don't`) opens a string that hides what follows, and a `<script>`
//! block's own comments and template literals go unseen. This reader walks the markup instead:
//!
//! * element text and plain attribute values are text ([`Kind::Markup`]); so is a declaration
//!   such as `<!doctype html>` or a `<![CDATA[ ... ]]>` section;
//! * `<!-- ... -->` is a comment, and so is a Jinja or Nunjucks `{# ... #}` in an HTML file;
//! * tag and attribute names are code: a component's tag names what its script imports;
//! * a template expression is code inside markup ([`Kind::Interpolation`]), and the strings and
//!   comments in it are read as JavaScript's: `{{ ... }}` in Vue and HTML text (Vue, Angular and
//!   in-DOM templates) and in HTML attribute values (Angular), `{...}` anywhere in Svelte markup,
//!   the whole value of a binding or handler attribute (`:x`, `v-*`, `@x`, `#slot`, `on*`,
//!   Angular `[x]`, `(x)`, `*x`, Alpine `x-*`) and the script of a `javascript:` URL; in an
//!   HTML file also a template tag `{% ... %}` (Jinja, Django, Nunjucks, Liquid) and the
//!   parenthesized condition of an Angular control-flow block (`@if (x)`, `@for (x of xs)`,
//!   `@switch (x)`, `@defer (on x)`) or the value of `@let name = x;`;
//! * a `<script>` block is read as the script it is (TypeScript for `lang="ts"`, JSX for
//!   `lang="jsx"`/`"tsx"`, JavaScript otherwise, JavaScript's literals for a JSON type), and a
//!   `<style>` block as text, except the argument of a `v-bind(...)`, which is unread.
//!
//! What it cannot read with certainty — a tag, comment, quote or expression that never closes, a
//! Vue template in another language (`lang="pug"`), a script of an unknown type — is
//! [`Kind::Unread`]: code to every caller, never text a scan may skip.

use super::{Kind, Region, emit_string, expression_stop, jsx, push, token_regions};
use weavatrix_parse::Language;

/// Which template syntax a markup file uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flavor {
    /// A page: `{{ }}` in text and attribute values is an Angular or in-DOM template expression,
    /// `{% %}` a server template's tag, `@if (...)` an Angular block.
    Html,
    /// A Vue single-file component: `{{ }}` in text only.
    Vue,
    /// A Svelte component: `{...}` in text and attribute values.
    Svelte,
}

impl Flavor {
    pub(super) fn of(extension: &str) -> Self {
        if extension.eq_ignore_ascii_case("vue") {
            Self::Vue
        } else if extension.eq_ignore_ascii_case("svelte") {
            Self::Svelte
        } else {
            Self::Html
        }
    }
}

/// The regions of a markup file, sorted.
pub(super) fn regions(source: &str, flavor: Flavor) -> Vec<Region> {
    let mut reader = Reader {
        source,
        flavor,
        out: Vec::new(),
    };
    if let Err(from) = reader.markup() {
        reader.out.retain(|region| region.end <= from);
        push(&mut reader.out, from, source.len(), Kind::Unread);
    }
    reader.out.sort_unstable_by_key(|region| region.start);
    reader.out
}

/// What a `<script>` block holds.
enum Script {
    /// Code in this language; `true` when it may hold JSX.
    Code(Language, bool),
    /// JSON (`application/json`, `importmap`, ...): its literals are text.
    Json,
    /// Anything else (`text/x-template`, `lang="coffee"`): unread.
    Other,
}

/// One attribute of a start tag: its name and, when it has one, its value without quotes.
type Attribute<'s> = (&'s str, Option<&'s str>);

struct Reader<'s> {
    source: &'s str,
    flavor: Flavor,
    out: Vec<Region>,
}

impl<'s> Reader<'s> {
    /// Reads the whole file. `Err` carries the offset from which nothing is certain.
    fn markup(&mut self) -> Result<(), usize> {
        let length = self.source.len();
        let mut index = 0;
        while index < length {
            let next = self.next_special(index);
            push(&mut self.out, index, next, Kind::Markup);
            if next >= length {
                break;
            }
            index = match self.source.as_bytes()[next] {
                b'<' => self.angle(next)?,
                b'@' => self.control_flow(next),
                _ => self.template_expression(next)?,
            };
        }
        Ok(())
    }

    /// The next `<`, or the next opening of a template expression in text, from `from`.
    fn next_special(&self, from: usize) -> usize {
        let bytes = self.source.as_bytes();
        let html = self.flavor == Flavor::Html;
        let mut index = from;
        while let Some(&byte) = bytes.get(index) {
            let next = bytes.get(index + 1);
            match byte {
                b'<' => return index,
                b'{' if self.flavor == Flavor::Svelte => return index,
                b'{' if next == Some(&b'{') => return index,
                b'{' if html && matches!(next, Some(b'%' | b'#')) => return index,
                b'@' if html && next.is_some_and(u8::is_ascii_lowercase) => return index,
                _ => index += 1,
            }
        }
        bytes.len()
    }

    /// A template expression in text at `at`: Svelte `{...}`, otherwise `{{ ... }}`, or in an
    /// HTML file `{% ... %}` and `{# ... #}`. The offset after it.
    fn template_expression(&mut self, at: usize) -> Result<usize, usize> {
        if self.flavor == Flavor::Svelte {
            let close = self.brace_close(at)?;
            self.expression(at + 1, close);
            return Ok(close + 1);
        }
        match self.source.as_bytes().get(at + 1) {
            Some(b'%') => Ok(self.server_tag(at, "%}", Kind::Interpolation)),
            Some(b'#') => Ok(self.server_tag(at, "#}", Kind::Comment)),
            _ => self.mustache(at),
        }
    }

    /// A server template's `{% tag %}` (code) or `{# comment #}` at `at`, closed by `closer`;
    /// the offset after it. One that never closes is a brace in text.
    fn server_tag(&mut self, at: usize, closer: &str, kind: Kind) -> usize {
        let Some(close) = self.source[at + 2..]
            .find(closer)
            .map(|offset| at + 2 + offset)
        else {
            push(&mut self.out, at, at + 2, Kind::Markup);
            return at + 2;
        };
        if kind == Kind::Comment {
            push(&mut self.out, at, close + 2, Kind::Comment);
        } else {
            self.expression(at + 2, close);
        }
        close + 2
    }

    /// An Angular control-flow block at `at` in an HTML file: the parenthesized expression of
    /// `@if (...)`, `@else if (...)`, `@for (...)`, `@switch (...)`, `@case (...)`,
    /// `@defer (...)` and the like, or the value of `@let name = value;`. Anything else, an `@`
    /// in an address say, is text. The offset after what was read.
    fn control_flow(&mut self, at: usize) -> usize {
        let source = self.source;
        let bytes = source.as_bytes();
        let word_end = source[at + 1..]
            .find(|character: char| !character.is_ascii_alphabetic())
            .map_or(source.len(), |offset| at + 1 + offset);
        let word = &source[at + 1..word_end];
        let mut after = skip_whitespace(bytes, word_end);
        if word == "else" && source[after..].starts_with("if") {
            after = skip_whitespace(bytes, after + 2);
        }
        let opens = match word {
            "let" => Some((word_end, ";")),
            "if" | "else" | "for" | "switch" | "case" | "defer" | "placeholder" | "loading" => {
                (bytes.get(after) == Some(&b'(')).then_some((after + 1, ")"))
            }
            _ => None,
        };
        let stop = opens.and_then(|(from, closer)| {
            expression_stop(
                source,
                from,
                source.len(),
                Language::JavaScript,
                &[closer],
                false,
            )
            .map(|(stop, _)| (from, stop))
        });
        let Some((from, stop)) = stop else {
            push(&mut self.out, at, at + 1, Kind::Markup);
            return at + 1;
        };
        push(&mut self.out, at, from, Kind::Markup);
        self.expression(from, stop);
        stop + 1
    }

    /// `{{ ... }}` at `at`, closed by the first `}}` as Vue and Angular close it. The offset after
    /// it.
    fn mustache(&mut self, at: usize) -> Result<usize, usize> {
        let close = self.source[at + 2..]
            .find("}}")
            .map(|offset| at + 2 + offset)
            .ok_or(at)?;
        self.expression(at + 2, close);
        Ok(close + 2)
    }

    /// The `}` that closes the Svelte expression whose `{` is at `at`, read as JavaScript.
    fn brace_close(&self, at: usize) -> Result<usize, usize> {
        expression_stop(
            self.source,
            at + 1,
            self.source.len(),
            Language::JavaScript,
            &["}"],
            false,
        )
        .map(|(close, _)| close)
        .ok_or(at)
    }

    /// `from..to` is a JavaScript expression inside markup.
    fn expression(&mut self, from: usize, to: usize) {
        if from < to {
            emit_string(
                &mut self.out,
                self.source,
                from,
                to,
                0,
                &[(from, to)],
                Some(Language::JavaScript),
            );
        }
    }

    /// Whatever the `<` at `at` opens; the offset after it.
    fn angle(&mut self, at: usize) -> Result<usize, usize> {
        let source = self.source;
        let rest = &source[at..];
        if rest.starts_with("<!--") {
            let end = source[at + 4..]
                .find("-->")
                .map(|offset| at + 4 + offset + 3)
                .ok_or(at)?;
            push(&mut self.out, at, end, Kind::Comment);
            return Ok(end);
        }
        if rest.starts_with("<![CDATA[") {
            let end = source[at + 9..]
                .find("]]>")
                .map(|offset| at + 9 + offset + 3)
                .ok_or(at)?;
            push(&mut self.out, at, end, Kind::Markup);
            return Ok(end);
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            // `<!doctype html>`, `<![CDATA[ ... ]]>`, `<?xml ... ?>`: a declaration, not code.
            let end = after_gt(source, at).ok_or(at)?;
            push(&mut self.out, at, end, Kind::Markup);
            return Ok(end);
        }
        if rest.starts_with("</") {
            if name_end(source, at + 2).is_none() {
                push(&mut self.out, at, at + 2, Kind::Markup);
                return Ok(at + 2);
            }
            // A closing tag: its name is code, like the start tag's.
            return after_gt(source, at).ok_or(at);
        }
        let Some(name_end) = name_end(source, at + 1) else {
            // A `<` that opens no tag (`a < b`) is text.
            push(&mut self.out, at, at + 1, Kind::Markup);
            return Ok(at + 1);
        };
        self.start_tag(at, name_end)
    }

    /// The start tag whose `<` is at `at` and whose name ends at `name_end`, and the raw content
    /// of a `<script>` or `<style>` element after it. The offset after both.
    fn start_tag(&mut self, at: usize, name_end: usize) -> Result<usize, usize> {
        let source = self.source;
        let bytes = source.as_bytes();
        let name = &source[at + 1..name_end];
        let mut attributes = Vec::new();
        let mut index = name_end;
        loop {
            index = skip_whitespace(bytes, index);
            match bytes.get(index) {
                None | Some(b'<' | b'"' | b'\'' | b'=') => return Err(at),
                Some(b'>') => break,
                Some(b'/') if bytes.get(index + 1) == Some(&b'>') => return Ok(index + 2),
                Some(b'/') => index += 1,
                Some(b'{') if self.flavor == Flavor::Svelte => {
                    // A spread or shorthand: `{...props}`, `{value}`.
                    let close = self.brace_close(index).map_err(|_| at)?;
                    self.expression(index + 1, close);
                    index = close + 1;
                }
                Some(_) => index = self.attribute(at, index, &mut attributes)?,
            }
        }
        let content = index + 1;
        if name.eq_ignore_ascii_case("script") {
            return self.script(content, &attributes);
        }
        if name.eq_ignore_ascii_case("style") {
            return self.style(content);
        }
        if self.flavor == Flavor::Vue
            && name.eq_ignore_ascii_case("template")
            && value_of(&attributes, "lang").is_some_and(|lang| !lang.eq_ignore_ascii_case("html"))
        {
            return Err(at);
        }
        Ok(content)
    }

    /// One attribute from its name at `from`, in the tag whose `<` is at `tag`; the offset after
    /// it.
    fn attribute(
        &mut self,
        tag: usize,
        from: usize,
        attributes: &mut Vec<Attribute<'s>>,
    ) -> Result<usize, usize> {
        let source = self.source;
        let bytes = source.as_bytes();
        let name_end = source[from..]
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '=' | '>' | '/' | '"' | '\'' | '<')
            })
            .map_or(source.len(), |offset| from + offset);
        let name = &source[from..name_end];
        let mut index = skip_whitespace(bytes, name_end);
        if bytes.get(index) != Some(&b'=') {
            attributes.push((name, None));
            return Ok(name_end);
        }
        index = skip_whitespace(bytes, index + 1);
        let after = match bytes.get(index) {
            None | Some(b'>' | b'<' | b'=') => return Err(tag),
            Some(&quote @ (b'"' | b'\'')) if self.flavor == Flavor::Svelte => {
                self.svelte_quoted(tag, name, index, quote)?
            }
            Some(&quote @ (b'"' | b'\'')) => {
                let close = source[index + 1..]
                    .find(char::from(quote))
                    .map(|offset| index + 1 + offset)
                    .ok_or(tag)?;
                self.value(name, index, index + 1, close, close + 1);
                close + 1
            }
            Some(b'{') if self.flavor == Flavor::Svelte => {
                let close = self.brace_close(index).map_err(|_| tag)?;
                self.expression(index + 1, close);
                close + 1
            }
            Some(_) => {
                let end = source[index..]
                    .find(|character: char| character.is_whitespace() || character == '>')
                    .map_or(source.len(), |offset| index + offset);
                self.value(name, index, index, end, end);
                end
            }
        };
        let value = source.get(index..after).map(|value| {
            value
                .strip_prefix(['"', '\''])
                .and_then(|inner| inner.strip_suffix(['"', '\'']))
                .unwrap_or(value)
        });
        attributes.push((name, value));
        Ok(after)
    }

    /// The value of a Vue or HTML attribute: `start..end` with its quotes, `from..to` without.
    fn value(&mut self, name: &str, start: usize, from: usize, to: usize, end: usize) {
        if binding(name) {
            self.expression(from, to);
            return;
        }
        if let Some(script) = script_url(self.source, from, to) {
            push(&mut self.out, start, script, Kind::Markup);
            self.expression(script, to);
            push(&mut self.out, to, end, Kind::Markup);
            return;
        }
        if self.flavor == Flavor::Html && self.source[from..to].contains("{{") {
            // Angular interpolates `{{ }}` in attribute values; an unclosed one is text there.
            let mut cursor = start;
            let mut index = from;
            while let Some(offset) = self.source[index..to].find("{{") {
                let open = index + offset;
                let Some(close) = self.source[open + 2..to].find("}}") else {
                    break;
                };
                push(&mut self.out, cursor, open, Kind::Markup);
                self.expression(open + 2, open + 2 + close);
                cursor = open + 2 + close + 2;
                index = cursor;
            }
            push(&mut self.out, cursor, end, Kind::Markup);
            return;
        }
        push(&mut self.out, start, end, Kind::Markup);
    }

    /// A quoted Svelte attribute value whose opening quote is at `open`: text with `{...}`
    /// expressions, which may hold the quote themselves. The offset after its closing quote.
    fn svelte_quoted(
        &mut self,
        tag: usize,
        name: &str,
        open: usize,
        quote: u8,
    ) -> Result<usize, usize> {
        let source = self.source;
        let bytes = source.as_bytes();
        let mut expressions = Vec::new();
        let mut index = open + 1;
        let close = loop {
            match bytes.get(index) {
                None => return Err(tag),
                Some(&byte) if byte == quote => break index,
                Some(b'{') => {
                    let close = self.brace_close(index).map_err(|_| tag)?;
                    expressions.push((index + 1, close));
                    index = close + 1;
                }
                Some(_) => index += 1,
            }
        };
        if binding(name) {
            self.expression(open + 1, close);
            return Ok(close + 1);
        }
        if expressions.is_empty()
            && let Some(script) = script_url(source, open + 1, close)
        {
            push(&mut self.out, open, script, Kind::Markup);
            self.expression(script, close);
            push(&mut self.out, close, close + 1, Kind::Markup);
            return Ok(close + 1);
        }
        let mut cursor = open;
        for (from, to) in expressions {
            push(&mut self.out, cursor, from - 1, Kind::Markup);
            self.expression(from, to);
            cursor = to + 1;
        }
        push(&mut self.out, cursor, close + 1, Kind::Markup);
        Ok(close + 1)
    }

    /// The content of a `<script>` element from `content`; the offset after its closing tag.
    fn script(&mut self, content: usize, attributes: &[Attribute<'_>]) -> Result<usize, usize> {
        let source = self.source;
        let close = closing_tag(source, content, "script").ok_or(content)?;
        match script_kind(attributes) {
            Script::Code(language, true) => {
                let body = &source[content..close];
                self.out.extend(
                    jsx::regions(body, language)
                        .into_iter()
                        .map(|region| Region {
                            start: region.start + content,
                            end: region.end + content,
                            kind: region.kind,
                        }),
                );
            }
            Script::Code(language, false) => {
                self.out
                    .extend(token_regions(source, content, close, language));
            }
            Script::Json => {
                self.out
                    .extend(token_regions(source, content, close, Language::JavaScript));
            }
            Script::Other => push(&mut self.out, content, close, Kind::Unread),
        }
        after_gt(source, close).ok_or(close)
    }

    /// The content of a `<style>` element from `content`; the offset after its closing tag.
    fn style(&mut self, content: usize) -> Result<usize, usize> {
        let source = self.source;
        let close = closing_tag(source, content, "style").ok_or(content)?;
        // A stylesheet is no script: its selectors and properties name what the markup's class
        // and style attributes (text, too) name, and a rewrite of one without the other breaks the
        // page. Only `v-bind(expression)` runs the component's script; what it holds is unread.
        let mut from = content;
        while let Some(at) = source
            .get(from..close)
            .and_then(|rest| rest.find("v-bind("))
        {
            let open = from + at + "v-bind(".len();
            let end = source
                .get(open..close)
                .and_then(|rest| rest.find(')'))
                .map_or(close, |length| open + length);
            push(&mut self.out, from, open, Kind::Markup);
            push(&mut self.out, open, end, Kind::Unread);
            from = end;
        }
        push(&mut self.out, from, close, Kind::Markup);
        after_gt(source, close).ok_or(close)
    }
}

/// What a `<script>` element with these attributes holds.
fn script_kind(attributes: &[Attribute<'_>]) -> Script {
    let lang = value_of(attributes, "lang").map(|lang| lang.trim().to_ascii_lowercase());
    match lang.as_deref() {
        Some("ts" | "typescript") => return Script::Code(Language::TypeScript, false),
        Some("tsx") => return Script::Code(Language::TypeScript, true),
        Some("jsx") => return Script::Code(Language::JavaScript, true),
        None | Some("" | "js" | "javascript") => {}
        Some(_) => return Script::Other,
    }
    let kind = value_of(attributes, "type").map(|kind| kind.trim().to_ascii_lowercase());
    match kind.as_deref() {
        None
        | Some(
            ""
            | "module"
            | "text/javascript"
            | "application/javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "text/jsx"
            | "text/babel",
        ) => Script::Code(Language::JavaScript, true),
        Some("text/typescript" | "application/typescript") => {
            Script::Code(Language::TypeScript, false)
        }
        Some(kind)
            if kind.contains("json") || kind == "importmap" || kind == "speculationrules" =>
        {
            Script::Json
        }
        Some(_) => Script::Other,
    }
}

/// Whether an attribute's value is a framework expression rather than text: Vue `:x`, `@x`,
/// `#slot`, `v-*`; Angular `[x]`, `(x)`, `*x`, `bind-x`, `on-x`, `ng-*`; Alpine `x-*`; and an
/// `on*` event handler, which a browser runs as JavaScript.
fn binding(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with([':', '@', '#', '*', '[', '('])
        || ["v-", "x-", "ng-", "bind-", "on-"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || (lower.starts_with("on") && lower.len() > 2)
}

/// Where the script of a `javascript:` URL in the attribute value `from..to` begins, when the
/// value is one: a browser runs it as JavaScript.
fn script_url(source: &str, from: usize, to: usize) -> Option<usize> {
    let value = source.get(from..to)?;
    let leading = value.len() - value.trim_start().len();
    let scheme = value.get(leading..leading + "javascript:".len())?;
    scheme
        .eq_ignore_ascii_case("javascript:")
        .then_some(from + leading + scheme.len())
}

fn value_of<'s>(attributes: &[Attribute<'s>], name: &str) -> Option<&'s str> {
    attributes
        .iter()
        .find(|(attribute, _)| attribute.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| *value)
}

/// The end of a tag name starting at `from`: a letter, then letters, digits, `-`, `_`, `.` and
/// `:` (`my-widget`, `Widget.Item`, `svelte:head`).
fn name_end(source: &str, from: usize) -> Option<usize> {
    let rest = source.get(from..)?;
    if !rest.chars().next().is_some_and(char::is_alphabetic) {
        return None;
    }
    let length = rest
        .char_indices()
        .find(|&(_, character)| {
            !(character.is_alphanumeric() || matches!(character, '-' | '_' | '.' | ':'))
        })
        .map_or(rest.len(), |(index, _)| index);
    Some(from + length)
}

/// The offset after the first `>` at or after `from`.
fn after_gt(source: &str, from: usize) -> Option<usize> {
    source[from..].find('>').map(|offset| from + offset + 1)
}

/// The `<` of the first `</name` after `from` (any case) that ends the name there.
fn closing_tag(source: &str, from: usize, name: &str) -> Option<usize> {
    source[from..]
        .match_indices("</")
        .map(|(offset, _)| from + offset)
        .find(|&at| {
            let after = at + 2 + name.len();
            source
                .get(at + 2..after)
                .is_some_and(|spelled| spelled.eq_ignore_ascii_case(name))
                && !source
                    .as_bytes()
                    .get(after)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
}

fn skip_whitespace(bytes: &[u8], from: usize) -> usize {
    let mut index = from;
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::{Flavor, binding, closing_tag};

    #[test]
    fn flavors_follow_the_extension() {
        assert_eq!(Flavor::of("vue"), Flavor::Vue);
        assert_eq!(Flavor::of("SVELTE"), Flavor::Svelte);
        assert_eq!(Flavor::of("html"), Flavor::Html);
        assert_eq!(Flavor::of("htm"), Flavor::Html);
    }

    #[test]
    fn binding_attributes_are_told_from_plain_ones() {
        for name in [
            ":title",
            "@click",
            "v-if",
            "#default",
            "[hidden]",
            "(click)",
            "*ngIf",
            "x-data",
            "onclick",
            "on:click",
            "bind-value",
        ] {
            assert!(binding(name), "{name}");
        }
        for name in ["title", "class", "on", "href", "data-x"] {
            assert!(!binding(name), "{name}");
        }
    }

    #[test]
    fn a_closing_tag_ends_its_whole_name() {
        let source = "<script>a</scripts></SCRIPT >";
        assert_eq!(closing_tag(source, 8, "script"), Some(19));
    }
}
