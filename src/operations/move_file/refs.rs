//! Whether a written path names the moved file, and what to write instead.
//!
//! A module specifier names a file in more ways than its exact path: without its extension
//! (`./core` for `core.ts`), with the `.js` a `NodeNext` TypeScript project writes for a `.ts`
//! file (`./core.js` for `core.ts`, `.mjs` for `.mts`, `.cjs` for `.cts`), and as the directory of
//! an `index` file (`./lib` for `lib/index.js`). A URL names exactly one file, and a bare URL
//! (`asset.txt`) is relative where a bare specifier (`react`) is a package. A `?query` or
//! `#hash` suffix rides along untouched. The replacement keeps the form the author chose.

use super::sites::Kind;
use crate::specifier::{between, resolve};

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
/// subpath import (`#internal`), not a suffix.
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

/// The relative reading of `path` in a position of `kind`, or `None` when it names a package,
/// an absolute path or another scheme. `bare_relative` makes a bare path file-relative, as it is
/// in a URL or a document link.
pub(super) fn relative(path: &str, bare_relative: bool) -> Option<Relative> {
    if is_dotted(path) {
        return Some(Relative {
            path: path.to_owned(),
            bare: false,
        });
    }
    if !bare_relative || path.is_empty() || path.starts_with('/') || has_scheme(path) {
        return None;
    }
    Some(Relative {
        path: format!("./{path}"),
        bare: true,
    })
}

/// Whether a bare path is file-relative in a position of `kind`.
pub(super) const fn bare_is_relative(kind: Kind) -> bool {
    matches!(kind, Kind::Url)
}

fn has_scheme(path: &str) -> bool {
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

/// How the relative `path`, written in `importer`, names `moved`, if it does.
pub(super) fn hit(importer: &str, path: &str, moved: &str, module: bool) -> Option<Hit> {
    let resolved = resolve(importer, path)?;
    if names_directory(path) {
        return (module && is_index(moved) && resolved == parent(moved)).then_some(Hit::Index);
    }
    if resolved == moved {
        return Some(Hit::Exact);
    }
    if !module {
        return None;
    }
    let (stem, extension) = split_extension(moved);
    if extension.is_some() && resolved == stem {
        return Some(Hit::Stem);
    }
    if let (Some(actual), (written_stem, Some(written))) = (extension, split_extension(&resolved))
        && written_stem == stem
        && script_alias(written, actual)
    {
        return Some(Hit::ScriptAlias);
    }
    (is_index(moved) && resolved == parent(moved)).then_some(Hit::Index)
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

fn script_alias(written: &str, actual: &str) -> bool {
    matches!(
        (written, actual),
        ("js", "ts" | "tsx" | "d.ts")
            | ("jsx", "tsx")
            | ("mjs", "mts" | "d.mts")
            | ("cjs", "cts" | "d.cts")
    )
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

fn is_index(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split_once('.').is_some_and(|(stem, extension)| {
        stem == "index"
            && matches!(
                extension,
                "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" | "d.ts"
            )
    })
}

pub(super) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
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
    use super::{Hit, fixed_prefix, hit, prefix_reaches, rebase, relative, retarget, split_suffix};

    #[test]
    fn a_suffix_rides_along() {
        assert_eq!(split_suffix("./t.mjs?v=2"), ("./t.mjs", "?v=2"));
        assert_eq!(split_suffix("./t.mjs#x"), ("./t.mjs", "#x"));
        assert_eq!(split_suffix("#internal"), ("#internal", ""));
    }

    #[test]
    fn every_form_of_naming_the_moved_file_is_a_hit() {
        assert_eq!(hit("s/a.mjs", "./t.mjs", "s/t.mjs", true), Some(Hit::Exact));
        assert_eq!(hit("s/a.ts", "./core", "s/core.ts", true), Some(Hit::Stem));
        assert_eq!(
            hit("s/a.ts", "./core.js", "s/core.ts", true),
            Some(Hit::ScriptAlias)
        );
        assert_eq!(
            hit("s/a.js", "./lib", "s/lib/index.js", true),
            Some(Hit::Index)
        );
        assert_eq!(hit("s/a.js", "./core", "s/core.ts", false), None);
        assert_eq!(
            hit("s/a.js", "./v1.2/core", "s/v1.2/core.js", true),
            Some(Hit::Stem)
        );
        assert_eq!(hit("s/a.js", "./cor", "s/core.js", true), None);
        assert_eq!(
            hit("s/a.ts", "./types", "s/types.d.ts", true),
            Some(Hit::Stem)
        );
        assert_eq!(
            hit("s/a.ts", "./types.js", "s/types.d.ts", true),
            Some(Hit::ScriptAlias)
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
