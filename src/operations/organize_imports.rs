//! Removing imports that nothing in their scope uses.
//!
//! A binding goes only when its name has no code occurrence outside the import itself.
//! [`crate::lexical::occurrences`] classifies every whole-word occurrence, so a use inside a
//! template literal `${x}`, a Python f-string `{x}`, a Rust format capture `{x}`, a macro
//! argument or an intra-doc link is code. A name that appears only in a comment or in plain
//! string text is not a use — except in Python, where a string can be an `__all__` entry or a
//! `getattr` lookup, so such a binding is reported instead of removed.
//!
//! Reading the statement is the other half of the proof. Each language's reader is strict: a
//! statement it does not fully understand is skipped with a reason, never rewritten. Every
//! rewritten statement is read again and must hold exactly the bindings meant to survive, and
//! the rewritten file must read back with the same imports minus the removed ones and pass the
//! syntax gate (Rust is parsed again by `syn`). Each scanning loop runs on a [`Fuel`] budget, so
//! no input can keep a scan spinning.
//!
//! Held rather than removed: a binding that can be used without its name appearing (a
//! CamelCase Rust import, or one renaming a CamelCase name, can be a trait, `use Trait as _`, a
//! Rust path spelled in an attribute
//! string, a JS default or namespace import, a bare Python import or a submodule imported from
//! its package, a Go blank or dot import or a package whose name its path does not give, a
//! Kotlin operator convention, a C++ `using enum` or operator, a glob), one visible outside the
//! file (`pub use`, a private Rust import a child module can reach, a Python name another module
//! imports from here, a C# `global using`, a using-declaration in a C++ header), one a
//! `macro_rules!` body this file or a child module reaches may name — through an alias or
//! another macro too — or that a macro with no definition found may, one a comment keeps on purpose
//! (`# noqa`), headers and namespace directives. Each is listed under `held` with the reason it
//! stays. Rust use items are read in [`super::rust_imports`]; Kotlin, which this parser crate does
//! not tokenize, is read from the line. Each file is lexed once ([`crate::lexical::Classified`])
//! however many names it imports.
//!
//! The plan is `COMPLETE` only for a file `syn` parses after the rewrite; any other language's
//! plan is `PARTIAL` and warns `SYNTAX_CHECK_LEXICAL_ONLY` (or `SYNTAX_CHECK_NOT_PERFORMED`). A
//! held binding is not an open point of the plan — the plan leaves it exactly as it was — so it
//! is never one of the plan's `uncertainReferences`, and the label `apply_edit_plan` repeats is
//! the planner's.

use crate::coordinates::utf16_offset;
use crate::evidence::read_source;
use crate::plan::{PlanBuilder, sha256_of};
use blazingly_json::{Value, json};
use weavatrix_parse::{Language, Token, TokenKind, tokenize};
use weavatrix_rust::RepositoryState;

use super::import_syntax;
use super::import_usage::Usage;
use super::name_net::OpenPoints;

/// Files past this are not analysed; the answer would be slow and nobody hand-edits them.
const MAX_BYTES: usize = 2 * 1024 * 1024;

const SCAN_BOUND: &str = "the import scan reached its step bound without finishing, so no \
     import was judged";
const SHARED_LINE: &str = "every binding is unused, but the statement shares its line with \
     other code, so it was left in place rather than cut out of the line";
const NO_SHAPE: &str = "every listed binding is unused, but the statement has no shape this \
     reader can remove them from, so it was left in place";
const NOT_REREAD: &str = "the rewritten statement did not read back as the same import minus \
     the removed bindings, so it was left in place";
pub(super) const FILE_NOT_REREAD: &str = "the file did not read back with the expected imports \
     after this rewrite, so it was left in place";
const GATE_REFUSED: &str = "the syntax check refuses the file after this rewrite (removing the \
     statement would leave, say, an empty block), so it was left in place";
const UNPLACEABLE: &str = "the rewrite could not be placed exactly in the file, so it was left \
     in place";
const COMBINED: &str = "each rewrite reads back on its own, but together they do not, so \
     nothing was planned";

/// One binding inside an import's list, and the bytes it occupies.
pub(super) struct Binding {
    /// The name this file refers to it by: `z` in `y as z`.
    pub(super) local: String,
    /// The whole element: `y as z`, a Go spec from its alias to its path.
    pub(super) start: usize,
    pub(super) end: usize,
    /// Why the binding is never removed: its name not appearing would prove nothing.
    pub(super) hold: Option<&'static str>,
}

