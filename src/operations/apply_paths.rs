//! The checks a path-only plan gets when its destination directory does not exist yet.
//!
//! `weavatrix-worktree` 0.2.1 opens every destination's parent while it validates, so a dry run
//! of a rename or create into a directory that apply would make fails on that directory before
//! it reads a single source hash. The preview then had nothing to say about the rest of the plan
//! — a stale source, a missing one, a delete with the wrong hash — and apply failed on what the
//! preview had passed. This module makes those checks itself, from the same facts the worktree
//! reads: every rename source and delete target exists as a regular file with the planned
//! sha256, every destination is new, and every destination's parent chain stays inside the
//! repository through real directories. The worktree's own rules for a source (not read-only,
//! not hard-linked, on the repository's filesystem) are then run by the worktree itself, on a
//! copy of the plan whose new-directory destinations stand in an existing directory
//! ([`rerooted`]).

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

/// Every path a plan reads or writes, with the entry that names it: text edits, rename sources
/// and destinations, deletes and creates.
fn named_paths(plan: &EditPlan) -> Vec<(String, &str)> {
    let mut named = plan
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| (format!("files[{index}]"), file.path.as_str()))
        .collect::<Vec<_>>();
    for (key, fields) in [
        ("renames", &["from", "to"][..]),
        ("deletes", &["path"][..]),
        ("creates", &["path"][..]),
    ] {
        for (index, entry) in entries(plan, key).iter().enumerate() {
            for field in fields {
                if let Some(path) = entry.get(*field).and_then(Value::as_str) {
                    named.push((format!("{key}[{index}].{field}"), path));
                }
            }
        }
    }
    named
}

/// Refuses a plan that names a path under `.git`, `.hg`, `.svn` or `.weavatrix`, at the root or
/// in a child repository.
///
/// Those directories hold version-control and tool state — pre-edit backups, undo receipts, the
/// apply order — that no refactor writes. weavatrix-worktree reserves only its own
/// `.weavatrix/worktree`; a graph built before `.weavatrix` ignored itself can still name a file
/// elsewhere in it, so every writer checks here, at preview and again at apply.
///
/// # Errors
///
/// `INVALID_PLAN` naming the entry and the path.
pub(super) fn reserved(plan: &EditPlan) -> Result<(), Value> {
    let Some((entry, path)) = named_paths(plan)
        .into_iter()
        .find(|(_, path)| crate::operations::is_tool_state_path(path))
    else {
        return Ok(());
    };
    let mut refusal = invalid(format!(
        "{entry}: {path} is version-control or tool state (under .git, .hg, .svn or \
         .weavatrix), which no plan reads or writes. Nothing was written."
    ));
    refusal["file"] = Value::from(path);
    // A client that branches on `cause` met this refusal with one before; it keeps it.
    refusal["cause"] = Value::from("UNSAFE_PATH");
    refusal["detail"] = Value::from("RESERVED_PATH");
    if let Some(index) = entry
        .strip_prefix("files[")
        .and_then(|rest| rest.strip_suffix(']'))
        .and_then(|index| index.parse::<usize>().ok())
    {
        refusal["fileIndex"] = Value::from(index);
    }
    Err(refusal)
}

/// The spelling `path` has on disk when it differs from `path` only by case, component by
/// component. `None` when every component is spelled as listed, or one is not there at all
/// (a missing path is the worktree's to refuse).
fn disk_spelling(root: &Path, path: &str) -> Option<String> {
    let mut cursor = root.to_path_buf();
    let mut spelled = Vec::new();
    let mut differs = false;
    for component in path
        .split(['/', '\\'])
        .filter(|component| !component.is_empty() && *component != ".")
    {
        let wanted = portable_path_key(component);
        let mut variant = None;
        let mut exact = false;
        for entry in std::fs::read_dir(&cursor).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == component {
                exact = true;
                break;
            }
            if variant.is_none() && portable_path_key(&name) == wanted {
                variant = Some(name);
            }
        }
        let name = if exact {
            component.to_owned()
        } else {
            differs = true;
            variant?
        };
        cursor.push(&name);
        spelled.push(name);
    }
    differs.then(|| spelled.join("/"))
}

