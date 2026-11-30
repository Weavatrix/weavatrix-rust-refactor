//! Import repairs that travel with a JavaScript or TypeScript symbol move.
//!
//! A file whose import named the symbol from its old file is retargeted at the new one, keeping
//! its alias and its `import`/`export ... from` form; the destination's own import of it goes,
//! because the declaration lives there now — unless it imported it under an alias, which then
//! imports from the destination itself. An `export * from` of the old file is recorded rather
//! than edited: whatever reached the symbol through it stops reaching it, and the move cannot be
//! complete. New import lines follow the file's own quote and semicolon style.
//!
//! Rust moves read `use` trees with `syn` instead (`move_symbol::rust_refs`).

use crate::specifier::{between, is_relative, resolve};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_parse::Import;
use weavatrix_rust::RepositoryState;

/// One replacement, in byte offsets of the file as it is now.
pub(super) struct ImportEdit {
    pub(super) file: String,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) after: String,
}

/// How a file writes an import: its quote, whether statements end with `;`, and whether
/// relative specifiers carry the file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Style {
    pub(super) quote: char,
    pub(super) semicolon: bool,
    pub(super) extension: bool,
}

impl Style {
    /// The style of `source`, read from its first import, or inferred from its statements.
    pub(super) fn of(path: &str, source: &str, imports: &[Import]) -> Self {
        Self::of_or(path, source, imports, None)
    }

    /// [`Style::of`], with `convention` (whether the repository's relative specifiers write
    /// their extension) deciding for a file that has no relative import of its own.
    pub(super) fn of_or(
        path: &str,
        source: &str,
        imports: &[Import],
        convention: Option<bool>,
    ) -> Self {
        let typescript = std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "ts" | "tsx" | "mts" | "cts"));
        let extension = imports
            .iter()
            .find(|import| is_relative(&import.specifier))
            .map_or(convention.unwrap_or(!typescript), |import| {
                written_extension(&import.specifier)
            });
        for import in imports {
            let Some(statement) = source.get(import.span.start..import.span.end) else {
                continue;
            };
            let Some(at) = statement.find(&import.specifier) else {
                continue;
            };
            let quote = statement
                .get(..at)
                .and_then(|head| head.chars().next_back())
                .filter(|quote| matches!(quote, '\'' | '"'))
                .unwrap_or('\'');
            return Self {
                quote,
                semicolon: semicolon_end(source, import.span.end) > import.span.end
                    || statement.trim_end().ends_with(';'),
                extension,
            };
        }
        Self {
            quote: '\'',
            semicolon: source.lines().any(|line| line.trim_end().ends_with(';')),
            extension,
        }
    }

    /// `import { imported as local } from 'specifier';` (or `export`, or a default/namespace
    /// form), in this style.
    pub(super) fn statement(
        self,
        keyword: &str,
        imported: &str,
        local: &str,
        specifier: &str,
    ) -> String {
        let quote = self.quote;
        let terminator = if self.semicolon { ";" } else { "" };
        let clause = match imported {
            "*" => format!("* as {local}"),
            "default" if keyword == "import" => local.to_owned(),
            _ if imported == local => format!("{{ {local} }}"),
            _ => format!("{{ {imported} as {local} }}"),
        };
        format!("{keyword} {clause} from {quote}{specifier}{quote}{terminator}")
    }

    /// `import { a, b as c } from 'specifier';` for several named bindings (`keyword` may be
    /// `import type`), in this style.
    pub(super) fn statement_many(
        self,
        keyword: &str,
        bindings: &[(String, String)],
        specifier: &str,
    ) -> String {
        let quote = self.quote;
        let terminator = if self.semicolon { ";" } else { "" };
        let clause = bindings
            .iter()
            .map(|(imported, local)| {
                if imported == local {
                    local.clone()
                } else {
                    format!("{imported} as {local}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{keyword} {{ {clause} }} from {quote}{specifier}{quote}{terminator}")
    }

    /// The relative specifier `importer` writes for `target`.
    pub(super) fn specifier(self, importer: &str, target: &str) -> String {
        let full = between(importer, target);
        if self.extension {
            return full;
        }
        full.rsplit_once('.')
            .filter(|(stem, _)| !stem.ends_with('.') && !stem.is_empty())
            .map_or(full.clone(), |(stem, _)| stem.to_owned())
    }
}

fn written_extension(specifier: &str) -> bool {
    specifier
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains('.') && !last.starts_with('.'))
}

/// The edits of a move outside the moved declaration.
#[derive(Default)]
pub(super) struct Retargets {
    pub(super) edits: Vec<ImportEdit>,
    /// Files other than the destination whose import of the symbol now names the new file.
    pub(super) rewritten: Vec<String>,
    /// `(importer, target)` of every binding-less `export * from` in the repository.
    pub(super) stars: Vec<(String, String)>,
    /// Relative script specifiers in the repository written with an extension, and without
    /// (the old file's included).
    pub(super) extension_votes: (usize, usize),
    /// Files that reach the old file as a whole — `import * as`, `import()`, a bare
    /// `import`/`require`, or `export *` — and so may name the symbol without importing it.
    pub(super) whole_module: Vec<String>,
    /// Relative specifiers in the repository that name a TypeScript file by its JavaScript
    /// extension (`./a.js` for `a.ts`, TypeScript's `NodeNext` convention), and by its own;
    /// counted in every script, the old file included.
    pub(super) typescript_votes: (usize, usize),
    /// Every indexed script, for resolving a specifier to the file it loads.
    pub(super) index: Scripts,
    /// The static links of every indexed script as it is now (see [`links`]).
    pub(super) links: BTreeMap<String, Vec<Link>>,
}

/// One binding a static import or re-export carries.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Carried {
    /// The name the loaded module exports (`*` for a namespace, `default`).
    pub(super) imported: String,
    /// The name it binds in the importer; empty for a re-export, which binds none.
    pub(super) local: String,
    /// Written type-only (`import { type T }`): erased, never read at run time.
    pub(super) type_only: bool,
}