/// A part of an import outside its list: a JS default or namespace binding, a glob, a header.
pub(super) struct Unnamed {
    /// What the report calls it.
    pub(super) binding: String,
    /// The name it binds, when it binds one; it is reported only while that name is unused.
    pub(super) name: Option<String>,
    pub(super) reason: &'static str,
}

/// One import statement, located but not yet judged.
pub(super) struct Import {
    /// The whole statement, keyword through its last token (its `;` when it has one).
    pub(super) start: usize,
    pub(super) end: usize,
    /// The comma- or line-separated list, in source order.
    pub(super) named: Vec<Binding>,
    /// Byte range of a JS `{ ... }` group, when a default binding stands beside it.
    pub(super) braces: Option<(usize, usize)>,
    pub(super) unnamed: Vec<Unnamed>,
    /// Why the statement is left alone: the reader did not understand all of it.
    pub(super) skip: Option<String>,
    /// The module a Python `from ... import` reads, leading dots included.
    pub(super) module: Option<String>,
}

impl Import {
    pub(super) fn at(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            named: Vec::new(),
            braces: None,
            unnamed: Vec::new(),
            skip: None,
            module: None,
        }
    }

    /// Every name the statement brings in, list first: what a re-read must find again.
    fn labels(&self) -> impl Iterator<Item = String> + '_ {
        self.named
            .iter()
            .map(|binding| binding.local.clone())
            .chain(self.unnamed.iter().map(|entry| entry.binding.clone()))
    }
}

/// A bound on how many steps the scanning loops of one read may take.
///
/// Every loop consumes a token or leaves, so a few steps per input byte always suffice. A loop
/// that runs past the bound has stopped making progress; the read is abandoned rather than left
/// spinning, and the operation answers `BLOCKED`.
#[derive(Debug)]
pub(super) struct Fuel {
    left: usize,
    out: bool,
}

impl Fuel {
    pub(super) fn for_input(units: usize) -> Self {
        Self {
            left: units.saturating_mul(8).saturating_add(64),
            out: false,
        }
    }

    /// Takes one step: `false` once the bound is reached, and from then on.
    pub(super) fn step(&mut self) -> bool {
        if self.left == 0 {
            self.out = true;
            return false;
        }
        self.left -= 1;
        true
    }

    pub(super) fn exhausted(&self) -> bool {
        self.out
    }
}

/// Tokens that carry program meaning, so an identifier in a comment is not a use.
pub(super) fn is_code(token: &Token) -> bool {
    !matches!(
        token.kind,
        TokenKind::Whitespace
            | TokenKind::Newline
            | TokenKind::Indent
            | TokenKind::LineComment
            | TokenKind::BlockComment
            | TokenKind::Unterminated
    )
}

/// One statement's replacement text, and the bindings it removes.
pub(super) struct Rewrite {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) after: String,
    pub(super) removed: Vec<String>,
}

/// What judging one file's imports produced.
#[derive(Default)]
pub(super) struct Outcome {
    pub(super) rewrites: Vec<Rewrite>,
    /// Bindings left in place, each with the reason its name not appearing proves nothing.
    pub(super) held: Vec<Value>,
    pub(super) skipped: Vec<Value>,
    pub(super) checked: usize,
    pub(super) statements: usize,
}

pub(super) fn organize_imports(state: &RepositoryState, arguments: &Value) -> Value {
    let Some(path) = arguments.get("file").and_then(Value::as_str) else {
        return super::invalid_args("organize_imports", &["file"]);
    };
    if super::is_tool_state_path(path) {
        return json!({
            "status": "INVALID_ARGS",
            "reason": format!(
                "file {path} is inside version-control or tool state (.git, .hg, .svn or \
                 .weavatrix), which no tool reads or edits"
            ),
        });
    }
    let Some(source) = read_source(state.root(), path) else {
        return json!({
            "status": "SOURCE_UNAVAILABLE",
            "reason": format!("{path} could not be read from the active repository"),
        });
    };
    if source.len() > MAX_BYTES {
        return json!({
            "status": "FILE_TOO_LARGE",
            "reason": format!("{path} is {} bytes; the limit is {MAX_BYTES}", source.len()),
        });
    }
    let reader = if is_kotlin(path) {
        Reader::Kotlin
    } else {
        let Some(language) = path
            .rsplit_once('.')
            .and_then(|(_, ext)| Language::from_extension(ext))
        else {
            return json!({
                "status": "NO_UNUSED_IMPORTS",
                "file": path,
                "reason": "the file has no recognised language, so no import syntax was read",
            });
        };
        match language {
            Language::Rust => {
                return match super::rust_imports::organize(state, path, &source) {
                    Ok(outcome) => finish(path, &source, &outcome),
                    Err(refusal) => refusal,
                };
            }
            Language::JavaScript
            | Language::TypeScript
            | Language::Python
            | Language::Go
            | Language::Java
            | Language::CSharp
            | Language::C
            | Language::Cpp => Reader::Tokens(language),
            _ => {
                return json!({
                    "status": "NO_UNUSED_IMPORTS",
                    "file": path,
                    "reason": format!("{language:?} has no import syntax this operation removes"),
                });
            }
        }
    };
    match token_outcome(state, path, &source, reader) {
        Ok(outcome) => finish(path, &source, &outcome),
        Err(refusal) => refusal,
    }
}

