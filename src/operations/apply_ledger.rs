//! The content ledger of a retained apply, and rolling an apply back by content.
//!
//! weavatrix-worktree binds an undo receipt to file identity as well as content: its rollback is
//! an exact compare-and-swap that refuses (`UNDO_CONFLICT`) once a path is no longer the very
//! file it wrote. An editor's atomic save — write a copy, move it over the original — keeps every
//! byte and changes the identity, and so did a later apply and rollback of the same path; the
//! receipt was then stuck for good, and every older receipt behind it.
//!
//! So each retained apply also gets a ledger, written after its commit succeeds: its sequence
//! number and operation, and per path the state before (absent, or sha256 plus a copy of the
//! bytes) and after (absent or sha256), with its renames. When the worktree refuses a rollback
//! as a conflict, the ledger decides by content: if every path still holds exactly what the
//! apply left, the before state is restored as one worktree transaction; otherwise every path
//! that diverged is named, with how, and nothing is restored.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use blazingly_json::{Value, json};
use weavatrix_refactor_plan::weavatrix_edit::LineIndex;
use weavatrix_refactor_plan::{LineIndexLimits, PositionEncoding, TextEdit, TextRange};
use weavatrix_worktree::{
    CreateFile, DeleteFile, FileEdit, OperationChange, OperationKind, RenameFile, Sha256Hash,
    WorktreeOperation, WorktreePlan,
};

const SCHEMA: &str = "weavatrix-refactor.ledger.v1";

/// One path as it was on disk just before a commit.
struct Captured {
    bytes: Option<Vec<u8>>,
    executable: bool,
}

/// Every path a plan touches, read just before the commit, so the ledger can keep the bytes
/// the apply replaced.
pub(super) struct Capture(BTreeMap<String, Captured>);

fn touched(operation: &WorktreeOperation) -> Vec<&str> {
    match operation {
        WorktreeOperation::Modify(file) => vec![file.path.as_str()],
        WorktreeOperation::Create(file) => vec![file.path.as_str()],
        WorktreeOperation::Delete(file) => vec![file.path.as_str()],
        WorktreeOperation::Rename(file) => vec![file.from.as_str(), file.to.as_str()],
    }
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
const fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

fn read_regular(root: &Path, path: &str) -> Captured {
    let target = root.join(path);
    match std::fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() => Captured {
            bytes: std::fs::read(&target).ok(),
            executable: is_executable(&metadata),
        },
        _ => Captured {
            bytes: None,
            executable: false,
        },
    }
}

/// Reads every path `plan` touches.
pub(super) fn capture(root: &Path, plan: &WorktreePlan) -> Capture {
    let mut paths = BTreeMap::new();
    for path in plan.operations.iter().flat_map(touched) {
        if !paths.contains_key(path) {
            paths.insert(path.to_owned(), read_regular(root, path));
        }
    }
    Capture(paths)
}

/// Each path's sha256 before and after the commit (`None` for absent), and the renames.
type States = (
    BTreeMap<String, (Option<String>, Option<String>)>,
    Vec<Value>,
);

/// The before and after state of every path, from the worktree's own projection of the prepared
/// transaction (the same changes its commit reports): a source's old hash, a destination's new
/// one; a rename source or a delete ends absent unless another operation writes it.
fn states(changes: &[OperationChange]) -> States {
    let mut paths: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    let mut renames = Vec::new();
    for change in changes {
        let old = change.old_sha256().map(|hash| hash.to_string());
        let new = change.new_sha256().map(|hash| hash.to_string());
        match (
            change.kind(),
            change.source_path(),
            change.destination_path(),
        ) {
            (OperationKind::Modify, Some(path), _) => {
                paths.insert(path.to_owned(), (old, new));
            }
            (OperationKind::Create, _, Some(path)) => {
                paths.entry(path.to_owned()).or_default().1 = new;
            }
            (OperationKind::Delete, Some(path), _) => {
                paths.entry(path.to_owned()).or_default().0 = old;
            }
            (OperationKind::Rename, Some(from), Some(to)) => {
                paths.entry(from.to_owned()).or_default().0 = old;
                paths.entry(to.to_owned()).or_default().1 = new;
                renames.push(json!({"from": from, "to": to}));
            }
            _ => {}
        }
    }
    (paths, renames)
}

