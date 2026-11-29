//! Which files a path move can relocate on its own.
//!
//! `move_file` rewrites file paths: relative specifiers, URLs and links. That is the whole
//! module system of JavaScript and TypeScript and of path-addressed resources (stylesheets,
//! documents, data, assets). It is not how Rust, Python, Go, the JVM and .NET languages, or the
//! C family find a file: there a move changes `mod` declarations, dotted module names, package
//! declarations, namespaces or build files, and a plan that only renames the file reports
//! `COMPLETE` over a tree that no longer builds. Those languages are refused with the reason.

use blazingly_json::{Value, json};

/// The refusal for a source whose module system a path move cannot keep intact, or `None`.
pub(super) fn refusal(from: &str, to: &str) -> Option<Value> {
    let extension = from
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase())?;
    let (language, why) = match extension.as_str() {
        "rs" => (
            "Rust",
            "Rust finds a module through its parent's `mod` declaration (or a `#[path]` \
             attribute), not through a file path. The move needs that declaration moved, every \
             `use` path that names the module rewritten, and any child-module directory moved \
             with the file",
        ),
        "py" | "pyi" => (
            "Python",
            "Python imports name dotted modules (`from pkg.core import x`), so the move changes \
             the module path every importer writes and may need package `__init__.py` files",
        ),
        "go" => (
            "Go",
            "Go imports name packages by directory, so the move changes the file's package \
             clause and the import path of every importer",
        ),
        "java" | "kt" | "kts" | "scala" | "groovy" => (
            "JVM",
            "the file declares a package that has to match its directory, and every importer \
             names that package",
        ),
        "cs" | "fs" | "vb" => (
            ".NET",
            "the file declares a namespace its directory conventionally matches, and project \
             files may list it by path",
        ),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" | "m" | "mm" | "swift" => (
            "C family",
            "`#include` and `import` lines resolve through include paths, and build files \
             (CMake, Makefiles, Xcode or Swift package manifests) name the file",
        ),
        "rb" | "php" | "pl" | "pm" | "ex" | "exs" | "erl" | "hrl" | "hs" | "ml" | "mli"
        | "dart" | "lua" | "r" | "jl" | "clj" | "cljs" | "cljc" | "sol" | "zig" | "nim" | "elm" => {
            (
                "this language",
                "its sources reach each other through a module or load-path system that move_file \
             does not model",
            )
        }
        _ => return None,
    };
    Some(json!({
        "status": "NOT_SUPPORTED",
        "language": language,
        "reason": format!(
            "{from}: {why}. move_file rewrites file paths only (relative specifiers, URLs and \
             links), so it would rename the file and report nothing else to change. Nothing was \
             planned; move the file with the language's own tooling."
        ),
        "move": {"from": from, "to": to},
    }))
}

#[cfg(test)]
mod tests {
    use super::refusal;

    #[test]
    fn module_languages_are_refused_and_path_addressed_files_are_not() {
        for path in [
            "src/lexical.rs",
            "pkg/core.py",
            "cmd/main.go",
            "A.java",
            "x.cpp",
        ] {
            assert!(refusal(path, "elsewhere").is_some(), "{path}");
        }
        for path in [
            "src/a.ts",
            "src/a.mjs",
            "a.css",
            "README.md",
            "data.json",
            "Makefile",
        ] {
            assert!(refusal(path, "elsewhere").is_none(), "{path}");
        }
    }
}
