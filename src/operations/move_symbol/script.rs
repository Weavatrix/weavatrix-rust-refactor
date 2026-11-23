//! Planning an ES-module JavaScript or TypeScript move.
//!
//! Only module top-level declarations move: a local `const run` inside another function is not a
//! sibling, so it is never imported. The moved code's siblings must already be exported (an
//! import of an unexported name is a `SyntaxError` at link time), and the moved declaration is
//! exported when its old file, which then imports it, still uses it.
//!
//! Every occurrence of the name in the repository is accounted for: imports of the old file are
//! retargeted; a namespace import, a dynamic `import()`/`require`, an `export * from` chain or an
//! aliased package path that may reach it is not provable, so it leaves the plan `PARTIAL` with
//! the file named in `uncertainReferences`.

use super::super::move_imports::{self, Origin, Retargets, Style};
use super::text::{self, Before, Eol};
use super::{Planned, Request};
use crate::declaration::removal_span;
use crate::lexical::{Occurrence, code_only, repository_occurrences};
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_parse::{Declaration, Facts};

/// Plans the move, or refuses it with the status that says why.
pub(super) fn plan(request: &Request<'_>) -> Result<Planned, Value> {
    let blocked = |reason: String| request.refuse("BLOCKED", reason, Vec::new());
    let source_code = code_only(request.from, request.source);
    if common_js(&source_code)
        || request
            .destination
            .is_some_and(|text| common_js(&code_only(request.to, text)))
    {
        return Err(request.refuse(
            "NOT_SUPPORTED",
            "require/module.exports modules are not ES modules; a move cannot retarget them",
            Vec::new(),
        ));
    }
    let facts = weavatrix_parse::extract_path(request.from, request.source)
        .ok_or_else(|| blocked(format!("{} cannot be parsed", request.from)))?;
    let declaration = top_level(&facts, &source_code)
        .find(|declaration| declaration.name == request.name)
        .ok_or_else(|| {
            request.refuse(
                "NOT_SUPPORTED",
                format!(
                    "`{}` is not a module top-level declaration of {}; only those move",
                    request.name, request.from
                ),
                Vec::new(),
            )
        })?;
    let range = request.range;
    if !range.end_proven {
        return Err(blocked(
            "the end of the declaration could not be proven; cutting it would cut the wrong bytes"
                .to_owned(),
        ));
    }
    if request
        .source
        .get(range.start..)
        .is_some_and(|rest| rest.starts_with("export default"))
    {
        return Err(request.refuse(
            "NOT_SUPPORTED",
            "a default export is imported under any name; moving it is not planned",
            Vec::new(),
        ));
    }
    let cut = removal_span(request.source, &range)
        .ok_or_else(|| blocked("the extent of the declaration could not be proven".to_owned()))?;
    let shared = top_level(&facts, &source_code).any(|other| {
        other.name != request.name && other.span.start >= cut.0 && other.span.start < cut.1
    });
    if shared {
        return Err(blocked(
            "the statement declares more than one name; moving it would move the others too"
                .to_owned(),
        ));
    }
    let moving = Moving::new(request, declaration, cut)?;
    let destination = Destination::read(request)?;
    let lines = moving.needs(request, &facts, &destination)?;
    let mut planned = Planned::default();
    let retargets = move_imports::retargets(
        request.state,
        &Origin {
            from: request.from,
            to_file: request.to,
            name: request.name,
        },
    );
    write(
        request,
        &moving,
        &destination,
        &lines,
        &retargets,
        &mut planned,
    );
    classify(request, &retargets, &mut planned);
    Ok(planned)
}

/// Whether `code` (strings and comments blanked) uses `require`, `module.exports` or `exports.`.
fn common_js(code: &str) -> bool {
    text::words(code).into_iter().any(|(offset, word)| {
        let rest = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        let free = text::before(code, offset) != Before::Member;
        match word {
            "require" => free && rest.starts_with('('),
            "exports" => free && rest.starts_with('.'),
            "module" => free && rest.starts_with(".exports"),
            _ => false,
        }
    })
}

/// Declarations at module top level: no enclosing declaration and no enclosing bracket.
fn top_level<'f>(facts: &'f Facts, code: &'f str) -> impl Iterator<Item = &'f Declaration> {
    facts.declarations.iter().filter(move |declaration| {
        declaration.owner.is_none() && depth(code, declaration.span.start) == 0
    })
}