/// Writes the ledger of the prepared transaction `undo` (the undo id of a retained commit is its
/// transaction id) before it commits, with `changes` the worktree's projection of it and `dirs`
/// the directories made for it.
///
/// Written before the commit so that whenever the retained commit exists, its ledger — its
/// sequence number, every path's before and after state — exists too: a process killed right
/// after the commit leaves nothing for the next call to guess. A commit that then fails drops
/// it again ([`super::journal::forget_undo`]); one that recovery rolls back is forgotten by
/// recovery's reconcile.
///
/// A path's before bytes are kept only when they hash to what the worktree says it replaces, so
/// a file changed between the capture and the commit is never "restored" to the wrong bytes;
/// such a ledger is marked incomplete. Best effort: a ledger that cannot be written leaves the
/// apply with the worktree's exact, identity-bound rollback only. Returns whether it was
/// written.
pub(super) fn record(
    root: &Path,
    undo: &str,
    operation: &str,
    changes: &[OperationChange],
    capture: Capture,
    dirs: &[String],
) -> bool {
    let (states, renames) = states(changes);
    let mut captured = capture.0;
    let mut blobs = Vec::new();
    let mut complete = true;
    let mut paths = Vec::new();
    for (path, (before, after)) in states {
        let before = before.map_or(Value::Null, |sha| {
            let held = captured.remove(&path);
            let executable = held.as_ref().is_some_and(|held| held.executable);
            let bytes = held
                .and_then(|held| held.bytes)
                .filter(|bytes| Sha256Hash::compute(bytes).to_string() == sha);
            let length = bytes.as_ref().map(Vec::len);
            let blob = bytes.map(|bytes| {
                let name = format!("{}.before", blobs.len());
                blobs.push((name.clone(), bytes));
                name
            });
            complete &= blob.is_some();
            json!({"sha256": sha, "bytes": length, "blob": blob, "executable": executable})
        });
        paths.push(json!({
            "path": path,
            "before": before,
            "after": after.map(|sha| json!({"sha256": sha})),
        }));
    }
    let sequence = super::journal::next_sequence(root);
    let manifest = json!({
        "schema": SCHEMA,
        "undoId": undo,
        "sequence": sequence,
        "operation": operation,
        "transactionId": undo,
        "createdDirectories": dirs,
        "complete": complete,
        "paths": paths,
        "renames": renames,
    });
    let written = super::journal::store_ledger(root, undo, &manifest, &blobs).is_ok();
    if written {
        super::journal::note_sequence(root, sequence);
    }
    written
}

/// A path's state before the apply, as the ledger keeps it.
struct Before {
    sha256: String,
    /// The length of the before bytes, when the ledger recorded it.
    bytes: Option<u64>,
    blob: Option<String>,
    executable: bool,
}

impl Before {
    /// Whether `bytes` are exactly what the path held before the apply: the recorded sha256,
    /// and the recorded length when there is one.
    fn matches(&self, bytes: &[u8]) -> bool {
        self.bytes
            .is_none_or(|length| u64::try_from(bytes.len()).is_ok_and(|len| len == length))
            && Sha256Hash::compute(bytes).to_string() == self.sha256
    }
}

/// One path of a ledger.
struct Entry {
    path: String,
    before: Option<Before>,
    /// The sha256 the apply left, or `None` when it left the path absent.
    after: Option<String>,
}

/// A retained apply's content ledger, read back.
pub(super) struct Ledger {
    undo_id: String,
    operation: String,
    complete: bool,
    entries: Vec<Entry>,
    renames: Vec<(String, String)>,
}