/// A module an importer loads before its own code runs: a static `import`, a side-effect
/// `import './x'`, or an `export ... from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Link {
    /// The indexed script it names.
    pub(super) target: String,
    pub(super) carried: Vec<Carried>,
}

/// The indexed scripts, by path and by path without the script extension.
#[derive(Debug, Clone, Default)]
pub(super) struct Scripts {
    files: BTreeSet<String>,
    stems: BTreeMap<String, Vec<String>>,
}

impl Scripts {
    pub(super) fn new(files: impl IntoIterator<Item = String>) -> Self {
        let mut index = Self::default();
        for file in files {
            index.insert(file);
        }
        index
    }

    /// Adds a file the plan creates.
    pub(super) fn insert(&mut self, file: String) {
        let stems = self.stems.entry(script_stem(&file).to_owned()).or_default();
        if !stems.contains(&file) {
            stems.push(file.clone());
            stems.sort_unstable();
        }
        self.files.insert(file);
    }

    /// The indexed script a relative specifier in `importer` loads: the file it names, the
    /// file its stem names (`./a` or `./a.js` for `a.ts`), or that directory's `index` file.
    pub(super) fn resolve(&self, importer: &str, specifier: &str) -> Option<String> {
        let resolved = resolve_script(importer, specifier)?;
        if self.files.contains(&resolved) {
            return Some(resolved);
        }
        let by_stem = |stem: &str| {
            self.stems
                .get(stem)
                .and_then(|found| found.first().cloned())
        };
        by_stem(script_stem(&resolved)).or_else(|| by_stem(&format!("{resolved}/index")))
    }
}

