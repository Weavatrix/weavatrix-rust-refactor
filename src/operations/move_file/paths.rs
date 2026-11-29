//! Where a move goes, settled before anything is planned.
//!
//! The applier validates every path again, but only after an agent has reviewed a plan that
//! could never apply. A destination that already exists, leaves the repository, names a
//! directory, passes through a file or a symbolic link, or differs from the source only in case
//! is answered here, with a status that says what to do, before a single specifier is read.
//!
//! Separators are normalized (`\` becomes `/`), `.` segments dropped and `..` folded, so
//! `scripts\fx\a.mjs` and `scripts/./fx/a.mjs` both name `scripts/fx/a.mjs`. A destination that
//! is an existing directory, or is written with a trailing `/`, receives the file under its own
//! name, as `mv` and `git mv` do; the answer's `move.to` and `warnings` say so.

use blazingly_json::{Value, json};
use std::path::Path;
use weavatrix_refactor_plan::{portable_path_key, validate_plan_path};

/// The byte limit the applier puts on one plan path.
const MAX_PATH_BYTES: usize = 4_096;

/// The two ends of a move, normalized.
pub(super) struct Ends {
    pub(super) from: String,
    pub(super) to: String,
    /// How `to` was read, when that was not literally as written.
    pub(super) notes: Vec<String>,
}

/// Normalizes both paths and resolves a directory destination to a file inside it.
///
/// On a case-insensitive file system `Scripts/FX2/T.mjs` opens `scripts/fx2/t.mjs`, but every
/// importer, graph key and text search spells the path as it is on disk. So `from`, and the
/// directories of `to` that already exist, take the case they have on disk; the file name of
/// `to` keeps the case it was given, so a case-only rename is still seen as one.
pub(super) fn settle(root: &Path, from: &str, to: &str) -> Result<Ends, Value> {
    let (from_path, from_directory) =
        normalize(from).map_err(|reason| invalid("from", from, &reason))?;
    if from_directory || root.join(&from_path).is_dir() {
        return Err(invalid(
            "from",
            from,
            "names a directory; move_file moves one file",
        ));
    }
    let mut notes = Vec::new();
    let from_path = on_disk(root, &from_path, usize::MAX);
    let (mut to_path, to_directory) = normalize(to).map_err(|reason| invalid("to", to, &reason))?;
    if to_directory || to_path.is_empty() || root.join(&to_path).is_dir() {
        let name = file_name(&from_path);
        to_path = if to_path.is_empty() {
            name.to_owned()
        } else {
            format!("{to_path}/{name}")
        };
        notes.push(format!(
            "`to` names a directory, so the file keeps its name inside it: {to_path}"
        ));
    }
    let directories = to_path.matches('/').count();
    let to_path = on_disk(root, &to_path, directories);
    for (argument, given, settled) in [("from", from, &from_path), ("to", to, &to_path)] {
        if given.replace('\\', "/").trim_start_matches("./") != settled.as_str()
            && portable_path_key(&given.replace('\\', "/")) == portable_path_key(settled)
        {
            notes.push(format!(
                "`{argument}` was read as {settled}, the case its existing parts have on disk"
            ));
        }
    }
    Ok(Ends {
        from: from_path,
        to: to_path,
        notes,
    })
}

/// `path` with its first `segments` segments in the case they have on disk, where the file
/// system answers them case-insensitively. A segment that is listed as written, does not exist,
/// or matches two entries up to case stays as written.
fn on_disk(root: &Path, path: &str, segments: usize) -> String {
    let parts = path.split('/').collect::<Vec<_>>();
    let mut settled = Vec::with_capacity(parts.len());
    let mut directory = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        if index >= segments {
            settled.push((*part).to_owned());
            continue;
        }
        let name = actual_name(&directory, part).unwrap_or_else(|| (*part).to_owned());
        directory.push(&name);
        settled.push(name);
    }
    settled.join("/")
}

/// The name `directory` holds for `name`: `name` itself when it is listed so, else the one entry
/// equal to it up to case, provided the file system finds it under `name`.
fn actual_name(directory: &Path, name: &str) -> Option<String> {
    if !directory.join(name).exists() {
        return None;
    }
    let wanted = portable_path_key(name);
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).ok()?.flatten() {
        let listed = entry.file_name().to_string_lossy().into_owned();
        if listed == name {
            return None;
        }
        if portable_path_key(&listed) == wanted {
            found.push(listed);
        }
    }
    if found.len() == 1 { found.pop() } else { None }
}

/// Characters Windows does not allow in a file name; the applier cannot create one there.
fn windows_invalid(path: &str) -> Option<char> {
    path.chars().find(|character| {
        matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*') || character.is_control()
    })
}

/// Refuses a move the applier would refuse, or one that cannot be a single rename.
pub(super) fn check(root: &Path, from: &str, to: &str) -> Result<(), Value> {
    if let Some(character) = windows_invalid(to) {
        return Err(invalid(
            "to",
            to,
            &format!(
                "holds {character:?}, which a Windows file name cannot, so the move could not be \
                 applied there"
            ),
        ));
    }
    for (argument, path) in [("from", from), ("to", to)] {
        if let Err(error) = validate_plan_path(path, MAX_PATH_BYTES) {
            return Err(invalid(
                argument,
                path,
                &format!("cannot be written by the edit-plan applier: {error}"),
            ));
        }
    }
    if portable_path_key(from) == portable_path_key(to) {
        return Err(case_only(root, from, to));
    }
    let target = root.join(to);
    if target.exists() || target.is_symlink() {
        return Err(conflict(
            from,
            to,
            &format!(
                "{to} already exists; move_file never overwrites. Choose a new path, or move or \
                 delete the existing file first."
            ),
        ));
    }
    if let Some(existing) = case_variant(root, to) {
        return Err(conflict(
            from,
            to,
            &format!(
                "{existing} already exists and differs from {to} only in case; the two would be \
                 one file on a case-insensitive file system"
            ),
        ));
    }
    ancestors(root, from, to)
}