impl Ledger {
    /// Every path the apply touched.
    pub(super) fn paths(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// The tool that made the apply.
    pub(super) fn operation(&self) -> &str {
        &self.operation
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Reads the ledger of one retained apply; `None` for an apply without one (made by an older
/// version, or whose ledger could not be written).
pub(super) fn read(root: &Path, undo_id: &str) -> Option<Ledger> {
    let manifest = super::journal::ledger(root, undo_id)?;
    if manifest.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return None;
    }
    let entries = manifest
        .get("paths")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|entry| {
            Some(Entry {
                path: text(entry, "path")?,
                before: entry
                    .get("before")
                    .filter(|before| before.is_object())
                    .and_then(|before| {
                        Some(Before {
                            sha256: text(before, "sha256")?,
                            bytes: before.get("bytes").and_then(Value::as_u64),
                            blob: text(before, "blob"),
                            executable: before
                                .get("executable")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        })
                    }),
                after: entry
                    .get("after")
                    .and_then(|after| after.get("sha256"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        })
        .collect();
    let renames = manifest
        .get("renames")
        .and_then(Value::as_array)
        .map(|renames| {
            renames
                .iter()
                .filter_map(|rename| Some((text(rename, "from")?, text(rename, "to")?)))
                .collect()
        })
        .unwrap_or_default();
    Some(Ledger {
        undo_id: undo_id.to_owned(),
        operation: text(&manifest, "operation").unwrap_or_default(),
        complete: manifest
            .get("complete")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        entries,
        renames,
    })
}

/// What a path holds now.
enum Current {
    Absent,
    Present(String),
    Other(String),
}

fn current(root: &Path, path: &str) -> Current {
    let target = root.join(path);
    match std::fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Current::Absent,
        Err(error) => Current::Other(error.to_string()),
        Ok(metadata) if !metadata.is_file() => {
            Current::Other("it is not a regular file".to_owned())
        }
        Ok(_) => match std::fs::read(&target) {
            Ok(bytes) => Current::Present(Sha256Hash::compute(&bytes).to_string()),
            Err(error) => Current::Other(error.to_string()),
        },
    }
}

/// One diverged path, as an answer lists it.
fn diverged(path: &str, how: &str, detail: String) -> Value {
    json!({"path": path, "drift": how, "detail": Value::String(detail)})
}

/// Every path that no longer holds the content the apply left, with how it diverged: `content
/// changed`, `missing`, `now present`, or `unreadable`. Empty when every path holds exactly
/// what the apply wrote — only the files' identities can have changed.
pub(super) fn drift(root: &Path, ledger: &Ledger) -> Vec<Value> {
    let mut found = Vec::new();
    for entry in &ledger.entries {
        let path = entry.path.as_str();
        match (&entry.after, current(root, path)) {
            (Some(after), Current::Present(now)) if &now == after => {}
            (Some(_), Current::Present(now)) => {
                let restored = entry
                    .before
                    .as_ref()
                    .is_some_and(|before| before.sha256 == now);
                found.push(diverged(
                    path,
                    "content changed",
                    if restored {
                        "it holds its content from before the apply again".to_owned()
                    } else {
                        "it was edited after the apply".to_owned()
                    },
                ));
            }
            (Some(_), Current::Absent) => found.push(diverged(
                path,
                "missing",
                "the apply left this file and it has been removed since".to_owned(),
            )),
            (None, Current::Absent) => {}
            (None, Current::Present(_)) => found.push(diverged(
                path,
                "now present",
                "the apply left no file here and one has been made since".to_owned(),
            )),
            (_, Current::Other(reason)) => {
                found.push(diverged(path, "unreadable", reason));
            }
        }
    }
    found
}

/// Whether every path holds exactly what it held before the apply (absent where it was absent):
/// the apply is already undone. An earlier rollback restored it and was stopped before it could
/// drop the receipt, or the files were put back by hand.
fn all_before(root: &Path, states: &[(&str, Option<&str>)]) -> bool {
    !states.is_empty()
        && states
            .iter()
            .all(|(path, before)| match (before, current(root, path)) {
                (None, Current::Absent) => true,
                (Some(before), Current::Present(now)) => *before == now,
                _ => false,
            })
}

/// [`all_before`] by the ledger.
pub(super) fn undone(root: &Path, ledger: &Ledger) -> bool {
    let states = ledger
        .entries
        .iter()
        .map(|entry| {
            (
                entry.path.as_str(),
                entry.before.as_ref().map(|before| before.sha256.as_str()),
            )
        })
        .collect::<Vec<_>>();
    all_before(root, &states)
}

/// [`all_before`] by weavatrix-worktree's receipt, for an apply without a ledger.
pub(super) fn receipt_undone(root: &Path, undo_id: &str) -> bool {
    let receipt = super::apply_recovery::receipt_states(root, undo_id);
    let states = receipt
        .iter()
        .map(|state| (state.path.as_str(), state.before.as_deref()))
        .collect::<Vec<_>>();
    all_before(root, &states)
}

/// Every path a receipt without a ledger covers that no longer holds its committed content,
/// read from weavatrix-worktree's receipt. An identity-only change cannot be seen this way.
pub(super) fn receipt_drift(root: &Path, undo_id: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for (path, after) in super::apply_recovery::receipt_paths(root, undo_id) {
        match (after, current(root, &path)) {
            (Some(after), Current::Present(now)) if now == after => {}
            (None, Current::Absent) => {}
            (Some(_), Current::Present(_)) => found.push(diverged(
                &path,
                "content changed",
                "it was edited after the apply".to_owned(),
            )),
            (Some(_), Current::Absent) => found.push(diverged(
                &path,
                "missing",
                "the apply left this file and it has been removed since".to_owned(),
            )),
            (None, Current::Present(_)) => found.push(diverged(
                &path,
                "now present",
                "the apply left no file here and one has been made since".to_owned(),
            )),
            (_, Current::Other(reason)) => found.push(diverged(&path, "unreadable", reason)),
        }
    }
    found
}

/// The byte length of the longest common prefix of `left` and `right` that ends on a character
/// boundary of both and does not split a CRLF.
fn common_prefix(left: &str, right: &str) -> usize {
    let mut length = left
        .bytes()
        .zip(right.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !left.is_char_boundary(length) || !right.is_char_boundary(length) {
        length -= 1;
    }
    if length > 0 && left.as_bytes().get(length - 1) == Some(&b'\r') {
        length -= 1;
    }
    length
}

/// The byte length of the longest common suffix of `left` and `right`, neither overlapping
/// `prefix` nor splitting a character or a CRLF.
fn common_suffix(left: &str, right: &str, prefix: usize) -> usize {
    let room = left.len().min(right.len()) - prefix;
    let mut length = left
        .bytes()
        .rev()
        .zip(right.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while !left.is_char_boundary(left.len() - length)
        || !right.is_char_boundary(right.len() - length)
    {
        length -= 1;
    }
    if length > 0 && left.as_bytes().get(left.len() - length) == Some(&b'\n') {
        length -= 1;
    }
    length
}

/// One edit that turns `current` into `original`, covering only the span where they differ.
fn edit_back(current: &str, original: &str) -> Result<Vec<TextEdit>, String> {
    if current == original {
        return Ok(Vec::new());
    }
    let prefix = common_prefix(current, original);
    let suffix = common_suffix(current, original, prefix);
    let index = LineIndex::try_new(current, LineIndexLimits::default())
        .map_err(|error| error.to_string())?;
    let start = index
        .position_at(prefix, PositionEncoding::Utf16)
        .map_err(|error| error.to_string())?;
    let end = index
        .position_at(current.len() - suffix, PositionEncoding::Utf16)
        .map_err(|error| error.to_string())?;
    Ok(vec![TextEdit::replace(
        TextRange::new(start, end),
        &current[prefix..current.len() - suffix],
        &original[prefix..original.len() - suffix],
        "EXTRACTED",
    )])
}

/// Why an apply cannot be restored by content, and the path that stops it.
pub(super) struct Unrestorable {
    pub(super) reason: String,
    pub(super) path: Option<String>,
}

impl Unrestorable {
    fn at(path: &str, reason: String) -> Self {
        Self {
            reason,
            path: Some(path.to_owned()),
        }
    }
}

/// weavatrix-worktree's own retained backup of a path of apply `undo` whose bytes are exactly
/// `before`, read (never written) from `.weavatrix/worktree`. Its backups are named
/// `.weavatrix-<undo id>-<index>.backup`; the one that hashes to the before state is the copy.
fn worktree_backup(root: &Path, undo: &str, before: &Before) -> Option<Vec<u8>> {
    let prefix = format!(".weavatrix-{undo}-");
    std::fs::read_dir(root.join(".weavatrix").join("worktree"))
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".backup"))
        })
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .find(|bytes| before.matches(bytes))
}

/// The bytes a path held before the apply, as UTF-8 text.
///
/// The ledger's copy is restored only when it hashes (and measures) exactly to the state the
/// ledger recorded at apply time; a blob lost or damaged since — written without reaching the
/// disk before a power loss, or altered — is never restored. weavatrix-worktree's own retained
/// backup of the same bytes stands in when it verifies; otherwise the path is named and nothing
/// is restored.
fn original(root: &Path, ledger: &Ledger, entry: &Entry) -> Result<String, Unrestorable> {
    let path = entry.path.as_str();
    let before = entry.before.as_ref().ok_or_else(|| {
        Unrestorable::at(
            path,
            format!("the ledger records no state of {path} before the apply"),
        )
    })?;
    let bytes = before
        .blob
        .as_deref()
        .and_then(|blob| super::journal::ledger_blob(root, &ledger.undo_id, blob))
        .filter(|bytes| before.matches(bytes))
        .or_else(|| worktree_backup(root, &ledger.undo_id, before))
        .ok_or_else(|| {
            Unrestorable::at(
                path,
                format!(
                    "the content ledger's copy of {path} is missing or damaged — it does not hash \
                     to {}, the content {path} held before the apply — and weavatrix-worktree \
                     keeps no copy that does",
                    before.sha256
                ),
            )
        })?;
    String::from_utf8(bytes).map_err(|_| {
        Unrestorable::at(
            path,
            format!("the content {path} held before the apply is not UTF-8 text"),
        )
    })
}

fn now(root: &Path, path: &str) -> Result<String, Unrestorable> {
    std::fs::read_to_string(root.join(path))
        .map_err(|error| Unrestorable::at(path, format!("{path}: {error}")))
}

fn edit_back_at(path: &str, current: &str, original: &str) -> Result<Vec<TextEdit>, Unrestorable> {
    edit_back(current, original).map_err(|reason| Unrestorable::at(path, reason))
}

/// The one transaction that restores every path's state before the apply from its state after:
/// a full-content modify back to the before bytes, a delete of what the apply created, a create
/// of what it deleted, and a rename back for each plain rename, carrying any edit made with it.
/// Every operation is bound to the after hash, so a path that moved again is refused by the
/// worktree rather than overwritten.
///
/// # Errors
///
/// Why the plan cannot be built, naming the path: a copy the ledger lacks or that no longer
/// verifies, a file that cannot be read.
pub(super) fn restore_plan(root: &Path, ledger: &Ledger) -> Result<WorktreePlan, Unrestorable> {
    let by_path = ledger
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut handled = BTreeSet::new();
    let mut operations = Vec::new();
    for (from, to) in &ledger.renames {
        let (Some(source), Some(destination)) =
            (by_path.get(from.as_str()), by_path.get(to.as_str()))
        else {
            continue;
        };
        let (Some(_), None, None, Some(after)) = (
            &source.before,
            &source.after,
            &destination.before,
            &destination.after,
        ) else {
            continue;
        };
        if handled.contains(from) || handled.contains(to) {
            continue;
        }
        let edits = edit_back_at(to, &now(root, to)?, &original(root, ledger, source)?)?;
        operations.push(WorktreeOperation::Rename(
            RenameFile::new(to.clone(), from.clone(), after.clone()).with_edits(edits),
        ));
        handled.insert(from.clone());
        handled.insert(to.clone());
    }
    for entry in ledger
        .entries
        .iter()
        .filter(|entry| !handled.contains(&entry.path))
    {
        match (&entry.before, &entry.after) {
            (Some(_), Some(after)) => {
                let edits = edit_back_at(
                    &entry.path,
                    &now(root, &entry.path)?,
                    &original(root, ledger, entry)?,
                )?;
                if !edits.is_empty() {
                    operations.push(WorktreeOperation::Modify(FileEdit::new(
                        entry.path.clone(),
                        after.clone(),
                        edits,
                    )));
                }
            }
            (None, Some(after)) => operations.push(WorktreeOperation::Delete(DeleteFile::new(
                entry.path.clone(),
                after.clone(),
            ))),
            (Some(before), None) => operations.push(WorktreeOperation::Create(
                CreateFile::new(entry.path.clone(), original(root, ledger, entry)?)
                    .with_executable(before.executable),
            )),
            (None, None) => {}
        }
    }
    if !ledger.complete && operations.is_empty() {
        return Err(Unrestorable {
            reason: "the ledger is incomplete".to_owned(),
            path: None,
        });
    }
    Ok(WorktreePlan::new(
        format!("rollback_last_apply ({})", ledger.operation),
        operations,
    ))
}

#[cfg(test)]
mod tests {
    use super::{common_prefix, common_suffix, edit_back};

    fn applied(current: &str, original: &str) -> String {
        let edits = edit_back(current, original).expect("edit");
        let limits = weavatrix_refactor_plan::ApplyLimits::default();
        weavatrix_refactor_plan::apply_edits_with_limits(current, &edits, limits)
            .expect("applies")
            .text
    }

    #[test]
    fn the_edit_back_covers_only_the_span_that_differs_and_restores_exact_bytes() {
        for (current, original) in [
            ("pub fn uno() {}\n", "pub fn one() {}\n"),
            ("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n"),
            ("a\r\nb\r\n", "a\nb\r\n"),
            ("\u{feff}x = 1\n", "\u{feff}y = 1\n"),
            ("é😀z", "é😁z"),
            ("same", "same"),
            ("", "now text\n"),
            ("text\n", ""),
            ("aaa", "aaaa"),
        ] {
            assert_eq!(
                applied(current, original),
                original,
                "{current:?} -> {original:?}"
            );
        }
    }

    #[test]
    fn prefix_and_suffix_never_split_a_character_or_a_crlf() {
        assert_eq!(common_prefix("a\r\nx", "a\r\ny"), 3);
        assert_eq!(common_prefix("a\rx", "a\ry"), 1);
        assert_eq!(common_prefix("😀", "😁"), 0);
        assert_eq!(common_suffix("x\r\n", "y\r\n", 0), 2);
        assert_eq!(common_suffix("x\n", "y\r\n", 0), 0);
    }
}