/// The static links of `file` (text `text`, parsed `imports`): every `import`/`export ... from`
/// statement that names an indexed script. A dynamic `import()` and a `require` load their
/// module when they run, not before the importer does, so they are no link; an `import type`
/// or `export type` statement is erased by every compiler. A declaration file links nothing.
pub(super) fn links(file: &str, text: &str, imports: &[Import], index: &Scripts) -> Vec<Link> {
    if declaration_file(file) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for import in imports {
        let statement = text.get(import.span.start..).unwrap_or_default();
        if !static_statement(statement) || erased_statement(statement) {
            continue;
        }
        let Some(target) = index.resolve(file, &import.specifier) else {
            continue;
        };
        if target == file || declaration_file(&target) {
            continue;
        }
        let carried = import
            .bindings
            .iter()
            .map(|binding| Carried {
                imported: binding.imported.clone(),
                local: if import.reexport {
                    String::new()
                } else {
                    binding.local.clone()
                },
                type_only: type_binding(text, import, &binding.local),
            })
            .collect();
        found.push(Link { target, carried });
    }
    found
}

/// Whether a statement starting here is an `import ... from`, `import 'x'` or `export ...
/// from`, rather than an `import(..)` call or a `require(..)`.
fn static_statement(statement: &str) -> bool {
    if let Some(rest) = statement.strip_prefix("import") {
        return !rest.trim_start().starts_with('(');
    }
    statement.starts_with("export")
}

/// Whether a statement starting here is `import type ..` or `export type ..` as a whole.
fn erased_statement(statement: &str) -> bool {
    let Some(rest) = statement
        .strip_prefix("import")
        .or_else(|| statement.strip_prefix("export"))
    else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(after) = rest.strip_prefix("type") else {
        return false;
    };
    // `import type from './x'` imports a default export named `type`.
    let after_trimmed = after.trim_start();
    (after.starts_with(char::is_whitespace) || after.starts_with(['{', '*']))
        && !after_trimmed.starts_with("from")
        && !after_trimmed.starts_with(',')
}

/// A TypeScript declaration file, which only describes types.
fn declaration_file(path: &str) -> bool {
    [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

impl Retargets {
    /// Whether the repository names TypeScript files by their JavaScript extension
    /// (`./a.js` for `a.ts`) more often than by their own.
    pub(super) fn typescript_as_javascript(&self) -> bool {
        let (javascript, own) = self.typescript_votes;
        javascript > own
    }

    /// Whether the repository's relative specifiers write the file extension (`./a.ts`), when
    /// most of them agree; for a file with no relative import of its own to copy.
    pub(super) fn extension_convention(&self) -> Option<bool> {
        let (with, without) = self.extension_votes;
        match with.cmp(&without) {
            std::cmp::Ordering::Greater => Some(true),
            std::cmp::Ordering::Less => Some(false),
            std::cmp::Ordering::Equal => None,
        }
    }
}

pub(super) struct Origin<'a> {
    pub(super) from: &'a str,
    pub(super) to_file: &'a str,
    pub(super) name: &'a str,
}

/// Retargets every import of the symbol from its old file, in every indexed script file.
pub(super) fn retargets(state: &RepositoryState, origin: &Origin<'_>) -> Retargets {
    let scripts = indexed_scripts(state);
    let mut found = Retargets {
        index: Scripts::new(scripts.iter().cloned()),
        ..Retargets::default()
    };
    for file in &scripts {
        let Some(text) = crate::evidence::read_source(state.root(), file) else {
            continue;
        };
        let Some(facts) = weavatrix_parse::extract_path(file, &text) else {
            continue;
        };
        let links = links(file, &text, &facts.imports, &found.index);
        found.links.insert(file.clone(), links);
        for import in &facts.imports {
            vote_extension(&import.specifier, &mut found.extension_votes);
            vote_typescript(
                file,
                &import.specifier,
                &scripts,
                &mut found.typescript_votes,
            );
        }
        if *file == origin.from {
            continue;
        }
        let file = file.clone();
        let style = Style::of(&file, &text, &facts.imports);
        let mut changed = false;
        for import in &facts.imports {
            let whole = (import.bindings.is_empty() && import.names.is_empty())
                || import
                    .bindings
                    .iter()
                    .any(|binding| binding.imported == "*");
            if whole
                && points_at(&file, &import.specifier, origin.from)
                && !found.whole_module.contains(&file)
            {
                found.whole_module.push(file.clone());
            }
            if import.reexport && import.bindings.is_empty() && import.names.is_empty() {
                if let Some(target) = resolve_script(&file, &import.specifier) {
                    found.stars.push((file.clone(), target));
                }
                continue;
            }
            if !names_symbol(import, origin.name)
                || !points_at(&file, &import.specifier, origin.from)
            {
                continue;
            }
            if let Some(edit) = retarget(&file, &text, import, origin, style) {
                found.edits.push(edit);
                changed = true;
            }
        }
        if changed && file != origin.to_file {
            found.rewritten.push(file);
        }
    }
    found
}

/// Counts a relative specifier that names a script, or no extension at all, into
/// `(with extension, without)`.
fn vote_extension(specifier: &str, votes: &mut (usize, usize)) {
    if !is_relative(specifier) {
        return;
    }
    let last = specifier.rsplit('/').next().unwrap_or(specifier);
    match last.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => {
            if SCRIPT_EXTENSIONS.contains(&extension) {
                votes.0 += 1;
            }
        }
        _ if last != "." && last != ".." => votes.1 += 1,
        _ => {}
    }
}

