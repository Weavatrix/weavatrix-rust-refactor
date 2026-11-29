//! Whether a written path names the moved file, and what to write instead.
//!
//! A module specifier names a file in more ways than its exact path: without its extension
//! (`./core` for `core.ts`), with the `.js` a `NodeNext` TypeScript project writes for a `.ts`
//! file (`./core.js` for `core.ts`, `.mjs` for `.mts`, `.cjs` for `.cts`), and as the directory of
//! an `index` file (`./lib` for `lib/index.js`). Sass adds partials (`variables` for
//! `_variables.scss`). A URL, a document link and a reference directive name exactly one file,
//! and a bare URL (`asset.txt`) is relative where a bare specifier (`react`) is a package. A
//! `?query` or `#hash` suffix rides along untouched. The replacement keeps the form the author
//! chose.
//!
//! Every form but the exact one is a guess a resolver makes in order, so the moved file is named
//! only when nothing before it in that order exists on disk: `./Button` names `Button.jsx`, not
//! the `Button.css` beside it, and `./lib` names `lib.js` before `lib/index.js`. Where resolvers
//! disagree (`./core.js` with both `core.js` and `core.ts` present, `./config` with `config.js`
//! and `config.json`) the path is [`Naming::Ambiguous`]: it is reported, not rewritten.

use super::sites::Kind;
use crate::specifier::{between, resolve};

/// The extensions a JavaScript or TypeScript resolver appends to an extensionless specifier.
const MODULE_EXTENSIONS: [&str; 13] = [
    "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "d.ts", "d.mts", "d.cts", "json", "node",
];

/// The extensions of the `index` file a directory specifier names.
const INDEX_EXTENSIONS: [&str; 10] = [
    "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "d.ts", "json",
];

/// The index files of a Sass directory.
const SASS_INDEXES: [&str; 4] = ["_index.scss", "index.scss", "_index.sass", "index.sass"];

/// How a path names the moved file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    /// The exact path.
    Exact,
    /// The path without its extension.
    Stem,
    /// `.js` written for `.ts` (and `.jsx`/`.mjs`/`.cjs` for `.tsx`/`.mts`/`.cts`).
    ScriptAlias,
    /// The directory of an `index` file.
    Index,
    /// A Sass partial written without its leading `_`, and without its extension when `stem`.
    Partial { stem: bool },
}

/// How the file holding a path resolves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolver {
    /// Exactly the path written: a URL, a document link, a reference directive.
    Exact,
    /// A JavaScript or TypeScript module resolver: extensions tried in turn, `.js` written for
    /// `.ts`, and a directory's `index` file.
    Module,
    /// Sass: `name`, the partial `_name`, `.scss`/`.sass`/`.css`, and a directory's `_index`.
    Sass,
    /// Less: `.less` appended to a path without an extension.
    Less,
    /// CSS through `postcss-import`: `.css` appended to a path without an extension.
    Css,
}

impl Resolver {
    /// How a script resolves a path in a position of `kind`.
    pub(super) const fn of_kind(kind: Kind) -> Self {
        match kind {
            Kind::Url | Kind::Reference => Self::Exact,
            _ => Self::Module,
        }
    }

    /// How a stylesheet, document or component file resolves the paths it holds.
    pub(super) fn of_file(path: &str) -> Self {
        match extension_of(path).as_str() {
            "scss" | "sass" => Self::Sass,
            "less" => Self::Less,
            "css" => Self::Css,
            "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "rst" | "adoc" | "asciidoc" | "asc"
            | "html" | "htm" | "xhtml" => Self::Exact,
            _ => Self::Module,
        }
    }
}

/// What a written path names, as far as the files on disk tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Naming {
    /// The moved file, in this form.
    Yes(Hit),
    /// The moved file or one of these files, depending on the resolver and its configuration.
    Ambiguous(Vec<String>),
    /// Another file, or nothing.
    No,
}

/// A path written in a position that resolves against the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Relative {
    /// The path with an explicit `./` when it was written bare, ready for [`resolve`].
    pub(super) path: String,
    /// It was written without `./` (a bare relative URL or document link).
    pub(super) bare: bool,
}