fn depth(code: &str, offset: usize) -> i64 {
    code.get(..offset)
        .unwrap_or_default()
        .chars()
        .map(|character| match character {
            '{' | '(' | '[' => 1,
            '}' | ')' | ']' => -1,
            _ => 0,
        })
        .sum()
}

/// Names `export { a, b as c }` clauses (without `from`) export from `code`.
fn clause_exports(code: &str) -> BTreeSet<String> {
    let mut exported = BTreeSet::new();
    for (offset, word) in text::words(code) {
        if word != "export" {
            continue;
        }
        let rest = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        let Some(body) = rest.strip_prefix('{') else {
            continue;
        };
        let Some(close) = body.find('}') else {
            continue;
        };
        if body
            .get(close + 1..)
            .is_some_and(|tail| tail.trim_start().starts_with("from"))
        {
            continue;
        }
        for entry in body.get(..close).unwrap_or_default().split(',') {
            let exported_as = entry.rsplit(" as ").next().unwrap_or(entry).trim();
            if !exported_as.is_empty() {
                exported.insert(exported_as.to_owned());
            }
        }
    }
    exported
}

/// The moved declaration and what it needs.
struct Moving {
    cut: (usize, usize),
    /// From the attached trivia through the end, as written.
    text: String,
    /// Where `export ` goes in `text` when the declaration has to gain it.
    export_at: Option<usize>,
    /// Exported from the old file, so importers retargeted at the new one need it exported.
    public: bool,
    code: String,
}

impl Moving {
    fn new(
        request: &Request<'_>,
        declaration: &Declaration,
        cut: (usize, usize),
    ) -> Result<Self, Value> {
        let range = request.range;
        let start = text::line_start(request.source, range.leading);
        let written = request
            .source
            .get(start..range.end)
            .ok_or_else(|| super::super::stale_graph(request.from))?
            .to_owned();
        let public = declaration.exported
            || clause_exports(&code_only(request.from, request.source)).contains(request.name);
        let at = range.start.saturating_sub(start);
        Ok(Self {
            cut,
            code: code_only(request.from, &written),
            export_at: (!written_exports(&written, at)).then_some(at),
            public,
            text: written,
        })
    }

    /// The text written into the destination, LF endings, exported when `export` is set.
    fn render(&self, export: bool) -> String {
        let text = match (export, self.export_at) {
            (true, Some(at)) => format!(
                "{}export {}",
                self.text.get(..at).unwrap_or_default(),
                self.text.get(at..).unwrap_or_default()
            ),
            _ => self.text.clone(),
        };
        text::lf(&text)
    }

    /// The import lines the destination needs, or the refusal that says why it cannot have them.
    fn needs(
        &self,
        request: &Request<'_>,
        facts: &Facts,
        destination: &Destination,
    ) -> Result<Vec<String>, Value> {
        let used = text::free_names(&self.code)
            .into_iter()
            .collect::<BTreeSet<_>>();
        let source_code = code_only(request.from, request.source);
        let clause = clause_exports(&source_code);
        let mut blocked = Vec::new();
        let mut wanted: Vec<(String, String, String, String)> = Vec::new();
        for sibling in top_level(facts, &source_code) {
            let inside = sibling.span.start >= self.cut.0 && sibling.span.start < self.cut.1;
            if inside || sibling.name == request.name || !used.contains(&sibling.name) {
                continue;
            }
            let default = request
                .source
                .get(sibling.span.start..)
                .is_some_and(|rest| rest.starts_with("export default"));
            if (sibling.exported || clause.contains(&sibling.name)) && !default {
                wanted.push((
                    sibling.name.clone(),
                    sibling.name.clone(),
                    request.from.to_owned(),
                    destination.style.specifier(request.to, request.from),
                ));
            } else {
                blocked.push(json!({
                    "name": sibling.name,
                    "reason": format!("`{}` is not exported by {}; the moved code calls it", sibling.name, request.from),
                }));
            }
        }
        for import in &facts.imports {
            if move_imports::points_at(request.from, &import.specifier, request.to) {
                continue;
            }
            for binding in &import.bindings {
                if binding.local == request.name || !used.contains(&binding.local) {
                    continue;
                }
                let target = move_imports::resolve_script(request.from, &import.specifier);
                let specifier = target.as_deref().map_or_else(
                    || import.specifier.clone(),
                    |resolved| crate::specifier::rewrite(request.to, &import.specifier, resolved),
                );
                wanted.push((
                    binding.imported.clone(),
                    binding.local.clone(),
                    target.unwrap_or_else(|| import.specifier.clone()),
                    specifier,
                ));
            }
        }
        if !blocked.is_empty() {
            return Err(request.refuse(
                "BLOCKED",
                format!(
                    "the moved code names declarations {} does not export; export them first",
                    request.from
                ),
                blocked,
            ));
        }
        destination.lines(request, wanted)
    }
}

