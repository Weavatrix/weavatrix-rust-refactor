//! The checks a path-only plan gets when its destination directory does not exist yet.
//!
//! `weavatrix-worktree` 0.2.1 opens every destination's parent while it validates, so a dry run
//! of a rename or create into a directory that apply would make fails on that directory before
//! it reads a single source hash. The preview then had nothing to say about the rest of the plan
//! — a stale source, a missing one, a delete with the wrong hash — and apply failed on what the
//! preview had passed. This module makes those checks itself, from the same facts the worktree
//! reads: every rename source and delete target exists as a regular file with the planned
//! sha256, every destination is new, and every destination's parent chain stays inside the
//! repository through real directories.

use std::collections::BTreeMap;
use std::path::Path;

use blazingly_json::{Value, json};
use weavatrix_refactor_plan::{EditPlan, portable_path_key};

/// Runs the checks. `stale` is the status for a file whose hash no longer matches: the
/// preview's `PREVIEW_BLOCKED` or apply's `STALE`.
///
/// # Errors
///
/// The refusal naming the entry, its path and what is wrong with it.
pub(super) fn check(root: &Path, plan: &EditPlan, stale: &str) -> Result<(), Value> {
    let mut destinations = BTreeMap::new();
    // A path the plan moves or deletes may be another operation's destination; whether that
    // chain is allowed is the worktree's call, not an "already exists".
    for (key, path_key) in [("renames", "from"), ("deletes", "path")] {
        for entry in entries(plan, key) {
            if let Some(path) = entry.get(path_key).and_then(Value::as_str) {
                destinations.insert(vacated(path), String::new());
            }
        }
    }
    for (index, rename) in entries(plan, "renames").iter().enumerate() {
        let entry = format!("renames[{index}]");
        let from = field(rename, "from", &entry)?;
        let to = field(rename, "to", &entry)?;
        let hash = field(rename, "sha256", &entry)?;
        existing_file(root, from, hash, &entry, stale)?;
        new_destination(root, to, &entry, &mut destinations)?;
    }
    for (index, delete) in entries(plan, "deletes").iter().enumerate() {
        let entry = format!("deletes[{index}]");
        let path = field(delete, "path", &entry)?;
        let hash = field(delete, "sha256", &entry)?;
        existing_file(root, path, hash, &entry, stale)?;
    }
    for (index, create) in entries(plan, "creates").iter().enumerate() {
        let entry = format!("creates[{index}]");
        let path = field(create, "path", &entry)?;
        new_destination(root, path, &entry, &mut destinations)?;
    }
    Ok(())
}

/// Repository-relative directories apply will create for the plan's destinations, shallowest
/// first.
pub(super) fn planned_directories(root: &Path, plan: &EditPlan) -> Vec<String> {
    let mut found = ["renames", "creates"]
        .iter()
        .flat_map(|key| entries(plan, key))
        .filter_map(|entry| {
            entry
                .get("to")
                .or_else(|| entry.get("path"))
                .and_then(Value::as_str)
        })
        .flat_map(|path| missing_ancestors(root, path))
        .collect::<Vec<_>>();
    found.sort();
    found.dedup();
    found
}

fn entries<'plan>(plan: &'plan EditPlan, key: &str) -> &'plan [Value] {
    plan.extensions
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn field<'entry>(entry: &'entry Value, key: &str, name: &str) -> Result<&'entry str, Value> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            json!({
                "status": "INVALID_PLAN",
                "reason": format!("{name} is missing {key}, or it is not a non-empty string"),
            })
        })
}

fn invalid(reason: String) -> Value {
    let mut refusal = json!({"status": "INVALID_PLAN"});
    refusal["reason"] = Value::from(reason);
    refusal
}

/// A relative path with no `..`, root or prefix component.
fn confined(path: &str, entry: &str) -> Result<(), Value> {
    let relative = Path::new(path);
    let escapes = relative.is_absolute()
        || relative.components().any(|component| {
            !matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        });
    if escapes {
        return Err(invalid(format!(
            "{entry}: {path} is not a repository-relative path that stays inside the repository"
        )));
    }
    Ok(())
}

fn existing_file(
    root: &Path,
    path: &str,
    hash: &str,
    entry: &str,
    stale: &str,
) -> Result<(), Value> {
    confined(path, entry)?;
    let target = root.join(path);
    let metadata = std::fs::symlink_metadata(&target)
        .map_err(|_| invalid(format!("{entry}: {path} does not exist")))?;
    if !metadata.is_file() {
        return Err(invalid(format!(
            "{entry}: {path} is not a regular file (a directory or a symbolic link)"
        )));
    }
    let bytes = std::fs::read(&target)
        .map_err(|error| invalid(format!("{entry}: {path} could not be read: {error}")))?;
    let found = weavatrix_worktree::Sha256Hash::compute(&bytes).to_string();
    if found != hash {
        return Err(json!({
            "status": stale,
            "reason": format!(
                "{entry}: {path} is not the file the plan was made against (sha256 {found}, the \
                 plan expects {hash}), so nothing can be applied. Re-run the producing tool for \
                 a fresh plan."
            ),
            "file": path,
        }));
    }
    Ok(())
}

/// A destination that does not exist, is not named twice, and whose existing ancestors are
/// real directories inside the repository.
fn new_destination(
    root: &Path,
    path: &str,
    entry: &str,
    seen: &mut BTreeMap<String, String>,
) -> Result<(), Value> {
    confined(path, entry)?;
    if let Some(first) = seen.insert(portable_path_key(path), entry.to_owned()) {
        return Err(invalid(format!(
            "{entry}: {path} is also the destination of {first}; two operations cannot write \
             one path"
        )));
    }
    let mut cursor = root.to_path_buf();
    let components = Path::new(path).components().collect::<Vec<_>>();
    let parents = components.len().saturating_sub(1);
    for component in &components[..parents] {
        cursor.push(component);
        let Ok(metadata) = std::fs::symlink_metadata(&cursor) else {
            break;
        };
        let shown = display(root, &cursor);
        if metadata.file_type().is_symlink() {
            return Err(invalid(format!(
                "{entry}: {shown} is a symbolic link, so {path} would be written outside the \
                 directory it names"
            )));
        }
        if !metadata.is_dir() {
            return Err(invalid(format!(
                "{entry}: {shown} is a file, so {path} cannot be created under it"
            )));
        }
    }
    let target = root.join(path);
    let moved_away = seen.contains_key(&vacated(path));
    if (target.exists() || target.is_symlink()) && !moved_away {
        return Err(invalid(format!(
            "{entry}: {path} already exists; a rename or create never overwrites"
        )));
    }
    Ok(())
}

/// The key under which a path the plan moves away or deletes is remembered.
fn vacated(path: &str) -> String {
    format!("\u{0}{}", portable_path_key(path))
}

/// The ancestors of `path` that do not exist yet, repository-relative, shallowest first.
fn missing_ancestors(root: &Path, path: &str) -> Vec<String> {
    let components = Path::new(path).components().collect::<Vec<_>>();
    let parents = components.len().saturating_sub(1);
    let mut cursor = root.to_path_buf();
    let mut missing = Vec::new();
    for component in &components[..parents] {
        cursor.push(component);
        if !missing.is_empty() || !cursor.exists() {
            missing.push(display(root, &cursor));
        }
    }
    missing
}

fn display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