const SCRIPT_EXTENSIONS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts"];

/// Counts a relative specifier that names an indexed TypeScript file into `(by its JavaScript
/// extension, by its own)`: `./a.js` for `a.ts` when no `a.js` exists, or `./a.ts`.
fn vote_typescript(
    importer: &str,
    specifier: &str,
    scripts: &[String],
    votes: &mut (usize, usize),
) {
    let Some(resolved) = resolve_script(importer, specifier) else {
        return;
    };
    let Some((stem, extension)) = resolved.rsplit_once('.') else {
        return;
    };
    let indexed = |path: &str| {
        scripts
            .binary_search_by(|file| file.as_str().cmp(path))
            .is_ok()
    };
    if matches!(extension, "ts" | "tsx" | "mts" | "cts") {
        if indexed(&resolved) {
            votes.1 += 1;
        }
        return;
    }
    let typescript: &[&str] = match extension {
        "js" => &["ts", "tsx"],
        "jsx" => &["tsx"],
        "mjs" => &["mts"],
        "cjs" => &["cts"],
        _ => &[],
    };
    if !indexed(&resolved)
        && typescript
            .iter()
            .any(|own| indexed(&format!("{stem}.{own}")))
    {
        votes.0 += 1;
    }
}

/// `specifier` naming a TypeScript file by the JavaScript extension it compiles to (`./b.js`
/// for `./b.ts`, `.mjs` for `.mts`, `.cjs` for `.cts`); any other specifier unchanged.
pub(super) fn javascript_extension(specifier: &str) -> String {
    let Some((stem, extension)) = specifier.rsplit_once('.') else {
        return specifier.to_owned();
    };
    let javascript = match extension {
        "ts" | "tsx" => "js",
        "mts" => "mjs",
        "cts" => "cjs",
        _ => return specifier.to_owned(),
    };
    if stem.ends_with('/') || stem.ends_with('.') || stem.is_empty() {
        return specifier.to_owned();
    }
    format!("{stem}.{javascript}")
}

/// Whether one of `imports` names a relative file with a TypeScript extension (`./a.ts`).
pub(super) fn writes_typescript_extension(imports: &[Import]) -> bool {
    imports.iter().any(|import| {
        is_relative(&import.specifier)
            && import
                .specifier
                .rsplit_once('.')
                .is_some_and(|(_, extension)| matches!(extension, "ts" | "tsx" | "mts" | "cts"))
    })
}