fn is_kotlin(path: &str) -> bool {
    let Some((_, extension)) = path.rsplit_once('.') else {
        return false;
    };
    extension.eq_ignore_ascii_case("kt") || extension.eq_ignore_ascii_case("kts")
}

fn is_header(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        ["h", "hh", "hpp", "hxx", "inl", "ipp"]
            .iter()
            .any(|header| extension.eq_ignore_ascii_case(header))
    })
}

/// The statement reader of one file's language.
#[derive(Clone, Copy)]
enum Reader {
    Kotlin,
    Tokens(Language),
}

impl Reader {
    fn read(self, path: &str, source: &str, fuel: &mut Fuel) -> Vec<Import> {
        let Self::Tokens(language) = self else {
            return import_syntax::kotlin_imports(source, fuel);
        };
        let tokens = tokenize(source, language);
        match language {
            Language::JavaScript | Language::TypeScript => {
                import_syntax::script_imports(source, &tokens, fuel)
            }
            Language::Python => super::python_imports::python_imports(source, &tokens, fuel),
            Language::Go => import_syntax::go_imports(source, &tokens, fuel),
            Language::Java => import_syntax::java_imports(source, &tokens, fuel),
            Language::CSharp => import_syntax::csharp_imports(source, &tokens, fuel),
            Language::C | Language::Cpp => {
                import_syntax::cpp_imports(source, &tokens, is_header(path), fuel)
            }
            _ => Vec::new(),
        }
    }

    /// The line-comment marker a removed statement's trailing comment starts with.
    fn comment(self) -> &'static str {
        match self {
            Self::Tokens(Language::Python) => "#",
            _ => "//",
        }
    }

    fn language(self) -> Option<Language> {
        match self {
            Self::Kotlin => None,
            Self::Tokens(language) => Some(language),
        }
    }
}

fn token_outcome(
    state: &RepositoryState,
    path: &str,
    source: &str,
    reader: Reader,
) -> Result<Outcome, Value> {
    let mut fuel = Fuel::for_input(source.len());
    let statements = reader.read(path, source, &mut fuel);
    if fuel.exhausted() {
        return Err(blocked(path, SCAN_BOUND));
    }
    let excluded = statements
        .iter()
        .filter(|statement| statement.skip.is_none())
        .map(|statement| (statement.start, statement.end))
        .collect();
    let mut usage = Usage::new(state, path, source, reader.language(), excluded);
    let mut outcome = Outcome {
        statements: statements.len(),
        ..Outcome::default()
    };
    for statement in &statements {
        judge_statement(source, path, reader, statement, &mut usage, &mut outcome);
    }
    let original = statements
        .iter()
        .filter(|statement| statement.skip.is_none())
        .flat_map(Import::labels)
        .collect::<Vec<_>>();
    settle(path, source, &mut outcome, |after, applied| {
        if let Some(refusal) = super::syntax_gate::regression(path, source, after) {
            let message = refusal
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the file does not pass it");
            return Some(format!("{GATE_REFUSED}: {message}"));
        }
        let mut fuel = Fuel::for_input(after.len());
        let reread = reader.read(path, after, &mut fuel);
        let got = reread
            .iter()
            .filter(|statement| statement.skip.is_none())
            .flat_map(Import::labels)
            .collect::<Vec<_>>();
        (fuel.exhausted() || !same_names(got, &original, applied))
            .then(|| FILE_NOT_REREAD.to_owned())
    })?;
    Ok(outcome)
}

