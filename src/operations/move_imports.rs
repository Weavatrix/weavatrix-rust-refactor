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
        let typescript = std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "ts" | "tsx" | "mts" | "cts"));
        let extension = imports
            .iter()
            .find(|import| is_relative(&import.specifier))
            .map_or(!typescript, |import| written_extension(&import.specifier));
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
}

pub(super) struct Origin<'a> {
    pub(super) from: &'a str,
    pub(super) to_file: &'a str,
    pub(super) name: &'a str,
}

/// Retargets every import of the symbol from its old file, in every indexed script file.
pub(super) fn retargets(state: &RepositoryState, origin: &Origin<'_>) -> Retargets {
    let mut found = Retargets::default();
    for file in indexed_scripts(state) {
        if file == origin.from {
            continue;
        }
        let Some(text) = crate::evidence::read_source(state.root(), &file) else {
            continue;
        };
        let Some(facts) = weavatrix_parse::extract_path(&file, &text) else {
            continue;
        };
        let style = Style::of(&file, &text, &facts.imports);
        let mut changed = false;
        for import in &facts.imports {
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
        let updated = retarget_relative(file, &import.specifier, origin.to_file);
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
        let keyword = if import.reexport { "export" } else { "import" };
        let specifier = retarget_relative(file, &import.specifier, origin.to_file);
        let fresh = style.statement(keyword, &binding.imported, &binding.local, &specifier);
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

fn retarget_relative(importer: &str, specifier: &str, to_file: &str) -> String {
    let updated = between(importer, to_file);
    if written_extension(specifier) {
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
    let Some((start, end)) = binding_at(statement, imported, local) else {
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