/// Splits a `?query` or `#hash` suffix off a path. A path that starts with `#` is a
/// subpath import (`#internal`) or a reference to the file itself, not a suffix.
pub(super) fn split_suffix(value: &str) -> (&str, &str) {
    match value
        .char_indices()
        .find(|(index, character)| *index > 0 && (*character == '?' || *character == '#'))
    {
        Some((index, _)) => value.split_at(index),
        None => (value, ""),
    }
}

/// Whether a specifier is written relative to its file: `./x`, `../x`, `.` or `..`.
pub(super) fn is_dotted(path: &str) -> bool {
    path.starts_with("./") || path.starts_with("../") || path == "." || path == ".."
}

/// Whether a path names something below a directory, not just `.`, `./` or `../..`.
pub(super) fn has_name(path: &str) -> bool {
    path.split('/')
        .any(|segment| !matches!(segment, "" | "." | ".."))
}

/// The relative reading of `path` in a position of `kind`, or `None` when it names a package,
/// an absolute path, another scheme, or the file itself (`#main`, `?v=1`). `bare_relative`
/// makes a bare path file-relative, as it is in a URL or a document link.
pub(super) fn relative(path: &str, bare_relative: bool) -> Option<Relative> {
    if is_dotted(path) {
        return Some(Relative {
            path: path.to_owned(),
            bare: false,
        });
    }
    if !bare_relative || path.is_empty() || path.starts_with(['/', '#', '?']) || has_scheme(path) {
        return None;
    }
    Some(Relative {
        path: format!("./{path}"),
        bare: true,
    })
}

/// Whether a bare path is file-relative in a position of `kind`.
pub(super) const fn bare_is_relative(kind: Kind) -> bool {
    matches!(kind, Kind::Url | Kind::Reference)
}

pub(super) fn has_scheme(path: &str) -> bool {
    let Some((scheme, _)) = path.split_once(':') else {
        return false;
    };
    let mut characters = scheme.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters
            .all(|character| character.is_ascii_alphanumeric() || "+.-".contains(character))
}

/// Whether `path` names a directory: `.`, `..`, or anything ending in `/`.
pub(super) fn names_directory(path: &str) -> bool {
    path == "."
        || path == ".."
        || path.ends_with('/')
        || path.ends_with("/.")
        || path.ends_with("/..")
}

/// One file a resolver may find for a path, in the form that finds it, and its rank: a file of
/// a lower tier that exists is found first, files of one tier depend on the resolver.
struct Candidate {
    path: String,
    hit: Hit,
    tier: u8,
}

const fn candidate(path: String, hit: Hit, tier: u8) -> Candidate {
    Candidate { path, hit, tier }
}

/// How the relative `path`, written in `importer`, names `target`, with `exists` telling which
/// repository files are on disk.
pub(super) fn names(
    exists: &impl Fn(&str) -> bool,
    importer: &str,
    path: &str,
    target: &str,
    rules: Resolver,
) -> Naming {
    let Some(resolved) = resolve(importer, path) else {
        return Naming::No;
    };
    let home = parent(target);
    if home != parent(&resolved) && home != resolved {
        return Naming::No;
    }
    let list = candidates(&resolved, path, target, rules);
    let Some(mine) = list.iter().find(|found| found.path == target) else {
        return Naming::No;
    };
    let mut rivals = Vec::new();
    for other in list
        .iter()
        .filter(|other| other.path != target && other.tier <= mine.tier)
    {
        if !exists(&other.path) {
            continue;
        }
        if other.tier < mine.tier {
            return Naming::No;
        }
        if !rivals.contains(&other.path) {
            rivals.push(other.path.clone());
        }
    }
    if rivals.is_empty() {
        Naming::Yes(mine.hit)
    } else {
        Naming::Ambiguous(rivals)
    }
}

/// Whether a relative path, read as a module specifier, names something that exists: the path
/// itself, or a file a resolver finds for it. `exists` answers for files and directories.
pub(super) fn reaches(exists: &impl Fn(&str) -> bool, importer: &str, path: &str) -> bool {
    if !has_name(path) {
        return false;
    }
    let Some(resolved) = resolve(importer, path) else {
        return false;
    };
    exists(&resolved)
        || candidates(&resolved, path, "", Resolver::Module)
            .iter()
            .any(|found| exists(&found.path))
}