/// Judges one statement's bindings and plans its rewrite.
fn judge_statement(
    source: &str,
    path: &str,
    reader: Reader,
    statement: &Import,
    usage: &mut Usage<'_>,
    outcome: &mut Outcome,
) {
    if let Some(reason) = &statement.skip {
        outcome
            .skipped
            .push(skipped_entry(source, statement.start, reason));
        return;
    }
    outcome.checked += statement.named.len() + statement.unnamed.len();
    let line = line_at(source, statement.start);
    let mut drop = Vec::with_capacity(statement.named.len());
    for binding in &statement.named {
        let (name, reader_hold) = usage.judged(binding);
        let seen = usage.seen(&name);
        let hold = reader_hold.or_else(|| {
            (!seen.code)
                .then(|| usage.hold(statement, &name, seen))
                .flatten()
        });
        let always = hold.is_some_and(import_syntax::always_reported);
        if let Some(reason) = hold.filter(|_| always || !seen.code) {
            outcome.held.push(held_entry(&binding.local, reason, line));
        }
        drop.push(!seen.code && hold.is_none());
    }
    for entry in &statement.unnamed {
        let used = entry
            .name
            .as_deref()
            .is_some_and(|name| usage.seen(name).code);
        if !used {
            outcome
                .held
                .push(held_entry(&entry.binding, entry.reason, line));
        }
    }
    match plan_statement(source, statement, &drop, reader.comment()) {
        Plan::Nothing => {}
        Plan::Refused(reason) => {
            outcome
                .skipped
                .push(skipped_entry(source, statement.start, reason));
        }
        Plan::Rewrite(rewrite) => {
            let expected = statement
                .named
                .iter()
                .zip(&drop)
                .filter(|(_, dropped)| !**dropped)
                .map(|(binding, _)| binding.local.clone())
                .chain(statement.unnamed.iter().map(|entry| entry.binding.clone()))
                .collect::<Vec<_>>();
            if rewrite.after.is_empty() || rereads_as(reader, path, &rewrite.after, &expected) {
                outcome.rewrites.push(rewrite);
            } else {
                outcome
                    .skipped
                    .push(skipped_entry(source, statement.start, NOT_REREAD));
            }
        }
    }
}

/// Whether `text` reads back as exactly one statement holding `expected`, in order.
fn rereads_as(reader: Reader, path: &str, text: &str, expected: &[String]) -> bool {
    let mut fuel = Fuel::for_input(text.len());
    let reread = reader.read(path, text, &mut fuel);
    let [only] = reread.as_slice() else {
        return false;
    };
    !fuel.exhausted() && only.skip.is_none() && only.labels().eq(expected.iter().cloned())
}

