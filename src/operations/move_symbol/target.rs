//! Which destinations a move may name, and which languages it plans.
//!
//! `to_file` comes from an agent. A path that leaves the repository (`../host/src/main.rs`, an
//! absolute path, a drive letter) is refused before anything is read, so a plan can never hash,
//! read or write outside the repository it was asked about.

/// The language families a move is planned for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Family {
    Rust,
    /// ES-module JavaScript and TypeScript.
    Script,
}

/// The family `path` belongs to by extension, or `None` when moves are not planned for it.
///
/// `CommonJS` (`.cjs`, `.cts`) is left out: its `require` and `module.exports` are not imports a
/// move can retarget.
pub(super) fn family(path: &str) -> Option<Family> {
    let extension = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    match extension.as_str() {
        "rs" => Some(Family::Rust),
        "js" | "mjs" | "jsx" | "ts" | "tsx" | "mts" => Some(Family::Script),
        _ => None,
    }
}

/// `to_file` as a repository-relative path with forward slashes, or why it is not one.
pub(super) fn normalize(to_file: &str) -> Result<String, String> {
    let replaced = to_file.trim().replace('\\', "/");
    if replaced.is_empty() {
        return Err("to_file is empty".to_owned());
    }
    if replaced.starts_with('/') || replaced.contains(':') {
        return Err(format!(
            "to_file {to_file} is absolute; pass a path relative to the repository root"
        ));
    }
    let mut parts = Vec::new();
    for part in replaced.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("to_file {to_file} leaves the repository")),
            other => parts.push(other),
        }
    }
    if parts.is_empty() || replaced.ends_with('/') {
        return Err(format!("to_file {to_file} does not name a file"));
    }
    if matches!(parts.first(), Some(&(".git" | ".weavatrix"))) {
        return Err(format!(
            "to_file {to_file} is inside repository state, not source"
        ));
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::{Family, family, normalize};

    #[test]
    fn paths_that_leave_the_repository_are_refused() {
        for outside in [
            "../host/src/main.rs",
            "src/../../x.rs",
            "/tmp/x.rs",
            "C:/x.rs",
            "C:\\x.rs",
            "",
            "src/",
            ".git/config.rs",
        ] {
            assert!(normalize(outside).is_err(), "{outside}");
        }
        assert_eq!(normalize("./src\\a.rs"), Ok("src/a.rs".to_owned()));
    }

    #[test]
    fn rust_and_es_modules_are_planned_and_others_are_not() {
        assert_eq!(family("src/a.rs"), Some(Family::Rust));
        assert_eq!(family("src/a.mjs"), Some(Family::Script));
        assert_eq!(family("src/a.tsx"), Some(Family::Script));
        assert_eq!(family("pkg/a.py"), None);
        assert_eq!(family("src/a.cjs"), None);
    }
}