/// Whether the declaration text already starts with `export` at its declaration start.
fn written_exports(text: &str, at: usize) -> bool {
    text.get(at..)
        .is_some_and(|rest| rest.starts_with("export"))
}

/// The destination as it is, or `None` text when it is created.
struct Destination {
    text: Option<String>,
    facts: Option<Facts>,
    style: Style,
}

impl Destination {
    fn read(request: &Request<'_>) -> Result<Self, Value> {
        let Some(text) = request.destination else {
            let source = weavatrix_parse::extract_path(request.from, request.source);
            let imports = source.map(|facts| facts.imports).unwrap_or_default();
            return Ok(Self {
                text: None,
                facts: None,
                style: Style::of(request.from, request.source, &imports),
            });
        };
        let facts = weavatrix_parse::extract_path(request.to, text).ok_or_else(|| {
            request.refuse(
                "BLOCKED",
                format!("{} cannot be parsed", request.to),
                Vec::new(),
            )
        })?;
        let code = code_only(request.to, text);
        if let Some(clash) = top_level(&facts, &code).find(|found| found.name == request.name) {
            return Err(request.refuse(
                "CONFLICT",
                format!(
                    "{} already declares `{}`; a second declaration is a SyntaxError",
                    request.to, clash.name
                ),
                vec![json!({"file": request.to, "name": request.name})],
            ));
        }
        let imported = facts.imports.iter().any(|import| {
            !move_imports::points_at(request.to, &import.specifier, request.from)
                && import
                    .bindings
                    .iter()
                    .any(|binding| binding.local == request.name)
        });
        if imported {
            return Err(request.refuse(
                "CONFLICT",
                format!(
                    "{} already imports another `{}`; a second binding is a SyntaxError",
                    request.to, request.name
                ),
                vec![json!({"file": request.to, "name": request.name})],
            ));
        }
        Ok(Self {
            style: Style::of(request.to, text, &facts.imports),
            text: Some(text.to_owned()),
            facts: Some(facts),
        })
    }