/// Whether the binding of `import` that `local` names is written type-only: the whole
/// statement (`import type { .. }`) or the binding (`import { f, type Opts }`).
pub(super) fn type_binding(source: &str, import: &Import, local: &str) -> bool {
    if import.type_only {
        return true;
    }
    let end = semicolon_end(source, import.span.end);
    let Some(statement) = source.get(import.span.start..end) else {
        return false;
    };
    let (imported, local) = import
        .bindings
        .iter()
        .find(|binding| binding.local == local)
        .map_or((local, local), |binding| {
            (binding.imported.as_str(), binding.local.as_str())
        });
    binding_at(statement, imported, local).is_some_and(|(start, _)| {
        statement
            .get(..start)
            .is_some_and(|head| type_modifier(head).is_some())
    })
}

/// When `head` (the text before a binding) ends with an inline `type` modifier after `{` or
/// `,`, where that modifier starts.
fn type_modifier(head: &str) -> Option<usize> {
    let trimmed = head.trim_end();
    if trimmed.len() == head.len() {
        return None; // `type` must be followed by whitespace
    }
    let before = trimmed.strip_suffix("type")?;
    before
        .trim_end()
        .ends_with(['{', ','])
        .then_some(before.len())
}

fn retarget(
    file: &str,
    source: &str,
    import: &Import,
    origin: &Origin<'_>,
    style: Style,
) -> Option<ImportEdit> {
    let end = semicolon_end(source, import.span.end);
    let statement = source.get(import.span.start..end)?;
    let sole = sole_binding(import, origin.name);
    // The destination still calls an alias it imported (`import { helper as h }`): the alias
    // stays, imported from the destination itself, which an ES module may do.
    let aliased = import
        .bindings
        .iter()
        .any(|binding| binding.imported == origin.name && binding.local != origin.name);
    let (start, end, after) = if file == origin.to_file && !aliased {
        let local = import
            .bindings
            .iter()
            .find(|binding| binding.local == origin.name || binding.imported == origin.name)
            .map_or(origin.name, |binding| binding.local.as_str());
        unbind(source, import, &[local])?
    } else if sole {
        let updated = retarget_relative(file, &import.specifier, origin.from, origin.to_file);
        (
            import.span.start,
            end,
            statement.replacen(&import.specifier, &updated, 1),
        )
    } else {
        let binding = import
            .bindings
            .iter()
            .find(|binding| binding.local == origin.name || binding.imported == origin.name)?;
        // `import { f, type Opts }` keeps `Opts` type-only in its own statement: under
        // `verbatimModuleSyntax` or Node's type stripping, a value import of a type fails.
        let typed = type_binding(source, import, &binding.local);
        let keyword = match (import.reexport, typed) {
            (true, true) => "export type",
            (true, false) => "export",
            (false, true) => "import type",
            (false, false) => "import",
        };
        let specifier = retarget_relative(file, &import.specifier, origin.from, origin.to_file);
        let fresh = if typed {
            style.statement_many(
                keyword,
                &[(binding.imported.clone(), binding.local.clone())],
                &specifier,
            )
        } else {
            style.statement(keyword, &binding.imported, &binding.local, &specifier)
        };
        let without = remove_binding(statement, import, origin.name);
        (import.span.start, end, format!("{without}\n{fresh}"))
    };
    Some(ImportEdit {
        file: file.to_owned(),
        start,
        end,
        after,
    })
}

/// The edit that removes the bindings `names` from `import`: the whole statement, its line
/// included, when no other binding is left.
pub(super) fn unbind(
    source: &str,
    import: &Import,
    names: &[&str],
) -> Option<(usize, usize, String)> {
    let end = semicolon_end(source, import.span.end);
    let mut statement = source.get(import.span.start..end)?.to_owned();
    let locals = locals_of(import);
    if locals.iter().all(|local| names.contains(local)) {
        return Some((
            blank_line_start(source, import.span.start),
            eat_terminator(source, import.span.end),
            String::new(),
        ));
    }
    for name in names {
        statement = remove_binding(&statement, import, name);
    }
    Some((import.span.start, end, statement))
}

fn semicolon_end(source: &str, end: usize) -> usize {
    if source.as_bytes().get(end) == Some(&b';') {
        end + 1
    } else {
        end
    }
}