enum Plan {
    Nothing,
    Refused(&'static str),
    Rewrite(Rewrite),
}

/// The rewrite that drops the flagged list members, or the whole statement when none is left.
fn plan_statement(source: &str, statement: &Import, drop: &[bool], comment: &str) -> Plan {
    if !drop.contains(&true) {
        return Plan::Nothing;
    }
    let removed = statement
        .named
        .iter()
        .zip(drop)
        .filter(|(_, dropped)| **dropped)
        .map(|(binding, _)| binding.local.clone())
        .collect::<Vec<_>>();
    if drop.iter().all(|dropped| *dropped) {
        if statement.unnamed.is_empty() {
            return match own_lines(source, statement.start, statement.end, comment) {
                Some((start, end)) => Plan::Rewrite(Rewrite {
                    start,
                    end,
                    after: String::new(),
                    removed,
                }),
                None => Plan::Refused(SHARED_LINE),
            };
        }
        // A default binding stays beside the group: the group goes with the comma before it.
        let Some((open, close)) = statement.braces else {
            return Plan::Refused(NO_SHAPE);
        };
        let Some(comma) = source
            .get(statement.start..open)
            .and_then(|head| head.rfind(','))
        else {
            return Plan::Refused(NO_SHAPE);
        };
        let cut = [(statement.start + comma, close, String::new())];
        return match splice(source, statement.start, statement.end, &cut) {
            Some(after) => Plan::Rewrite(Rewrite {
                start: statement.start,
                end: statement.end,
                after,
                removed,
            }),
            None => Plan::Refused(NO_SHAPE),
        };
    }
    let spans = statement
        .named
        .iter()
        .map(|binding| (binding.start, binding.end))
        .collect::<Vec<_>>();
    let cuts = runs(source, &spans, drop, comment)
        .into_iter()
        .map(|(start, end)| (start, end, String::new()))
        .collect::<Vec<_>>();
    match splice(source, statement.start, statement.end, &cuts) {
        Some(after) => Plan::Rewrite(Rewrite {
            start: statement.start,
            end: statement.end,
            after,
            removed,
        }),
        None => Plan::Refused(NO_SHAPE),
    }
}

/// The bytes to delete for each run of consecutive dropped list members.
///
/// A run is taken whole rather than one member at a time, because the separator belongs to
/// whichever neighbour survives — and two per-member ranges that each claimed a comma would
/// overlap. A run followed by a survivor takes everything up to that survivor; a run that ends
/// the list takes everything after the survivor before it ([`trailing_run`]). A list dropped
/// whole has no range. `comment` opens a line comment of the language.
pub(super) fn runs(
    source: &str,
    spans: &[(usize, usize)],
    drop: &[bool],
    comment: &str,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut at = 0;
    while at < spans.len() {
        if !drop.get(at).copied().unwrap_or(false) {
            at += 1;
            continue;
        }
        let mut last = at;
        while last + 1 < spans.len() && drop.get(last + 1).copied().unwrap_or(false) {
            last += 1;
        }
        if last + 1 < spans.len() {
            ranges.push((spans[at].0, spans[last + 1].0));
        } else if at > 0 {
            ranges.push(trailing_run(
                source,
                spans[at - 1].1,
                spans[at].0,
                spans[last].1,
                comment,
            ));
        }
        at = last + 1;
    }
    ranges
}

/// The range a run of dropped members that ends its list takes: `survivor` is where the member
/// before it ends, `first..last` the run.
///
/// On the survivor's line, everything after the survivor goes, its separator included. A run on
/// lines of its own takes those lines whole — each member's trailing comment goes with it, and
/// so do the blank and comment lines above it — and leaves the survivor its separator and its
/// own comment: `a,  # kept` then `b,  # gone` keeps `a,  # kept`, where cutting from the
/// survivor's end would leave `a,  # gone`. A closing bracket on the run's last line stays on
/// that line. A survivor's line that continues with anything else (a `\` continuation) keeps the
/// cut from the survivor's end.
fn trailing_run(
    source: &str,
    survivor: usize,
    first: usize,
    last: usize,
    comment: &str,
) -> (usize, usize) {
    let whole = (survivor, last);
    let comment_or_nothing = |text: &str| {
        let text = text.trim();
        text.is_empty() || (!comment.is_empty() && text.starts_with(comment))
    };
    let Some(between) = source.get(survivor..first) else {
        return whole;
    };
    let Some(newline) = between.find('\n') else {
        return whole;
    };
    // The survivor's line holds at most its separator and a comment; the lines up to the run
    // hold only comments, and the run's own line only indentation before it.
    let separated = between.get(..newline).unwrap_or_default().trim_start();
    let above = between.get(newline + 1..).unwrap_or_default();
    let (lines, indent) = above.rsplit_once('\n').unwrap_or(("", above));
    if !comment_or_nothing(separated.strip_prefix(',').unwrap_or(separated))
        || !lines.lines().all(comment_or_nothing)
        || !indent.trim().is_empty()
    {
        return whole;
    }
    let line_start = survivor + newline + 1;
    let line_end = source
        .get(last..)
        .and_then(|rest| rest.find('\n'))
        .map_or(source.len(), |offset| last + offset);
    let rest = source.get(last..line_end).unwrap_or_default();
    let after_separator = rest
        .trim_start()
        .strip_prefix(',')
        .map_or(last, |tail| line_end - tail.len());
    let end = if comment_or_nothing(source.get(after_separator..line_end).unwrap_or_default())
        && line_end < source.len()
    {
        line_end + 1
    } else {
        after_separator
    };
    (line_start, end)
}

/// `source[start..end]` with each `(from, to, text)` cut replaced; `None` when a cut does not fit.
pub(super) fn splice(
    source: &str,
    start: usize,
    end: usize,
    cuts: &[(usize, usize, String)],
) -> Option<String> {
    let mut ordered = cuts.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|cut| cut.0);
    let mut text = String::new();
    let mut cursor = start;
    for (from, to, replacement) in ordered {
        if *from < cursor || to < from || *to > end {
            return None;
        }
        text.push_str(source.get(cursor..*from)?);
        text.push_str(replacement);
        cursor = *to;
    }
    text.push_str(source.get(cursor..end)?);
    Some(text)
}

/// The statement widened to its whole lines, or `None` when other code shares them.
///
/// Only whitespace may stand before it on its first line; after it, whitespace or a line comment
/// (`comment`), which goes with it. The line break after it goes too.
pub(super) fn own_lines(
    source: &str,
    start: usize,
    end: usize,
    comment: &str,
) -> Option<(usize, usize)> {
    let line_start = source
        .get(..start)?
        .rfind('\n')
        .map_or(0, |index| index + 1);
    if !source.get(line_start..start)?.trim().is_empty() {
        return None;
    }
    let rest = source.get(end..)?;
    let line_end = rest.find('\n');
    let tail = rest.get(..line_end.unwrap_or(rest.len()))?.trim();
    if !(tail.is_empty() || tail.starts_with(comment)) {
        return None;
    }
    Some((
        line_start,
        end + line_end.map_or(rest.len(), |index| index + 1),
    ))
}

