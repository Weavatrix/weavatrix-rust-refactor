//! What a whole-file delete takes away that no graph edge records: a Cargo target, and the
//! child module files only this file declares.
//!
//! Cargo builds `src/lib.rs`, `src/main.rs`, every `src/bin/*.rs` and `src/bin/*/main.rs`,
//! `build.rs`, and every path its manifest names, as a crate root: no `mod` line and no edge
//! points at them, so the module-name net finds nothing, yet deleting one removes a target, and
//! a manifest left with no library or binary does not build at all. The package is the one whose
//! `Cargo.toml` is nearest above the file.
//!
//! A Rust file that declares `mod name;` is the only thing that compiles that child's file;
//! deleting it leaves the child's file on disk, compiled by nothing.

use crate::lexical::code_only;
use weavatrix_rust::RepositoryState;

/// Why Cargo builds `path` as a crate root, or `None` when it does not.
pub(super) fn crate_root(state: &RepositoryState, path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    if !rust(&normalized) {
        return None;
    }
    let parts = normalized.split('/').collect::<Vec<_>>();
    for depth in (0..parts.len()).rev() {
        let package = parts[..depth].join("/");
        let manifest = if package.is_empty() {
            "Cargo.toml".to_owned()
        } else {
            format!("{package}/Cargo.toml")
        };
        let Some(text) = crate::evidence::read_source(state.root(), &manifest) else {
            continue;
        };
        let inside = parts[depth..].join("/");
        let conventional =
            matches!(inside.as_str(), "src/lib.rs" | "src/main.rs" | "build.rs") || binary(&inside);
        let named = [
            format!("\"{inside}\""),
            format!("\"./{inside}\""),
            format!("'{inside}'"),
        ]
        .iter()
        .any(|quoted| text.contains(quoted.as_str()));
        return (conventional || named)
            .then(|| format!("{normalized} is a crate root Cargo builds for {manifest}"));
    }
    None
}

fn rust(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
}

/// `src/bin/name.rs` or `src/bin/name/main.rs`.
fn binary(inside: &str) -> bool {
    let Some(rest) = inside.strip_prefix("src/bin/") else {
        return false;
    };
    match rest.split_once('/') {
        None => true,
        Some((_, file)) => file == "main.rs",
    }
}

/// The out-of-line child modules a Rust file declares: `mod name;`, outside comments and strings.
pub(super) fn out_of_line_modules(path: &str, text: &str) -> Vec<String> {
    if !rust(path) {
        return Vec::new();
    }
    let code = code_only(path, text);
    let part = |character: char| character.is_alphanumeric() || character == '_';
    let mut found = Vec::new();
    for (at, _) in code.match_indices("mod") {
        if code[..at].chars().next_back().is_some_and(part) {
            continue;
        }
        let rest = &code[at + "mod".len()..];
        let named = rest.trim_start();
        if named.len() == rest.len() {
            continue;
        }
        let named = named.strip_prefix("r#").unwrap_or(named);
        let length = named
            .find(|character: char| !part(character))
            .unwrap_or(named.len());
        if length > 0 && named[length..].trim_start().starts_with(';') {
            found.push(named[..length].to_owned());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{binary, out_of_line_modules};

    #[test]
    fn binaries_are_read_where_cargo_finds_them() {
        assert!(binary("src/bin/tool.rs"));
        assert!(binary("src/bin/tool/main.rs"));
        assert!(!binary("src/bin/tool/helper.rs"));
        assert!(!binary("src/main.rs"));
    }

    #[test]
    fn only_out_of_line_modules_in_code_are_children() {
        let text = "pub mod a;\nmod b {\n}\n// mod c;\nmod r#d ;\nfn model() {}\n";
        assert_eq!(out_of_line_modules("src/x.rs", text), vec!["a", "d"]);
        assert!(out_of_line_modules("src/x.js", "mod a;").is_empty());
    }
}