/// `raw` as a repository-relative path, and whether it was written as a directory.
fn normalize(raw: &str) -> Result<(String, bool), String> {
    if raw.is_empty() {
        return Err("is empty".to_owned());
    }
    let slashed = raw.replace('\\', "/");
    let bytes = slashed.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if slashed.starts_with('/') || drive {
        return Err("is absolute; pass a path relative to the repository root".to_owned());
    }
    let mut segments = Vec::new();
    for part in slashed.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err("climbs out of the repository".to_owned());
                }
            }
            other => segments.push(other),
        }
    }
    let directory = slashed.ends_with('/')
        || segments.is_empty()
        || matches!(slashed.rsplit('/').next(), Some("." | ".."));
    Ok((segments.join("/"), directory))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// An existing entry beside `to` whose name is `to`'s up to case, other than `to` itself.
fn case_variant(root: &Path, to: &str) -> Option<String> {
    let (parent, name) = to.rsplit_once('/').unwrap_or(("", to));
    let wanted = portable_path_key(name);
    let entries = std::fs::read_dir(root.join(parent)).ok()?;
    entries.flatten().find_map(|entry| {
        let found = entry.file_name().to_string_lossy().into_owned();
        (found != name && portable_path_key(&found) == wanted).then(|| {
            if parent.is_empty() {
                found
            } else {
                format!("{parent}/{found}")
            }
        })
    })
}

/// Refuses a destination whose existing parent is a file or a symbolic link.
fn ancestors(root: &Path, from: &str, to: &str) -> Result<(), Value> {
    let mut prefix = String::new();
    let segments = to.split('/').collect::<Vec<_>>();
    for segment in segments.iter().take(segments.len().saturating_sub(1)) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(segment);
        let Ok(metadata) = std::fs::symlink_metadata(root.join(&prefix)) else {
            return Ok(());
        };
        if metadata.file_type().is_symlink() {
            return Err(json!({
                "status": "BLOCKED",
                "reason": format!(
                    "{prefix} is a symbolic link; the applier never writes through one, so a move \
                     to {to} cannot be applied"
                ),
                "move": {"from": from, "to": to},
            }));
        }
        if !metadata.is_dir() {
            return Err(conflict(
                from,
                to,
                &format!("{prefix} is a file, so it cannot hold {to}"),
            ));
        }
    }
    Ok(())
}

/// The refusal for a rename the plan validator treats as one path: a case-only rename, or one
/// that differs only by trailing dots or spaces. Two moves through a staging name do it.
fn case_only(root: &Path, from: &str, to: &str) -> Value {
    let staging = staging_name(root, to);
    json!({
        "status": "NOT_SUPPORTED",
        "reason": format!(
            "{from} and {to} differ only in case, so the edit-plan validator treats them as one \
             path (they are one file on Windows and macOS) and a single plan cannot rename one \
             onto the other. Move it in two steps, each previewed and applied on its own: \
             {from} -> {staging}, then {staging} -> {to}."
        ),
        "move": {"from": from, "to": to},
        "steps": [
            {"from": from, "to": staging},
            {"from": staging, "to": to},
        ],
    })
}

/// A free name beside `to` that keeps its extension, for the first of two moves.
fn staging_name(root: &Path, to: &str) -> String {
    let (parent, name) = to
        .rsplit_once('/')
        .map_or(("", to), |(dir, name)| (dir, name));
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    let join = |candidate: String| {
        if parent.is_empty() {
            candidate
        } else {
            format!("{parent}/{candidate}")
        }
    };
    let mut candidate = join(format!("{stem}.moving{extension}"));
    for attempt in 2..100 {
        if !root.join(&candidate).exists() {
            break;
        }
        candidate = join(format!("{stem}.moving{attempt}{extension}"));
    }
    candidate
}

fn invalid(argument: &str, path: &str, reason: &str) -> Value {
    json!({
        "status": "INVALID_ARGS",
        "operation": "move_file",
        "invalid": [argument],
        "reason": format!("`{argument}` ({path}) {reason}. Nothing was planned."),
    })
}

fn conflict(from: &str, to: &str, reason: &str) -> Value {
    json!({
        "status": "CONFLICT",
        "reason": reason,
        "move": {"from": from, "to": to},
    })
}

#[cfg(test)]
mod tests {
    use super::{normalize, windows_invalid};

    #[test]
    fn characters_windows_refuses_are_found() {
        for path in [
            "a<b.mjs", "a>b.mjs", "a?.mjs", "a*.mjs", "a|b.mjs", "a\"b.mjs", "a\tb",
        ] {
            assert!(windows_invalid(path).is_some(), "{path}");
        }
        assert_eq!(windows_invalid("scripts/fx/a-b_c.d.mjs"), None);
    }

    #[test]
    fn separators_dots_and_climbs_are_folded() {
        assert_eq!(
            normalize("scripts\\fx2\\t.mjs"),
            Ok(("scripts/fx2/t.mjs".to_owned(), false))
        );
        assert_eq!(
            normalize("./src/../lib/a.js"),
            Ok(("lib/a.js".to_owned(), false))
        );
        assert_eq!(normalize("lib/"), Ok(("lib".to_owned(), true)));
        assert_eq!(normalize("."), Ok((String::new(), true)));
        assert!(normalize("../a.js").is_err());
        assert!(normalize("/a.js").is_err());
        assert!(normalize("C:\\a.js").is_err());
        assert!(normalize("").is_err());
    }
}