/// Keeps the rewrites that read back, alone and together, and records why the rest were dropped.
///
/// `check(after, applied)` gives the reason the file with `applied` rewritten does not read back
/// as it should, or `None` when it does. A rewrite that cannot be placed or overlaps another is
/// dropped first; when the set fails, each rewrite is tried on its own and only the ones that
/// pass are kept, each failure skipped with its own reason.
pub(super) fn settle(
    path: &str,
    source: &str,
    outcome: &mut Outcome,
    check: impl Fn(&str, &[&Rewrite]) -> Option<String>,
) -> Result<(), Value> {
    let mut rewrites = std::mem::take(&mut outcome.rewrites);
    rewrites.sort_by_key(|rewrite| rewrite.start);
    let mut placed: Vec<Rewrite> = Vec::new();
    for rewrite in rewrites {
        let overlaps = placed.last().is_some_and(|last| last.end > rewrite.start);
        if edit_span(source, rewrite.start, rewrite.end).is_some() && !overlaps {
            placed.push(rewrite);
        } else {
            outcome
                .skipped
                .push(skipped_entry(source, rewrite.start, UNPLACEABLE));
        }
    }
    let failure = |set: &[&Rewrite]| match apply_all(source, set) {
        Some(after) => check(&after, set),
        None => Some(UNPLACEABLE.to_owned()),
    };
    if placed.is_empty() || failure(&placed.iter().collect::<Vec<_>>()).is_none() {
        outcome.rewrites = placed;
        return Ok(());
    }
    let mut good = Vec::new();
    for rewrite in placed {
        match failure(&[&rewrite]) {
            None => good.push(rewrite),
            Some(reason) => {
                outcome
                    .skipped
                    .push(skipped_entry(source, rewrite.start, &reason));
            }
        }
    }
    if !good.is_empty() && failure(&good.iter().collect::<Vec<_>>()).is_some() {
        return Err(blocked(path, COMBINED));
    }
    outcome.rewrites = good;
    Ok(())
}

/// `source` with every rewrite in `set` applied; `None` when two overlap or one does not fit.
pub(super) fn apply_all(source: &str, set: &[&Rewrite]) -> Option<String> {
    let cuts = set
        .iter()
        .map(|rewrite| (rewrite.start, rewrite.end, rewrite.after.clone()))
        .collect::<Vec<_>>();
    splice(source, 0, source.len(), &cuts)
}

/// Whether `got` holds exactly `original` minus one occurrence of each name `applied` removed.
pub(super) fn same_names(mut got: Vec<String>, original: &[String], applied: &[&Rewrite]) -> bool {
    let mut expected = original.to_vec();
    for name in applied.iter().flat_map(|rewrite| rewrite.removed.iter()) {
        let Some(index) = expected.iter().position(|kept| kept == name) else {
            return false;
        };
        expected.swap_remove(index);
    }
    expected.sort();
    got.sort();
    got == expected
}

pub(super) fn blocked(path: &str, reason: &str) -> Value {
    json!({
        "status": "BLOCKED",
        "file": path,
        "reason": reason,
    })
}

/// A binding left in place, and why: the `held` entry of an answer.
pub(super) fn held_entry(binding: &str, reason: &str, line: u32) -> Value {
    json!({
        "binding": binding,
        "kind": "HELD",
        "reason": reason,
        "line": line,
    })
}

pub(super) fn skipped_entry(source: &str, at: usize, reason: &str) -> Value {
    json!({
        "line": line_at(source, at),
        "reason": reason,
    })
}

/// The 1-based line of a byte offset.
pub(super) fn line_at(source: &str, offset: usize) -> u32 {
    let before = source.get(..offset.min(source.len())).unwrap_or(source);
    u32::try_from(before.matches('\n').count() + 1).unwrap_or(u32::MAX)
}

/// The (line, byte column) of a byte offset, both 1-based.
fn position_of(source: &str, offset: usize) -> Option<(u32, u32)> {
    let before = source.get(..offset)?;
    let line = u32::try_from(before.matches('\n').count() + 1).ok()?;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = u32::try_from(offset - line_start + 1).ok()?;
    Some((line, column))
}

/// The plan coordinates of a byte range, or `None` when it cannot be expressed exactly.
fn edit_span(source: &str, start: usize, end: usize) -> Option<(u32, u32, u32, u32)> {
    let (start_line, start_column) = position_of(source, start)?;
    let (end_line, end_column) = position_of(source, end)?;
    let start_char = utf16_offset(source, start_line, start_column).ok()?;
    let end_char = utf16_offset(source, end_line, end_column).ok()?;
    Some((start_line, start_char, end_line, end_char))
}