/// Whether nothing on disk answers `path` relative to `importer`: a stylesheet import that is
/// then found through a load path, if at all.
pub(super) fn resolves_nowhere(
    exists: &impl Fn(&str) -> bool,
    importer: &str,
    path: &str,
    rules: Resolver,
) -> bool {
    resolve(importer, path).is_none_or(|resolved| {
        !candidates(&resolved, path, "", rules)
            .iter()
            .any(|found| exists(&found.path))
    })
}

/// A Sass module's name as an import writes it: no directory, no leading `_`, no extension.
pub(super) fn sass_name(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.strip_prefix('_').unwrap_or(name);
    let (stem, extension) = split_extension(name);
    match extension {
        Some("scss" | "sass" | "css") | None if !stem.is_empty() => Some(stem),
        _ => None,
    }
}

fn candidates(resolved: &str, written: &str, target: &str, rules: Resolver) -> Vec<Candidate> {
    let directory = names_directory(written) || resolved.is_empty();
    let mut list = Vec::new();
    match rules {
        Resolver::Exact => {
            if !directory {
                list.push(candidate(resolved.to_owned(), Hit::Exact, 0));
            }
        }
        Resolver::Module => module_candidates(&mut list, resolved, directory, target),
        Resolver::Sass => sass_candidates(&mut list, resolved, directory),
        Resolver::Less | Resolver::Css => {
            if !directory {
                list.push(candidate(resolved.to_owned(), Hit::Exact, 0));
                if split_extension(resolved).1.is_none() {
                    let extension = if rules == Resolver::Less {
                        "less"
                    } else {
                        "css"
                    };
                    list.push(candidate(format!("{resolved}.{extension}"), Hit::Stem, 1));
                }
            }
        }
    }
    list
}

/// Node and bundler order: the file itself and TypeScript's `.ts` for `.js` first, then the
/// extensions a resolver appends, then a file of an extension only a configured resolver tries
/// (`.vue`, `.css`), then the directory's `index` file.
fn module_candidates(list: &mut Vec<Candidate>, resolved: &str, directory: bool, target: &str) {
    if !directory {
        list.push(candidate(resolved.to_owned(), Hit::Exact, 0));
        if let (stem, Some(written)) = split_extension(resolved) {
            for alias in typescript_aliases(written) {
                list.push(candidate(format!("{stem}.{alias}"), Hit::ScriptAlias, 0));
            }
        }
        for extension in MODULE_EXTENSIONS {
            list.push(candidate(format!("{resolved}.{extension}"), Hit::Stem, 1));
        }
        if let Some(extension) = target
            .strip_prefix(resolved)
            .and_then(|rest| rest.strip_prefix('.'))
            && !extension.is_empty()
            && !extension.contains(['.', '/'])
            && !MODULE_EXTENSIONS.contains(&extension)
        {
            list.push(candidate(target.to_owned(), Hit::Stem, 2));
        }
    }
    for extension in INDEX_EXTENSIONS {
        list.push(candidate(
            join(resolved, &format!("index.{extension}")),
            Hit::Index,
            3,
        ));
    }
}

/// Sass order: `name` and `_name` with `.scss` or `.sass` (more than one is an error), then
/// `.css`, then the directory's `_index`.
fn sass_candidates(list: &mut Vec<Candidate>, resolved: &str, directory: bool) {
    if !directory {
        let (home, name) = resolved.rsplit_once('/').unwrap_or(("", resolved));
        let partial = (!name.starts_with('_')).then(|| join(home, &format!("_{name}")));
        if matches!(split_extension(name).1, Some("scss" | "sass" | "css")) {
            list.push(candidate(resolved.to_owned(), Hit::Exact, 0));
            if let Some(partial) = partial {
                list.push(candidate(partial, Hit::Partial { stem: false }, 0));
            }
        } else {
            for (extension, tier) in [("scss", 0), ("sass", 0), ("css", 1)] {
                list.push(candidate(
                    format!("{resolved}.{extension}"),
                    Hit::Stem,
                    tier,
                ));
                if let Some(partial) = &partial {
                    list.push(candidate(
                        format!("{partial}.{extension}"),
                        Hit::Partial { stem: true },
                        tier,
                    ));
                }
            }
        }
    }
    for index in SASS_INDEXES {
        list.push(candidate(join(resolved, index), Hit::Index, 2));
    }
}

fn typescript_aliases(written: &str) -> &'static [&'static str] {
    match written {
        "js" => &["ts", "tsx", "d.ts"],
        "jsx" => &["tsx"],
        "mjs" => &["mts", "d.mts"],
        "cjs" => &["cts", "d.cts"],
        _ => &[],
    }
}