    /// Import lines for `(imported, local, target, specifier)`, skipping what the destination
    /// already imports and refusing a name it binds to something else.
    fn lines(
        &self,
        request: &Request<'_>,
        wanted: Vec<(String, String, String, String)>,
    ) -> Result<Vec<String>, Value> {
        let mut bound: BTreeMap<String, (String, String)> = BTreeMap::new();
        if let (Some(facts), Some(text)) = (&self.facts, &self.text) {
            let code = code_only(request.to, text);
            for declared in top_level(facts, &code) {
                bound.insert(declared.name.clone(), (String::new(), String::new()));
            }
            for import in &facts.imports {
                let target = move_imports::resolve_script(request.to, &import.specifier)
                    .unwrap_or_else(|| import.specifier.clone());
                for binding in &import.bindings {
                    bound.insert(
                        binding.local.clone(),
                        (binding.imported.clone(), target.clone()),
                    );
                }
            }
        }
        let mut lines = Vec::new();
        let mut conflicts = Vec::new();
        for (imported, local, target, specifier) in wanted {
            match bound.get(&local) {
                Some((have, at)) if *have == imported && same_target(at, &target) => continue,
                Some(_) => {
                    conflicts.push(json!({"name": local, "file": request.to}));
                    continue;
                }
                None => {}
            }
            let line = self
                .style
                .statement("import", &imported, &local, &specifier);
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        if conflicts.is_empty() {
            Ok(lines)
        } else {
            Err(request.refuse(
                "CONFLICT",
                format!(
                    "{} already binds name(s) the moved code needs to something else",
                    request.to
                ),
                conflicts,
            ))
        }
    }
}

fn same_target(left: &str, right: &str) -> bool {
    let stem = |path: &str| {
        path.rsplit_once('.')
            .map_or(path, |(stem, _)| stem)
            .to_owned()
    };
    left == right || stem(left) == stem(right)
}

fn write(
    request: &Request<'_>,
    moving: &Moving,
    destination: &Destination,
    lines: &[String],
    retargets: &Retargets,
    planned: &mut Planned,
) {
    for edit in &retargets.edits {
        let Some(text) = crate::evidence::read_source(request.state.root(), &edit.file) else {
            continue;
        };
        planned
            .edits
            .replace(&edit.file, &text, edit.start, edit.end, &edit.after);
        planned.explained.range(&edit.file, edit.start, edit.end);
        if edit.file != request.to {
            planned.rewritten.insert(edit.file.clone());
        }
    }
    let remaining = text::blank(&code_only(request.from, request.source), &[moving.cut]);
    let still_used = text::words(&remaining).into_iter().any(|(offset, word)| {
        word == request.name && text::before(&remaining, offset) != Before::Member
    });
    let export = moving.export_at.is_some() && (still_used || moving.public);
    planned
        .edits
        .replace(request.from, request.source, moving.cut.0, moving.cut.1, "");
    let source_facts = weavatrix_parse::extract_path(request.from, request.source);
    let imports = source_facts.map(|facts| facts.imports).unwrap_or_default();
    let mut excluded = tidy_source(request, moving, &imports, planned);
    excluded.push(moving.cut);
    if still_used {
        let style = Style::of(request.from, request.source, &imports);
        let line = style.statement(
            "import",
            request.name,
            request.name,
            &style.specifier(request.from, request.to),
        );
        let (at, inserted) = import_insertion(
            request.source,
            &imports,
            &excluded,
            std::slice::from_ref(&line),
        );
        planned
            .edits
            .insert(request.from, request.source, at, &inserted);
        planned.adjustments.push(format!(
            "{} imports `{}` from {} now: `{line}`",
            request.from, request.name, request.to
        ));
    }
    if export {
        planned.adjustments.push(format!(
            "exported `{}` from {}: {} still uses it",
            request.name, request.to, request.from
        ));
    }
    let rendered = moving.render(export);
    let Some(text) = destination.text.as_deref() else {
        let mut content = text::block(lines);
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&rendered);
        content.push('\n');
        planned.creates.push((
            request.to.to_owned(),
            Eol::of(request.source).apply(&content),
        ));
        planned.adjustments.push(format!("created {}", request.to));
        return;
    };
    let imports = destination
        .facts
        .as_ref()
        .map(|facts| facts.imports.clone())
        .unwrap_or_default();
    if !lines.is_empty() {
        let removed = retargets
            .edits
            .iter()
            .filter(|edit| edit.file == request.to && edit.after.is_empty())
            .map(|edit| (edit.start, edit.end))
            .collect::<Vec<_>>();
        let (at, inserted) = import_insertion(text, &imports, &removed, lines);
        planned.edits.insert(request.to, text, at, &inserted);
    }
    let gap = if text.trim().is_empty() || text.ends_with("\n\n") || text.ends_with("\r\n\r\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    planned
        .edits
        .insert(request.to, text, text.len(), &format!("{gap}{rendered}\n"));
}

/// Drops the old file's import bindings that only the moved code used; returns the statements
/// removed whole.
fn tidy_source(
    request: &Request<'_>,
    moving: &Moving,
    imports: &[weavatrix_parse::Import],
    planned: &mut Planned,
) -> Vec<(usize, usize)> {
    let moved = text::free_names(&moving.code)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let mut hidden = vec![moving.cut];
    hidden.extend(
        imports
            .iter()
            .map(|import| (import.span.start, import.span.end)),
    );
    let remaining = text::blank(&code_only(request.from, request.source), &hidden);
    let left = text::words(&remaining)
        .into_iter()
        .map(|(_, word)| word)
        .collect::<BTreeSet<_>>();
    let mut removed = Vec::new();
    for import in imports {
        let inside = import.span.start >= moving.cut.0 && import.span.end <= moving.cut.1;
        if inside || import.reexport {
            continue;
        }
        let names = import
            .bindings
            .iter()
            .map(|binding| binding.local.as_str())
            .filter(|local| moved.contains(*local) && !left.contains(local))
            .collect::<Vec<_>>();
        if names.is_empty() {
            continue;
        }
        let Some((start, end, after)) = move_imports::unbind(request.source, import, &names) else {
            continue;
        };
        if after.is_empty() {
            removed.push((start, end));
        }
        planned
            .edits
            .replace(request.from, request.source, start, end, &after);
        planned.adjustments.push(format!(
            "removed the import of {} from {}: only the moved code used it",
            names.join(", "),
            request.from
        ));
    }
    removed
}

/// After the last import that stays, or at the top of the file.
fn import_insertion(
    text: &str,
    imports: &[weavatrix_parse::Import],
    excluded: &[(usize, usize)],
    lines: &[String],
) -> (usize, String) {
    let block = text::block(lines);
    let last = imports
        .iter()
        .filter(|import| {
            !excluded
                .iter()
                .any(|(start, end)| import.span.start < *end && import.span.end > *start)
        })
        .map(|import| import.span.end)
        .max();
    if let Some(end) = last {
        let at = text::line_end(text, end);
        let gap = if at == text.len() && !text.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        return (at, format!("{gap}{block}"));
    }
    let at = if text.starts_with("#!") {
        text::line_end(text, 0)
    } else {
        0
    };
    (at, format!("{block}\n"))
}

/// Accounts for every occurrence of the name; what cannot be accounted for stays unexplained.
fn classify(request: &Request<'_>, retargets: &Retargets, planned: &mut Planned) {
    let (found, _) = repository_occurrences(request.state, request.name);
    let mut by_file: BTreeMap<String, Vec<Occurrence>> = BTreeMap::new();
    for occurrence in found {
        if occurrence.occurrence.context.is_code() {
            by_file
                .entry(occurrence.file)
                .or_default()
                .push(occurrence.occurrence);
        }
    }
    let chain = star_chain(request.from, &retargets.stars);
    for (file, occurrences) in by_file {
        let explained = if file == request.from || !move_imports::is_script(&file) {
            occurrences.clone()
        } else {
            explained_in(request, &file, &occurrences, &chain, planned)
        };
        for occurrence in explained {
            planned
                .explained
                .range(&file, occurrence.start, occurrence.end);
        }
    }
}

/// Files that re-export the old file's whole surface, directly or through another such file.
fn star_chain(from: &str, stars: &[(String, String)]) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut frontier = vec![from.to_owned()];
    while let Some(target) = frontier.pop() {
        for (importer, star) in stars {
            if move_imports::points_at(importer, &relative(importer, star), &target)
                && reached.insert(importer.clone())
            {
                frontier.push(importer.clone());
            }
        }
    }
    reached
}