fn finish(path: &str, source: &str, outcome: &Outcome) -> Value {
    if outcome.statements == 0 {
        return json!({
            "status": "NO_UNUSED_IMPORTS",
            "file": path,
            "reason": "the file declares no static imports",
        });
    }
    if outcome.rewrites.is_empty() {
        let reason = if outcome.held.is_empty() && outcome.skipped.is_empty() {
            "every binding is used in its scope".to_owned()
        } else {
            format!(
                "no import was removed: {} binding(s) are held because their name not \
                 appearing does not prove them unused (see held) and {} statement(s) were left \
                 in place (see skipped); each entry gives its reason",
                outcome.held.len(),
                outcome.skipped.len()
            )
        };
        return json!({
            "status": "NO_UNUSED_IMPORTS",
            "file": path,
            "checkedBindings": outcome.checked,
            "held": outcome.held,
            "skipped": outcome.skipped,
            "reason": reason,
        });
    }
    let mut builder = PlanBuilder::new("organize_imports").file(path, &sha256_of(source));
    // Rust use items and their trees are read by `syn`; every other reader walks tokens.
    let provenance =
        if super::syntax_gate::check_kind(path) == super::syntax_gate::CheckKind::Parsed {
            "EXTRACTED"
        } else {
            "LEXICAL_EXACT"
        };
    let mut removed = Vec::new();
    for rewrite in &outcome.rewrites {
        let (Some((start_line, start_char, end_line, end_char)), Some(before)) = (
            edit_span(source, rewrite.start, rewrite.end),
            source.get(rewrite.start..rewrite.end),
        ) else {
            continue;
        };
        builder = builder.edit(
            start_line,
            start_char,
            end_line,
            end_char,
            before,
            rewrite.after.as_str(),
            provenance,
        );
        removed.extend(rewrite.removed.iter().cloned());
    }
    let completeness = completeness(path, source, outcome);
    json!({
        "status": "PLANNED",
        "completeness": completeness.label(),
        "file": path,
        "removed": removed,
        "held": outcome.held,
        "skipped": outcome.skipped,
        "plan": builder.build(),
        "warnings": completeness.warnings(),
        "next": "apply with apply_edit_plan (preview -> confirm). A removed binding has no code \
                 occurrence in the scope that can see it — its block, a path through it, the \
                 child modules that can reach a private Rust import, the names the transcribers \
                 of the repository macros this file or such a child invokes resolve at the call \
                 site (by path, through a renaming import or re-export, and through the macros a \
                 transcriber invokes; a macro with no definition found and not another crate's \
                 holds every binding), the Python modules that import from this one — and each \
                 rewritten statement was read back. Bindings under held (each macro hold names \
                 its macro and file) and statements under skipped are left in place, untouched \
                 by the plan. Sorting is left to the formatter.",
    })
}

/// The plan's completeness. Every removal already stands on its own evidence: no code occurrence
/// in the binding's scope, every hold checked, every rewritten statement read back. What is left
/// to prove is that the file still parses, which only `syn` proves (Rust); the lexical gate of
/// every other language leaves the plan `PARTIAL`. A binding left in place is not an open point:
/// it is listed under `held`, never under `uncertainReferences`, so the label is the same in the
/// plan, its preview and its apply.
fn completeness(path: &str, source: &str, outcome: &Outcome) -> OpenPoints {
    let mut completeness = OpenPoints::new();
    let rewrites = outcome.rewrites.iter().collect::<Vec<_>>();
    match apply_all(source, &rewrites) {
        Some(after) => completeness.syntax(path, &after),
        None => completeness.open(super::name_net::SYNTAX_CHECK_FAILED),
    };
    completeness
}

#[cfg(test)]
mod tests {
    use super::{Fuel, Outcome, Rewrite, runs, settle, splice};

    fn rewrite(start: usize, end: usize, removed: &str) -> Rewrite {
        Rewrite {
            start,
            end,
            after: String::new(),
            removed: vec![removed.to_owned()],
        }
    }