/// Refuses a plan that names an existing file — a text edit's path, a rename source, a delete
/// target — in a spelling that differs from the one on disk only by case.
///
/// On a case-insensitive file system both spellings open the same file, so the worktree accepts
/// the plan; but a rename then leaves the file, and a rollback restores it, under the plan's
/// spelling rather than its own, which a case-sensitive checkout sees as a different file. The
/// plan is refused rather than silently respelled: `stale` is the status (`PREVIEW_BLOCKED` at
/// preview, `STALE` at apply), and the refusal names the on-disk spelling in `onDisk`.
///
/// # Errors
///
/// The refusal naming the entry, the plan's spelling and the disk's.
pub(super) fn case_variants(root: &Path, plan: &EditPlan, stale: &str) -> Result<(), Value> {
    let mut existing = plan
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| (format!("files[{index}].path"), file.path.as_str()))
        .collect::<Vec<_>>();
    for (key, field) in [("renames", "from"), ("deletes", "path")] {
        for (index, entry) in entries(plan, key).iter().enumerate() {
            if let Some(path) = entry.get(field).and_then(Value::as_str) {
                existing.push((format!("{key}[{index}].{field}"), path));
            }
        }
    }
    for (entry, path) in existing {
        let Some(on_disk) = disk_spelling(root, path) else {
            continue;
        };
        return Err(json!({
            "status": stale,
            "reason": format!(
                "{entry}: {path} differs only in case from the file on disk, {on_disk}. On a \
                 case-insensitive file system both name one file, so the plan would rename, or \
                 a rollback would restore, it as {path}. The plan was refused, not respelled, \
                 and nothing was written: produce it again with the path spelled {on_disk}."
            ),
            "file": path,
            "onDisk": on_disk,
        }));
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

/// The plan with every destination whose directory does not exist yet moved into the deepest
/// directory of its path that does exist, under a name nothing in the repository or the plan
/// uses, and the map from each such stand-in back to the planned destination. `None` when no
/// destination needs one, or no free name was found.
///
/// The worktree can dry-run this plan: what it then checks about the sources — that each is a
/// regular, writable, singly linked file on the repository's filesystem with the planned hash
/// — is everything it will check at apply, made by the code that will make it, rather than a
/// copy of those rules here. A refusal about a stand-in itself is not the plan's: the planned
/// destinations are checked by [`check`].
pub(super) fn rerooted(
    root: &Path,
    plan: &EditPlan,
) -> Option<(EditPlan, BTreeMap<String, String>)> {
    let mut taken = ["renames", "creates"]
        .iter()
        .flat_map(|key| entries(plan, key))
        .filter_map(|entry| {
            entry
                .get("to")
                .or_else(|| entry.get("path"))
                .and_then(Value::as_str)
        })
        .map(portable_path_key)
        .collect::<std::collections::BTreeSet<_>>();
    let mut rerooted = plan.clone();
    let mut stand_ins = BTreeMap::new();
    for (key, field) in [("renames", "to"), ("creates", "path")] {
        let Some(list) = rerooted
            .extensions
            .get_mut(key)
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for entry in list {
            let Some(path) = entry.get(field).and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            if missing_ancestors(root, &path).is_empty() {
                continue;
            }
            let stand_in = stand_in(root, &path, &taken)?;
            taken.insert(portable_path_key(&stand_in));
            if let Some(object) = entry.as_object_mut() {
                object.insert(field.to_owned(), stand_in.clone().into());
            }
            stand_ins.insert(stand_in, path);
        }
    }
    (!stand_ins.is_empty()).then_some((rerooted, stand_ins))
}

/// A free path for `path` in the deepest of its ancestors that exists: its missing components
/// joined with `.`, numbered when that name is taken.
fn stand_in(root: &Path, path: &str, taken: &std::collections::BTreeSet<String>) -> Option<String> {
    let components = path
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect::<Vec<_>>();
    let parents = components.len().saturating_sub(1);
    let mut existing = 0;
    let mut cursor = root.to_path_buf();
    for component in &components[..parents] {
        cursor.push(component);
        if !cursor.is_dir() {
            break;
        }
        existing += 1;
    }
    let base = components[..existing].join("/");
    let name = components[existing..].join(".");
    (0..64).find_map(|attempt| {
        let leaf = if attempt == 0 {
            name.clone()
        } else {
            format!("{attempt}.{name}")
        };
        let candidate = if base.is_empty() {
            leaf
        } else {
            format!("{base}/{leaf}")
        };
        let free = std::fs::symlink_metadata(root.join(&candidate)).is_err()
            && !taken.contains(&portable_path_key(&candidate));
        free.then_some(candidate)
    })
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