fn relative(importer: &str, target: &str) -> String {
    crate::specifier::between(importer, target)
}

/// The occurrences in one other script file that the plan accounts for.
fn explained_in(
    request: &Request<'_>,
    file: &str,
    occurrences: &[Occurrence],
    chain: &BTreeSet<String>,
    planned: &Planned,
) -> Vec<Occurrence> {
    let Some(source) = crate::evidence::read_source(request.state.root(), file) else {
        return Vec::new();
    };
    let Some(facts) = weavatrix_parse::extract_path(file, &source) else {
        return Vec::new();
    };
    let code = code_only(file, &source);
    let dynamic = code.contains("import(") || common_js(&code);
    let namespace = facts.imports.iter().any(|import| {
        move_imports::points_at(file, &import.specifier, request.from)
            && import
                .bindings
                .iter()
                .any(|binding| binding.imported == "*" || binding.imported == "default")
    });
    let rewritten = planned.rewritten.contains(file) || file == request.to;
    let imported_elsewhere = facts.imports.iter().find(|import| {
        import
            .bindings
            .iter()
            .any(|binding| binding.local == request.name)
    });
    let unprovable_import = imported_elsewhere.is_some_and(|import| {
        let through_chain = move_imports::resolve_script(file, &import.specifier)
            .is_some_and(|target| chain.iter().any(|barrel| same_target(barrel, &target)));
        let aliased = !crate::specifier::is_relative(&import.specifier)
            && import.specifier.starts_with(['@', '~', '#', '/'])
            && !import.specifier.starts_with("@types/");
        through_chain || aliased
    });
    occurrences
        .iter()
        .filter(|occurrence| match text::before(&source, occurrence.start) {
            Before::Member => !(namespace || dynamic),
            Before::Path | Before::Other => {
                if rewritten && !unprovable_import {
                    true
                } else if imported_elsewhere.is_some() {
                    !unprovable_import
                } else {
                    !dynamic
                }
            }
        })
        .copied()
        .collect()
}