    #[test]
    fn one_rewrite_that_does_not_read_back_does_not_block_the_others() {
        let source = "aa\nbb\ncc\n";
        let mut outcome = Outcome {
            rewrites: vec![
                rewrite(0, 3, "aa"),
                rewrite(3, 6, "bb"),
                rewrite(6, 9, "cc"),
            ],
            statements: 3,
            ..Outcome::default()
        };
        // The file reads back wrong whenever `bb` is cut.
        settle("a.py", source, &mut outcome, |after, _| {
            (!after.contains("bb")).then(|| "bb is gone".to_owned())
        })
        .expect("the good rewrites stand");
        let kept = outcome
            .rewrites
            .iter()
            .flat_map(|rewrite| rewrite.removed.clone())
            .collect::<Vec<_>>();
        assert_eq!(kept, vec!["aa", "cc"]);
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(
            outcome.skipped[0]
                .get("reason")
                .and_then(|reason| reason.as_str()),
            Some("bb is gone"),
            "the failure keeps its own reason"
        );
    }

    #[test]
    fn overlapping_rewrites_keep_the_first() {
        let source = "abcdef";
        let mut outcome = Outcome {
            rewrites: vec![rewrite(0, 4, "x"), rewrite(2, 6, "y")],
            statements: 2,
            ..Outcome::default()
        };
        settle("a.js", source, &mut outcome, |_, _| None).expect("settles");
        assert_eq!(outcome.rewrites.len(), 1);
        assert_eq!(outcome.skipped.len(), 1);
    }

    #[test]
    fn a_loop_that_stops_advancing_still_ends_on_its_fuel() {
        let mut fuel = Fuel::for_input(10);
        let at = 0_usize;
        let mut steps = 0_usize;
        while at < 1 && fuel.step() {
            steps += 1;
        }
        assert!(fuel.exhausted());
        assert_eq!(steps, 10 * 8 + 64);
        assert!(!fuel.step(), "an exhausted budget stays exhausted");
    }

    #[test]
    fn runs_take_the_separator_of_the_surviving_neighbour() {
        let source = "a, b, c";
        let spans = [(0, 1), (3, 4), (6, 7)];
        let cut = |drop: &[bool]| runs(source, &spans, drop, "//");
        assert_eq!(cut(&[true, false, false]), vec![(0, 3)]);
        assert_eq!(cut(&[false, false, true]), vec![(4, 7)]);
        assert_eq!(cut(&[false, true, true]), vec![(1, 7)]);
        assert!(cut(&[true, true, true]).is_empty());
    }

    #[test]
    fn a_trailing_run_on_lines_of_its_own_leaves_the_survivor_its_comment() {
        let cut = |source: &str, survivor: &str, dropped: &[&str], comment: &str| {
            let mut spans = vec![];
            for name in std::iter::once(&survivor).chain(dropped) {
                let start = source.find(name).expect("member");
                spans.push((start, start + name.len()));
            }
            let mut drop = vec![false];
            drop.extend(dropped.iter().map(|_| true));
            let cuts = runs(source, &spans, &drop, comment)
                .into_iter()
                .map(|(start, end)| (start, end, String::new()))
                .collect::<Vec<_>>();
            splice(source, 0, source.len(), &cuts).expect("fits")
        };
        assert_eq!(
            cut(
                "{\r\n    one, // kept\r\n    two,\r\n    // about the last\r\n    three, // gone\r\n}",
                "one",
                &["two", "three"],
                "//"
            ),
            "{\r\n    one, // kept\r\n}"
        );
        assert_eq!(
            cut("(join,  # kept\n    basename)", "join", &["basename"], "#"),
            "(join,  # kept\n)"
        );
        assert_eq!(
            cut(
                "(join,  # kept\n\n    # about it\n    basename,  # gone\n)",
                "join",
                &["basename"],
                "#"
            ),
            "(join,  # kept\n)"
        );
        assert_eq!(
            cut("(join,  # kept\n    basename,)", "join", &["basename"], "#"),
            "(join,  # kept\n)"
        );
        // A `\` continuation, a comma-first list and one line keep the cut from the survivor.
        assert_eq!(
            cut(
                "import getcwd, \\\n    getpid  # x",
                "getcwd",
                &["getpid"],
                "#"
            ),
            "import getcwd  # x"
        );
        assert_eq!(
            cut("(join\n    , basename)", "join", &["basename"], "#"),
            "(join)"
        );
        assert_eq!(cut("{a, b} // c", "a", &["b"], "//"), "{a} // c");
    }

    #[test]
    fn a_splice_refuses_cuts_that_overlap_or_leave_the_range() {
        let source = "abcdef";
        assert_eq!(
            splice(
                source,
                0,
                6,
                &[(1, 2, String::new()), (4, 5, "X".to_owned())]
            ),
            Some("acdXf".to_owned())
        );
        assert_eq!(
            splice(
                source,
                0,
                6,
                &[(1, 3, String::new()), (2, 4, String::new())]
            ),
            None
        );
        assert_eq!(splice(source, 0, 3, &[(2, 5, String::new())]), None);
    }
}