fn retarget_relative(importer: &str, specifier: &str, from: &str, to_file: &str) -> String {
    let updated = between(importer, to_file);
    if written_extension(specifier) {
        // `./a.js` written for `a.ts` (TypeScript's NodeNext convention) names the new file the
        // same way: `./b.js` for `b.ts`.
        let extension = |path: &str| {
            path.rsplit('/')
                .next()
                .and_then(|last| last.rsplit_once('.'))
                .map(|(_, extension)| extension.to_owned())
        };
        if let (Some(written), Some(actual), Some(target)) =
            (extension(specifier), extension(from), extension(to_file))
            && written != actual
            && target == actual
            && let Some((stem, _)) = updated.rsplit_once('.')
        {
            return format!("{stem}.{written}");
        }
        return updated;
    }
    match updated.rsplit_once('.') {
        Some((stem, _)) => stem.to_owned(),
        None => updated,
    }
}

/// The script file a relative specifier resolves to, extension as the importer wrote it.
pub(super) fn resolve_script(importer: &str, specifier: &str) -> Option<String> {
    is_relative(specifier)
        .then(|| resolve(importer, specifier))
        .flatten()
}

/// Whether a relative specifier in `importer` names `file`: exactly, without its extension, or
/// with `.js` written for a `.ts` file.
pub(super) fn points_at(importer: &str, specifier: &str, file: &str) -> bool {
    let Some(resolved) = resolve_script(importer, specifier) else {
        return false;
    };
    resolved == file || script_stem(&resolved) == script_stem(file)
}

fn script_stem(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, extension))
            if matches!(
                extension,
                "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts"
            ) && !stem.ends_with('/') =>
        {
            stem
        }
        _ => path,
    }
}

pub(super) fn names_symbol(import: &Import, name: &str) -> bool {
    if import.bindings.is_empty() {
        return import.names.iter().any(|local| local == name);
    }
    import
        .bindings
        .iter()
        .any(|binding| binding.local == name || binding.imported == name)
}

fn sole_binding(import: &Import, name: &str) -> bool {
    let locals = locals_of(import);
    if locals.len() != 1 {
        return false;
    }
    if import.bindings.is_empty() {
        return locals.first().is_some_and(|local| *local == name);
    }
    import
        .bindings
        .iter()
        .any(|binding| binding.local == name || binding.imported == name)
}

fn locals_of(import: &Import) -> Vec<&str> {
    if import.bindings.is_empty() {
        import.names.iter().map(String::as_str).collect()
    } else {
        import
            .bindings
            .iter()
            .map(|binding| binding.local.as_str())
            .collect()
    }
}

fn remove_binding(statement: &str, import: &Import, name: &str) -> String {
    let (imported, local) = import
        .bindings
        .iter()
        .find(|binding| binding.local == name || binding.imported == name)
        .map_or((name, name), |binding| {
            (binding.imported.as_str(), binding.local.as_str())
        });
    let Some((start, end)) = binding_with_modifier(statement, imported, local) else {
        return statement.to_owned();
    };
    let (start, end) = comma_around(statement, start, end);
    let mut out = String::new();
    out.push_str(statement.get(..start).unwrap_or(""));
    out.push_str(statement.get(end..).unwrap_or(""));
    out
}

fn binding_at(statement: &str, imported: &str, local: &str) -> Option<(usize, usize)> {
    if imported != local {
        let phrase = format!("{imported} as {local}");
        if let Some(start) = statement.find(&phrase) {
            return Some((start, start + phrase.len()));
        }
    }
    let start = word_at(statement, local)?;
    Some((start, start + local.len()))
}

/// [`binding_at`], widened over an inline `type` modifier written before the binding, so
/// removing `Opts` from `{ f, type Opts }` leaves `{ f }` rather than `{ f, type }`.
fn binding_with_modifier(statement: &str, imported: &str, local: &str) -> Option<(usize, usize)> {
    let (start, end) = binding_at(statement, imported, local)?;
    let start = statement
        .get(..start)
        .and_then(type_modifier)
        .unwrap_or(start);
    Some((start, end))
}