/// What `at` writes for the moved file, now at `to`, in the form `original` used.
pub(super) fn retarget(at: &str, original: &str, hit: Hit, to: &str, bare: bool) -> String {
    let written = match hit {
        Hit::Exact => between(at, to),
        Hit::ScriptAlias => {
            let extension = split_extension(original).1.unwrap_or("js");
            between(at, &script_named(to, extension))
        }
        Hit::Index if is_index(to) => directory(at, parent(to), original),
        // Written without an extension: an extensionless path, or a directory whose `index`
        // file now has another name.
        Hit::Stem | Hit::Index => strip_extension(&between(at, to)),
        Hit::Partial { stem } => {
            let full = between(at, to);
            without_underscore(&if stem { strip_extension(&full) } else { full })
        }
    };
    unbare(written, bare)
}

/// What a file now at `to` writes for `resolved`, which did not move, in the form `original`
/// used.
pub(super) fn rebase(to: &str, resolved: &str, original: &str, bare: bool) -> String {
    let written = if names_directory(original) {
        directory(to, resolved, original)
    } else {
        between(to, resolved)
    };
    unbare(written, bare)
}

/// The fixed part of a computed path: a template's text before its first `${`, or a
/// concatenated literal.
pub(super) fn fixed_prefix(value: &str) -> &str {
    value.split("${").next().unwrap_or(value)
}

/// Whether a computed path whose fixed part is `prefix`, written in `importer`, can reach
/// `moved`: the directory the prefix spells contains it.
pub(super) fn prefix_reaches(importer: &str, prefix: &str, moved: &str) -> bool {
    if !is_dotted(prefix) {
        return false;
    }
    let directory = match prefix.rfind('/') {
        Some(index) => prefix.get(..=index).unwrap_or(prefix).to_owned(),
        None => format!("{prefix}/"),
    };
    let Some(resolved) = resolve(importer, &format!("{directory}x")) else {
        return false;
    };
    let base = parent(&resolved);
    base.is_empty() || moved.starts_with(&format!("{base}/"))
}

fn unbare(written: String, bare: bool) -> String {
    if bare && let Some(rest) = written.strip_prefix("./") {
        return rest.to_owned();
    }
    written
}

/// The specifier `at` writes for the directory `target`, with or without the trailing `/`
/// `original` had.
fn directory(at: &str, target: &str, original: &str) -> String {
    let full = between(at, target);
    let mut written = full.trim_end_matches('/').to_owned();
    if written.is_empty() {
        written.push('.');
    }
    if original.ends_with('/') {
        written.push('/');
    }
    written
}

/// `path` with the `_` of its last segment dropped, as a Sass import writes a partial.
fn without_underscore(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((head, name)) => format!("{head}/{}", name.strip_prefix('_').unwrap_or(name)),
        None => path.strip_prefix('_').unwrap_or(path).to_owned(),
    }
}

/// `to` with the JavaScript extension a `NodeNext` import writes for it.
fn script_named(to: &str, written: &str) -> String {
    let (stem, extension) = split_extension(to);
    let alias = match extension {
        Some("tsx") if written == "jsx" => "jsx",
        Some("ts" | "tsx" | "d.ts") => "js",
        Some("mts" | "d.mts") => "mjs",
        Some("cts" | "d.cts") => "cjs",
        _ => return to.to_owned(),
    };
    format!("{stem}.{alias}")
}

/// Whether `path` is a file a directory specifier names: a script `index` or a Sass `_index`.
fn is_index(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    SASS_INDEXES.contains(&name)
        || name.split_once('.').is_some_and(|(stem, extension)| {
            stem == "index" && INDEX_EXTENSIONS.contains(&extension)
        })
}

pub(super) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn join(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        name.to_owned()
    } else {
        format!("{directory}/{name}")
    }
}

fn extension_of(path: &str) -> String {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// `(path without extension, extension)`, the extension read from the last segment only. A
/// declaration file's `d.ts` (`d.mts`, `d.cts`) is one extension: `./types` names `types.d.ts`.
fn split_extension(path: &str) -> (&str, Option<&str>) {
    let start = path.rfind('/').map_or(0, |index| index + 1);
    for compound in [".d.ts", ".d.mts", ".d.cts"] {
        if let Some(stem) = path.strip_suffix(compound)
            && stem.len() > start
        {
            return (stem, compound.get(1..));
        }
    }
    match path.get(start..).and_then(|name| name.rfind('.')) {
        Some(dot) if dot > 0 => (
            path.get(..start + dot).unwrap_or(path),
            path.get(start + dot + 1..),
        ),
        _ => (path, None),
    }
}

fn strip_extension(path: &str) -> String {
    split_extension(path).0.to_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        Hit, Naming, Resolver, fixed_prefix, names, prefix_reaches, reaches, rebase, relative,
        retarget, sass_name, split_suffix,
    };

    /// `names` over a tree holding exactly `files`.
    fn named(files: &[&str], importer: &str, path: &str, target: &str) -> Naming {
        names(
            &|candidate: &str| files.contains(&candidate),
            importer,
            path,
            target,
            Resolver::Module,
        )
    }

    #[test]
    fn a_suffix_rides_along() {
        assert_eq!(split_suffix("./t.mjs?v=2"), ("./t.mjs", "?v=2"));
        assert_eq!(split_suffix("./t.mjs#x"), ("./t.mjs", "#x"));
        assert_eq!(split_suffix("#internal"), ("#internal", ""));
    }

    #[test]
    fn every_form_of_naming_the_moved_file_is_a_hit() {
        let tree = ["s/t.mjs", "s/core.ts", "s/lib/index.js", "s/types.d.ts"];
        assert_eq!(
            named(&tree, "s/a.mjs", "./t.mjs", "s/t.mjs"),
            Naming::Yes(Hit::Exact)
        );
        assert_eq!(
            named(&tree, "s/a.ts", "./core", "s/core.ts"),
            Naming::Yes(Hit::Stem)
        );
        assert_eq!(
            named(&tree, "s/a.ts", "./core.js", "s/core.ts"),
            Naming::Yes(Hit::ScriptAlias)
        );
        assert_eq!(
            named(&tree, "s/a.js", "./lib", "s/lib/index.js"),
            Naming::Yes(Hit::Index)
        );
        assert_eq!(
            named(
                &["s/v1.2/core.js"],
                "s/a.js",
                "./v1.2/core",
                "s/v1.2/core.js"
            ),
            Naming::Yes(Hit::Stem)
        );
        assert_eq!(named(&tree, "s/a.js", "./cor", "s/core.js"), Naming::No);
        assert_eq!(
            named(&tree, "s/a.ts", "./types", "s/types.d.ts"),
            Naming::Yes(Hit::Stem)
        );
        assert_eq!(
            named(&tree, "s/a.ts", "./types.js", "s/types.d.ts"),
            Naming::Yes(Hit::ScriptAlias)
        );
    }

    #[test]
    fn a_file_found_first_wins_and_a_disagreement_is_ambiguous() {
        let tree = ["s/Button.jsx", "s/Button.css", "s/lib.js", "s/lib/index.js"];
        assert_eq!(
            named(&tree, "s/App.jsx", "./Button", "s/Button.css"),
            Naming::No,
            "the component answers './Button' before its stylesheet"
        );
        assert_eq!(
            named(&tree, "s/App.jsx", "./Button", "s/Button.jsx"),
            Naming::Yes(Hit::Stem)
        );
        assert_eq!(
            named(&tree, "s/main.cjs", "./lib", "s/lib/index.js"),
            Naming::No,
            "a file answers before a directory"
        );
        assert_eq!(
            named(&tree, "s/main.cjs", "./lib/", "s/lib/index.js"),
            Naming::Yes(Hit::Index)
        );
        assert_eq!(
            named(
                &["s/core.ts", "s/core.js"],
                "s/a.js",
                "./core.js",
                "s/core.ts"
            ),
            Naming::Ambiguous(vec!["s/core.js".to_owned()])
        );
        assert_eq!(
            named(&["s/c.js", "s/c.json"], "s/a.js", "./c", "s/c.json"),
            Naming::Ambiguous(vec!["s/c.js".to_owned()])
        );
        assert_eq!(
            named(&["s/Only.vue"], "s/a.js", "./Only", "s/Only.vue"),
            Naming::Yes(Hit::Stem)
        );
    }

    #[test]
    fn a_sass_partial_is_named_without_its_underscore() {
        let sass = |files: &[&str], path: &str, target: &str| {
            names(
                &|candidate: &str| files.contains(&candidate),
                "styles/main.scss",
                path,
                target,
                Resolver::Sass,
            )
        };
        let tree = ["styles/_variables.scss", "styles/theme/_index.scss"];
        assert_eq!(
            sass(&tree, "./variables", "styles/_variables.scss"),
            Naming::Yes(Hit::Partial { stem: true })
        );
        assert_eq!(
            sass(&tree, "./variables.scss", "styles/_variables.scss"),
            Naming::Yes(Hit::Partial { stem: false })
        );
        assert_eq!(
            sass(&tree, "./theme", "styles/theme/_index.scss"),
            Naming::Yes(Hit::Index)
        );
        assert_eq!(
            retarget(
                "styles/main.scss",
                "variables",
                Hit::Partial { stem: true },
                "styles/base/_variables.scss",
                true
            ),
            "base/variables"
        );
        assert_eq!(sass_name("styles/_variables.scss"), Some("variables"));
        assert_eq!(sass_name("abstracts/variables"), Some("variables"));
    }

    #[test]
    fn the_replacement_keeps_the_written_form() {
        assert_eq!(
            retarget(
                "s/a.ts",
                "./core.js",
                Hit::ScriptAlias,
                "s/lib/core.ts",
                false
            ),
            "./lib/core.js"
        );
        assert_eq!(
            retarget("s/a.ts", "./core", Hit::Stem, "s/lib/core.ts", false),
            "./lib/core"
        );
        assert_eq!(
            retarget("s/a.ts", "./types", Hit::Stem, "s/lib/types.d.ts", false),
            "./lib/types"
        );
        assert_eq!(
            retarget(
                "s/a.ts",
                "./types.js",
                Hit::ScriptAlias,
                "s/lib/types.d.ts",
                false
            ),
            "./lib/types.js"
        );
        assert_eq!(
            retarget("s/a.js", "./lib", Hit::Index, "s/core/index.js", false),
            "./core"
        );
        assert_eq!(
            retarget("s/a.js", "./lib/", Hit::Index, "s/core/index.js", false),
            "./core/"
        );
        assert_eq!(
            retarget("s/a.js", "x.txt", Hit::Exact, "s/lib/x.txt", true),
            "lib/x.txt"
        );
        assert_eq!(
            rebase("s/lib/t.mjs", "s/asset.txt", "./asset.txt", false),
            "../asset.txt"
        );
        assert_eq!(rebase("s/lib/t.mjs", "s", ".", false), "..");
        assert_eq!(rebase("s/lib/t.mjs", "s/lib", "./", false), "./");
    }

    #[test]
    fn a_bare_path_is_relative_only_where_asked() {
        assert_eq!(relative("react", false), None);
        assert_eq!(
            relative("asset.txt", true).map(|found| found.path),
            Some("./asset.txt".to_owned())
        );
        assert_eq!(relative("https://x/y", true), None);
        assert_eq!(relative("/abs", true), None);
        assert_eq!(relative("#main", true), None, "the file itself");
        assert_eq!(relative("?v=1", true), None, "the file itself");
    }

    #[test]
    fn a_path_reaches_a_file_a_resolver_would_find() {
        let tree = ["s/dep.ts", "s/assets"];
        let exists = |candidate: &str| tree.contains(&candidate);
        assert!(reaches(&exists, "s/a.ts", "./dep"));
        assert!(reaches(&exists, "s/a.ts", "./assets"));
        assert!(!reaches(&exists, "s/a.ts", "./"));
        assert!(!reaches(&exists, "s/a.ts", "."));
        assert!(!reaches(&exists, "s/a.ts", "./missing"));
    }

    #[test]
    fn a_computed_path_reaches_files_under_its_fixed_directory() {
        assert!(prefix_reaches(
            "s/a.js",
            fixed_prefix("./locales/${x}.js"),
            "s/locales/en.js"
        ));
        assert!(!prefix_reaches(
            "s/a.js",
            fixed_prefix("./locales/${x}.js"),
            "s/other/en.js"
        ));
        assert!(prefix_reaches(
            "s/a.js",
            fixed_prefix("./${x}"),
            "s/deep/x.js"
        ));
        assert!(!prefix_reaches("s/a.js", "react-", "s/react-x.js"));
    }
}