/// Widens a binding's range over one separating comma and the spaces after it, so removing
/// `a` from `{ a, b }` leaves `{ b }` rather than `{  b }`.
fn comma_around(text: &str, start: usize, end: usize) -> (usize, usize) {
    let Some(rest) = text.get(end..) else {
        return (start, end);
    };
    let spaces = |tail: &str| {
        tail.chars()
            .take_while(|character| *character == ' ' || *character == '\t')
            .map(char::len_utf8)
            .sum::<usize>()
    };
    let gap = spaces(rest);
    if text
        .get(end + gap..)
        .is_some_and(|tail| tail.starts_with(','))
    {
        let after = text.get(end + gap + 1..).map_or(0, spaces);
        return (start, end + gap + 1 + after);
    }
    let Some(before) = text.get(..start) else {
        return (start, end);
    };
    let Some(comma) = before.rfind(',') else {
        return (start, end);
    };
    if before
        .get(comma + 1..)
        .is_some_and(|gap| gap.chars().all(char::is_whitespace))
    {
        return (comma, end);
    }
    (start, end)
}

fn word_at(text: &str, name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    let mut from = 0_usize;
    while let Some(found) = text.get(from..)?.find(name) {
        let start = from + found;
        let end = start + name.len();
        let before = text
            .get(..start)
            .and_then(|prefix| prefix.chars().next_back());
        let after = text.get(end..).and_then(|rest| rest.chars().next());
        let boundary = |character: Option<char>| {
            character.is_none_or(|character| {
                !character.is_alphanumeric() && character != '_' && character != '$'
            })
        };
        if boundary(before) && boundary(after) {
            return Some(start);
        }
        from = start + 1;
    }
    None
}

fn eat_terminator(source: &str, mut end: usize) -> usize {
    if source.as_bytes().get(end) == Some(&b';') {
        end += 1;
    }
    if source.as_bytes().get(end) == Some(&b'\r') {
        end += 1;
    }
    if source.as_bytes().get(end) == Some(&b'\n') {
        end += 1;
    }
    end
}

fn blank_line_start(source: &str, start: usize) -> usize {
    let line_start = source
        .get(..start)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |index| index + 1);
    if source
        .get(line_start..start)
        .is_some_and(|prefix| prefix.chars().all(char::is_whitespace))
    {
        line_start
    } else {
        start
    }
}

/// Every indexed file the script planner reads: ES modules and `CommonJS` alike, so a `require`
/// of the old file is at least seen.
pub(super) fn indexed_scripts(state: &RepositoryState) -> Vec<String> {
    let mut files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == weavatrix_rust::NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|path| is_script(path))
        .collect::<Vec<_>>();
    files.sort_unstable();
    files.dedup();
    files
}

/// Whether `path` is a JavaScript or TypeScript file of any module system.
pub(super) fn is_script(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{Style, comma_around, points_at};

    #[test]
    fn removing_the_first_binding_leaves_no_double_space() {
        let statement = "import { a, b } from './x.js';";
        let start = statement.find('a').expect("a");
        let (from, to) = comma_around(statement, start, start + 1);
        let mut out = statement[..from].to_owned();
        out.push_str(&statement[to..]);
        assert_eq!(out, "import { b } from './x.js';");
    }

    #[test]
    fn a_js_specifier_points_at_its_ts_file() {
        assert!(points_at("src/b.ts", "./a.js", "src/a.ts"));
        assert!(points_at("src/b.ts", "./a", "src/a.ts"));
        assert!(!points_at("src/b.ts", "./ab.js", "src/a.ts"));
    }

    #[test]
    fn statements_follow_the_file_style() {
        let style = Style {
            quote: '"',
            semicolon: false,
            extension: false,
        };
        assert_eq!(
            style.statement("import", "x", "x", "./a"),
            "import { x } from \"./a\""
        );
        assert_eq!(style.specifier("src/b.ts", "src/a.ts"), "./a");
        assert_eq!(
            style.statement("export", "x", "y", "./a"),
            "export { x as y } from \"./a\""
        );
    }
}
