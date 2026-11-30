//! The order of retained applies, the directories a rename created for them, their content
//! ledgers, and the repository lock — everything this crate keeps under `.weavatrix`.
//!
//! Undo ids are 32 random hex characters. The worktree lists receipts in lexicographic order,
//! so the last receipt is not the newest apply. `refactor-journal.json` is the order we applied
//! in. It also remembers directories that did not exist before the apply, so a rollback can
//! remove them once they are empty again. The worktree restores file bytes and leaves those
//! directories.
//!
//! `refactor-ledger/<undo id>/` is the content ledger of one retained apply (see
//! `apply_ledger`): its sequence number, and every path's content before and after. The
//! worktree binds a receipt to file identity; the ledger lets a rollback go by content when only
//! the identity changed, and carries the order when the journal is lost.
//!
//! This is the only module that writes files, and it writes nothing outside `.weavatrix` except
//! removing an empty directory this crate created.

use blazingly_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};

const JOURNAL_NAME: &str = "refactor-journal.json";
const LOCK_NAME: &str = "refactor-write.lock";
/// The file that keeps `.weavatrix` out of version control and out of the indexer.
const IGNORE_NAME: &str = ".gitignore";

struct HeldLock {
    root: PathBuf,
    exclusive: bool,
    depth: u32,
    file: Option<File>,
}

thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static HELD: RefCell<Option<HeldLock>> = const { RefCell::new(None) };
}

struct Journal {
    undos: Vec<String>,
    dirs: BTreeMap<String, Vec<String>>,
    /// Applies whose changes were already undone by content while weavatrix-worktree's receipt
    /// for them could not be discarded: never rolled back again, evicted first.
    spent: Vec<String>,
    /// Receipts weavatrix-worktree refused to discard when they were to be evicted — their
    /// retained backups no longer match the receipt (a copied or restored repository, a damaged
    /// backup). They are never counted on to make room again.
    stuck: Vec<String>,
    /// The sequence number the next apply's content ledger gets.
    next: u64,
}

impl Journal {
    fn empty() -> Self {
        Self {
            undos: Vec::new(),
            dirs: BTreeMap::new(),
            spent: Vec::new(),
            stuck: Vec::new(),
            next: 0,
        }
    }
}

/// The content ledgers, one directory per retained apply.
const LEDGER_DIR: &str = "refactor-ledger";
const LEDGER_MANIFEST: &str = "ledger.json";

/// An undo id as weavatrix-worktree issues it: 32 lowercase hex characters, so it can name a
/// directory without leaving the ledger.
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// A blob name the ledger writes: digits, then `.before`.
fn valid_blob(name: &str) -> bool {
    name.strip_suffix(".before")
        .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()))
}

fn ledger_dir(root: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| control_dir(root).join(LEDGER_DIR).join(id))
}

/// Whether another program holds the repository file `relative` open in a way that keeps it from
/// being replaced (Windows: a handle that does not share delete access). Opened for nothing but
/// that question — delete and attribute access, sharing everything — and closed at once; nothing
/// is read or written. A path that cannot be opened for another reason is not called held.
#[cfg(windows)]
pub(super) fn held_elsewhere(root: &Path, relative: &str) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    const DELETE: u32 = 0x0001_0000;
    const READ_ATTRIBUTES: u32 = 0x0080;
    const SHARE_ALL: u32 = 0x7;
    match OpenOptions::new()
        .access_mode(DELETE | READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(root.join(relative))
    {
        Ok(_) => false,
        // Sharing and lock violations.
        Err(error) => matches!(error.raw_os_error(), Some(32 | 33)),
    }
}

/// Elsewhere a file another program holds open can still be replaced.
#[cfg(not(windows))]
pub(super) const fn held_elsewhere(_: &Path, _: &str) -> bool {
    false
}

/// Writes `bytes` to `path` and flushes them to the disk before returning, so a later rename
/// that names them cannot reach the disk first.
fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Writes the content ledger of one retained apply under `.weavatrix/refactor-ledger/<id>`:
/// each blob (a path's bytes before the apply) first, flushed to the disk, then the manifest,
/// written to a temporary name, flushed and renamed, so a ledger with a manifest has its blobs.
/// A rollback still verifies every blob against the hash and length the manifest records before
/// it restores one. A stale ledger for the same id is replaced.
///
/// # Errors
///
/// What could not be written, in words; the apply stands without a ledger.
pub(super) fn store_ledger(
    root: &Path,
    id: &str,
    manifest: &Value,
    blobs: &[(String, Vec<u8>)],
) -> Result<(), String> {
    let dir = ledger_dir(root, id).ok_or_else(|| format!("{id} is not an undo id"))?;
    ensure_control_dir(root).map_err(|error| error.to_string())?;
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|error| error.to_string())?;
    }
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    for (name, bytes) in blobs {
        if !valid_blob(name) {
            return Err(format!("{name} is not a ledger blob name"));
        }
        write_synced(&dir.join(name), bytes).map_err(|error| error.to_string())?;
    }
    let text = blazingly_json::to_string(manifest).map_err(|error| error.to_string())?;
    let temporary = dir.join("ledger.json.tmp");
    write_synced(&temporary, text.as_bytes()).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, dir.join(LEDGER_MANIFEST)).map_err(|error| error.to_string())
}

/// The manifest of one apply's content ledger, if it has a complete one.
pub(super) fn ledger(root: &Path, id: &str) -> Option<Value> {
    let text = std::fs::read_to_string(ledger_dir(root, id)?.join(LEDGER_MANIFEST)).ok()?;
    blazingly_json::from_str(&text).ok()
}

/// One blob of an apply's content ledger.
pub(super) fn ledger_blob(root: &Path, id: &str, name: &str) -> Option<Vec<u8>> {
    if !valid_blob(name) {
        return None;
    }
    std::fs::read(ledger_dir(root, id)?.join(name)).ok()
}

/// Every complete content ledger, by undo id.
pub(super) fn ledgers(root: &Path) -> Vec<(String, Value)> {
    let Ok(entries) = std::fs::read_dir(control_dir(root).join(LEDGER_DIR)) else {
        return Vec::new();
    };
    let mut found = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|id| valid_id(id))
        .filter_map(|id| ledger(root, &id).map(|manifest| (id, manifest)))
        .collect::<Vec<_>>();
    found.sort_by(|left, right| left.0.cmp(&right.0));
    found
}

/// Removes one apply's content ledger.
fn drop_ledger(root: &Path, id: &str) {
    if let Some(dir) = ledger_dir(root, id)
        && dir.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The sequence number for the next apply's ledger: past every number the journal or a ledger
/// has used, so the order survives a lost journal.
pub(super) fn next_sequence(root: &Path) -> u64 {
    let journal = load(root);
    ledgers(root)
        .iter()
        .filter_map(|(_, manifest)| manifest.get("sequence").and_then(Value::as_u64))
        .map(|sequence| sequence.saturating_add(1))
        .fold(journal.next, u64::max)
}

/// Records the sequence number an apply's ledger took.
pub(super) fn note_sequence(root: &Path, sequence: u64) {
    let mut journal = load(root);
    journal.next = journal.next.max(sequence.saturating_add(1));
    store(root, &journal);
}

fn control_dir(root: &Path) -> PathBuf {
    root.join(".weavatrix")
}

fn journal_path(root: &Path) -> PathBuf {
    control_dir(root).join(JOURNAL_NAME)
}

/// The first line of the block this crate keeps in `.weavatrix/.gitignore`; its presence means
/// the block is there.
const IGNORE_MARKER: &str =
    "# weavatrix-refactor: its own per-machine state. The rest of .weavatrix is not ignored.";

/// The entries of this crate's ignore block: exactly the state this crate and weavatrix-worktree
/// keep under `.weavatrix`, and the ignore file itself when this crate made it.
const IGNORE_ENTRIES: [&str; 5] = [
    "/worktree/",
    "/refactor-ledger/",
    "/refactor-journal.json",
    "/refactor-journal.json.tmp",
    "/refactor-write.lock",
];

/// What an earlier build of this crate wrote: it hid the whole namespace.
const LEGACY_IGNORE: &str = "*\n";

/// The ignore block, `own` when this crate creates the file (it then ignores itself as well).
fn ignore_block(own: bool) -> String {
    let mut block = format!("{IGNORE_MARKER}\n");
    if own {
        block.push_str("/.gitignore\n");
    }
    for entry in IGNORE_ENTRIES {
        block.push_str(entry);
        block.push('\n');
    }
    block
}

/// Creates `.weavatrix` when it is missing, and makes sure its `.gitignore` ignores this crate's
/// own state — and nothing else.
///
/// `.weavatrix` is a namespace shared with the Weavatrix core, which keeps user-written,
/// committed configuration there (`architecture.json`, `diagram-links.json`). Only what this
/// crate and weavatrix-worktree write is per-machine state: pre-edit backups and undo receipts
/// (`worktree/`), the content ledgers, the apply order, the lock. Without the ignore entries every
/// apply shows up in `git status` as untracked files, and the indexer — which honours
/// `.gitignore` — reads the backups as if they were source.
///
/// A missing file is created with the block. An existing one is never replaced: someone wrote
/// it, so the block is appended when it lacks it. The one exception is the single pattern `*`
/// an earlier build of this crate wrote, which hid the whole namespace; it is this crate's own
/// file and is rewritten with the block. Anything that is not a regular file is left alone.
fn ensure_control_dir(root: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let dir = control_dir(root);
    std::fs::create_dir_all(&dir)?;
    let ignore = dir.join(IGNORE_NAME);
    match ignore.symlink_metadata() {
        Err(_) => {
            if let Ok(mut file) = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&ignore)
            {
                let _ = file.write_all(ignore_block(true).as_bytes());
            }
        }
        Ok(meta) if meta.is_file() => {
            let text = std::fs::read_to_string(&ignore).unwrap_or_default();
            if text == LEGACY_IGNORE {
                let temporary = dir.join(".gitignore.tmp");
                if std::fs::write(&temporary, ignore_block(true)).is_ok()
                    && std::fs::rename(&temporary, &ignore).is_err()
                {
                    let _ = std::fs::remove_file(&temporary);
                }
            } else if !text.contains(IGNORE_MARKER)
                && let Ok(mut file) = OpenOptions::new().append(true).open(&ignore)
            {
                let separator = if text.is_empty() || text.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                let _ = file.write_all(format!("{separator}{}", ignore_block(false)).as_bytes());
            }
        }
        Ok(_) => {}
    }
    Ok(dir)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the apply-order file could be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JournalState {
    Present,
    Missing,
    Corrupt,
}

impl JournalState {
    /// The state in words, for an answer.
    pub(super) const fn describe(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::Corrupt => "unreadable",
        }
    }
}

fn load(root: &Path) -> Journal {
    load_state(root).0
}

fn load_state(root: &Path) -> (Journal, JournalState) {
    let text = match std::fs::read_to_string(journal_path(root)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Journal::empty(), JournalState::Missing);
        }
        Err(_) => return (Journal::empty(), JournalState::Corrupt),
    };
    let Ok(value) = blazingly_json::from_str::<Value>(&text) else {
        return (Journal::empty(), JournalState::Corrupt);
    };
    if !value.get("undos").is_some_and(Value::is_array) {
        return (Journal::empty(), JournalState::Corrupt);
    }
    (parse(&value), JournalState::Present)
}

fn parse(value: &Value) -> Journal {
    let undos = strings(value, "undos");
    let spent = strings(value, "spent");
    let stuck = strings(value, "stuck");
    let next = value.get("next").and_then(Value::as_u64).unwrap_or(0);
    let mut dirs = BTreeMap::new();
    if let Some(object) = value.get("dirs").and_then(Value::as_object) {
        for (id, paths) in object {
            let Some(paths) = paths.as_array() else {
                continue;
            };
            dirs.insert(
                id.clone(),
                paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            );
        }
    }
    Journal {
        undos,
        dirs,
        spent,
        stuck,
        next,
    }
}

fn store(root: &Path, journal: &Journal) {
    let Ok(dir) = ensure_control_dir(root) else {
        return;
    };
    let mut undos = Vec::new();
    for id in &journal.undos {
        undos.push(Value::String(id.clone()));
    }
    let mut dirs = Map::new();
    for (id, paths) in &journal.dirs {
        let values = paths.iter().cloned().map(Value::String).collect();
        dirs.insert(id.clone(), Value::Array(values));
    }
    let mut object = Map::new();
    object.insert("undos".to_owned(), Value::Array(undos));
    object.insert("dirs".to_owned(), Value::Object(dirs));
    object.insert(
        "spent".to_owned(),
        Value::Array(journal.spent.iter().cloned().map(Value::String).collect()),
    );
    if !journal.stuck.is_empty() {
        object.insert(
            "stuck".to_owned(),
            Value::Array(journal.stuck.iter().cloned().map(Value::String).collect()),
        );
    }
    object.insert("next".to_owned(), json!(journal.next));
    let Ok(text) = blazingly_json::to_string(&Value::Object(object)) else {
        return;
    };
    let temporary = dir.join("refactor-journal.json.tmp");
    if std::fs::write(&temporary, text).is_err() {
        return;
    }
    let destination = journal_path(root);
    if std::fs::rename(&temporary, &destination).is_err() {
        let _ = std::fs::remove_file(&destination);
        let _ = std::fs::rename(&temporary, &destination);
    }
}

/// Records a successful apply. `dirs` are repository-relative parents created for it.
pub(super) fn note_apply(root: &Path, undo_id: &str, dirs: &[String]) {
    let mut journal = load(root);
    journal.undos.retain(|id| id != undo_id);
    journal.undos.push(undo_id.to_owned());
    if dirs.is_empty() {
        journal.dirs.remove(undo_id);
    } else {
        journal.dirs.insert(undo_id.to_owned(), dirs.to_vec());
    }
    store(root, &journal);
}

/// Every apply the journal records, oldest first.
pub(super) fn recorded_undos(root: &Path) -> Vec<String> {
    load(root).undos
}

/// Drops one apply from the journal and its content ledger — its receipt was consumed,
/// discarded or evicted — and returns the directories it created, as the journal or the ledger
/// recorded them.
pub(super) fn forget_undo(root: &Path, undo_id: &str) -> Vec<String> {
    let mut journal = load(root);
    journal.undos.retain(|id| id != undo_id);
    journal.spent.retain(|id| id != undo_id);
    journal.stuck.retain(|id| id != undo_id);
    let mut dirs = journal.dirs.remove(undo_id).unwrap_or_default();
    if let Some(manifest) = ledger(root, undo_id) {
        dirs.extend(strings(&manifest, "createdDirectories"));
        dirs.sort();
        dirs.dedup();
    }
    store(root, &journal);
    drop_ledger(root, undo_id);
    dirs
}

/// Records that an apply's changes were undone by content while its receipt stayed: it is never
/// rolled back again, and it is the first receipt evicted.
pub(super) fn mark_spent(root: &Path, undo_id: &str) {
    let mut journal = load(root);
    if !journal.spent.iter().any(|id| id == undo_id) {
        journal.spent.push(undo_id.to_owned());
    }
    store(root, &journal);
}

/// Records that weavatrix-worktree refused to discard a receipt that was to be evicted: it is
/// not counted on to make room again.
pub(super) fn mark_stuck(root: &Path, undo_id: &str) {
    let mut journal = load(root);
    if !journal.stuck.iter().any(|id| id == undo_id) {
        journal.stuck.push(undo_id.to_owned());
    }
    store(root, &journal);
}

/// The age order of the retained applies, as far as it can be proven.
#[derive(Debug)]
pub(super) struct ApplyOrder {
    /// Retained receipts whose changes were already undone by content.
    pub(super) spent: Vec<String>,
    /// Retained receipts weavatrix-worktree refused to discard before: evicting them is tried,
    /// but never counted on.
    pub(super) stuck: Vec<String>,
    /// Retained applies whose place is proven, oldest first.
    pub(super) ordered: Vec<String>,
    /// Retained applies whose place is not: no content ledger dates them and the apply-order
    /// file does not name them.
    pub(super) unordered: Vec<String>,
    /// Whether the apply-order file could be read.
    pub(super) journal: JournalState,
}

impl ApplyOrder {
    /// The apply to roll back: the newest whose place is proven. An apply of unknown age could
    /// be newer than all of them, so none is chosen while one exists — even when the apply-order
    /// file is readable: this crate records an apply's place and ledger before its commit, so a
    /// retained apply neither of them names was not made through it, and the file alone cannot
    /// say whether it came before or after the applies it records.
    pub(super) fn latest(&self) -> Option<&String> {
        if self.unordered.is_empty() {
            self.ordered.last()
        } else {
            None
        }
    }

    /// The receipts that may be evicted, first to last: spent ones, then the oldest proven.
    pub(super) fn evictable(&self) -> Vec<String> {
        let mut evictable = self.spent.clone();
        if self.unordered.is_empty() {
            evictable.extend(self.ordered.iter().cloned());
        }
        evictable
    }

    /// The receipts whose eviction can be counted on to make room, oldest first: the live ones
    /// whose age is proven and that weavatrix-worktree has not refused to discard. A spent
    /// receipt is spent because its discard was refused once already.
    pub(super) fn freeable(&self) -> Vec<String> {
        self.evictable()
            .into_iter()
            .filter(|id| !self.spent.contains(id) && !self.stuck.contains(id))
            .collect()
    }
}

/// Orders the retained receipts `receipt_ids`.
///
/// The content ledgers' sequence numbers decide when every retained apply has one; they survive
/// a lost or damaged `refactor-journal.json`. Otherwise the journal's order decides for the
/// applies it records, and one neither names is unordered. A single retained apply is its own
/// order. Spent receipts take no place.
pub(super) fn apply_order(root: &Path, receipt_ids: &[String]) -> ApplyOrder {
    let (journal, state) = load_state(root);
    let sequences = ledgers(root)
        .into_iter()
        .filter_map(|(id, manifest)| Some((id, manifest.get("sequence")?.as_u64()?)))
        .collect::<BTreeMap<_, _>>();
    let (spent, live): (Vec<String>, Vec<String>) = receipt_ids
        .iter()
        .cloned()
        .partition(|id| journal.spent.contains(id));
    let (ordered, unordered) = if live.len() <= 1 {
        (live, Vec::new())
    } else if live.iter().all(|id| sequences.contains_key(id)) {
        let mut ordered = live;
        ordered.sort_by_key(|id| sequences.get(id).copied().unwrap_or(0));
        (ordered, Vec::new())
    } else if state == JournalState::Present {
        let ordered = journal
            .undos
            .iter()
            .filter(|id| live.contains(id))
            .cloned()
            .collect::<Vec<_>>();
        let unordered = live
            .into_iter()
            .filter(|id| !ordered.contains(id))
            .collect();
        (ordered, unordered)
    } else {
        let (mut dated, undated): (Vec<String>, Vec<String>) =
            live.into_iter().partition(|id| sequences.contains_key(id));
        dated.sort_by_key(|id| sequences.get(id).copied().unwrap_or(0));
        (dated, undated)
    };
    let stuck = receipt_ids
        .iter()
        .filter(|id| journal.stuck.contains(id))
        .cloned()
        .collect();
    ApplyOrder {
        spent,
        stuck,
        ordered,
        unordered,
        journal: state,
    }
}

/// Writes `refactor-journal.json` again from a proven order when it was lost or damaged: the
/// order, and the directories each apply's ledger says it created. Returns whether it did.
pub(super) fn rebuild(root: &Path, order: &ApplyOrder) -> bool {
    if order.journal == JournalState::Present || !order.unordered.is_empty() {
        return false;
    }
    let mut journal = Journal::empty();
    journal.next = next_sequence(root);
    journal.spent.clone_from(&order.spent);
    for id in &order.ordered {
        journal.undos.push(id.clone());
        let dirs = ledger(root, id)
            .map(|manifest| strings(&manifest, "createdDirectories"))
            .unwrap_or_default();
        if !dirs.is_empty() {
            journal.dirs.insert(id.clone(), dirs);
        }
    }
    store(root, &journal);
    true
}

/// Removes the content ledgers of applies no longer retained.
pub(super) fn drop_stale_ledgers(root: &Path, receipt_ids: &[String]) {
    for (id, _) in ledgers(root) {
        if !receipt_ids.contains(&id) {
            drop_ledger(root, &id);
        }
    }
}

/// Removes directories this crate created, deepest first, and only while they are empty.
pub(super) fn prune_empty(root: &Path, relative_dirs: &[String]) {
    let mut dirs: Vec<&String> = relative_dirs.iter().collect();
    dirs.sort_by_key(|path| {
        std::cmp::Reverse(
            path.bytes()
                .filter(|byte| *byte == b'/' || *byte == b'\\')
                .count(),
        )
    });
    for relative in dirs {
        let Some(path) = confined(root, relative) else {
            continue;
        };
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let Ok(mut entries) = std::fs::read_dir(&path) else {
            continue;
        };
        if entries.next().is_none() {
            let _ = std::fs::remove_dir(&path);
        }
    }
}

fn confined(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty() {
        return None;
    }
    let path = Path::new(relative);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    Some(root.join(path))
}

fn busy(reason: impl Into<String>) -> Value {
    json!({
        "status": "REPO_BUSY",
        "reason": reason.into(),
    })
}

/// The repository lock for one call.
///
/// Readers of this repository share it. A writer of this repository takes it alone, so a
/// second process cannot observe a file halfway through an apply. Any other repository,
/// including a parent, a child, or a sibling, takes its own lock and runs at the same time.
/// The same thread can take this lock again: the host holds it across the graph refresh,
/// and the write then takes it before spending a confirm token. A crash closes the handle
/// and releases the lock. The file itself stays.
///
/// The guard stays on the thread that took it. Sending it elsewhere would drop the wrong
/// thread-local and leave the file locked.
#[must_use]
pub(super) struct RepoLock {
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub(super) fn acquire(root: &Path, exclusive: bool) -> Result<RepoLock, Value> {
    let root = canonical_root(root)?;
    if let Some(answer) = reenter(&root, exclusive) {
        return answer;
    }
    let file = open_lock(&root)?;
    lock_handle(&file, exclusive)?;
    HELD.with(|slot| {
        *slot.borrow_mut() = Some(HeldLock {
            root,
            exclusive,
            depth: 1,
            file: Some(file),
        });
    });
    Ok(RepoLock {
        _thread: std::marker::PhantomData,
    })
}

impl Drop for RepoLock {
    fn drop(&mut self) {
        HELD.with(|slot| {
            let mut held = slot.borrow_mut();
            let Some(state) = held.as_mut() else {
                return;
            };
            state.depth = state.depth.saturating_sub(1);
            if state.depth == 0 {
                if let Some(file) = state.file.take() {
                    let _ = file.unlock();
                }
                *held = None;
            }
        });
    }
}

fn reenter(root: &Path, exclusive: bool) -> Option<Result<RepoLock, Value>> {
    HELD.with(|slot| {
        let mut held = slot.borrow_mut();
        let state = held.as_mut()?;
        if state.root != root {
            return Some(Err(busy("this thread is already using another repository")));
        }
        if exclusive && !state.exclusive {
            return Some(Err(busy(
                "a read of this repository is already in progress on this thread",
            )));
        }
        state.depth += 1;
        Some(Ok(RepoLock {
            _thread: std::marker::PhantomData,
        }))
    })
}

fn canonical_root(root: &Path) -> Result<PathBuf, Value> {
    root.canonicalize()
        .map_err(|_| busy(format!("repository {} is not a directory", root.display())))
}

fn open_lock(root: &Path) -> Result<File, Value> {
    let dir = control_dir(root);
    if linked(&dir) {
        return Err(busy("the repository control directory is a symbolic link"));
    }
    if let Err(error) = ensure_control_dir(root) {
        return Err(busy(format!("the repository could not be locked: {error}")));
    }
    let path = dir.join(LOCK_NAME);
    if linked(&path) {
        return Err(busy("the repository lock is a symbolic link"));
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| busy(format!("the repository could not be locked: {error}")))
}

fn lock_handle(file: &File, exclusive: bool) -> Result<(), Value> {
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match result {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(busy(if exclusive {
            "another process is reading or writing this repository"
        } else {
            "another process is writing this repository"
        })),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(busy(format!("the repository could not be locked: {error}")))
        }
    }
}

fn linked(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
}

#[cfg(test)]
mod tests {
    use super::{
        JournalState, acquire, apply_order, forget_undo, note_apply, prune_empty, rebuild,
        store_ledger,
    };

    fn latest_undo(root: &std::path::Path, receipts: &[String]) -> Option<String> {
        apply_order(root, receipts).latest().cloned()
    }

    fn ledger_with(root: &std::path::Path, id: &str, sequence: u64) {
        store_ledger(
            root,
            id,
            &blazingly_json::json!({"sequence": sequence, "createdDirectories": ["made"]}),
            &[],
        )
        .expect("ledger");
    }

    #[test]
    fn ledgers_order_the_applies_when_the_journal_is_lost_or_damaged() {
        let root = root("ledger-order");
        let (first, second, third) = ("c".repeat(32), "a".repeat(32), "b".repeat(32));
        ledger_with(&root, &first, 0);
        ledger_with(&root, &second, 1);
        ledger_with(&root, &third, 2);
        let receipts = vec![second.clone(), third.clone(), first.clone()];
        let journal = root.join(".weavatrix/refactor-journal.json");
        for damage in [None, Some("{not json")] {
            let _ = std::fs::remove_file(&journal);
            if let Some(text) = damage {
                std::fs::write(&journal, text).expect("damaged journal");
            }
            let order = apply_order(&root, &receipts);
            assert_ne!(order.journal, JournalState::Present);
            assert_eq!(
                order.ordered,
                vec![first.clone(), second.clone(), third.clone()]
            );
            assert_eq!(order.latest(), Some(&third));
            assert_eq!(order.evictable().first(), Some(&first));
        }
        assert!(rebuild(&root, &apply_order(&root, &receipts)));
        let rebuilt = apply_order(&root, &receipts[..2]);
        assert_eq!(rebuilt.journal, JournalState::Present);
        assert_eq!(forget_undo(&root, &third), vec!["made".to_owned()]);
    }

    #[test]
    fn an_undated_apply_without_a_journal_leaves_no_apply_provably_newest() {
        let root = root("undated");
        let (dated, undated) = ("d".repeat(32), "e".repeat(32));
        ledger_with(&root, &dated, 3);
        let order = apply_order(&root, &[dated.clone(), undated.clone()]);
        assert_eq!(order.journal, JournalState::Missing);
        assert_eq!(order.unordered, vec![undated]);
        assert!(order.latest().is_none());
        assert!(order.evictable().is_empty());
    }

    fn root(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("wvxr-journal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("root");
        path
    }

    #[test]
    fn the_newest_recorded_apply_wins_over_lexicographic_order() {
        let root = root("order");
        let older = "f".repeat(32);
        let newer = "0".repeat(32);
        note_apply(&root, &older, &[]);
        note_apply(&root, &newer, &["src/deep".to_owned()]);
        let receipts = vec![older.clone(), newer.clone()];
        assert_eq!(
            latest_undo(&root, &receipts).as_deref(),
            Some(newer.as_str())
        );
        let dirs = forget_undo(&root, &newer);
        assert_eq!(dirs, vec!["src/deep".to_owned()]);
        // Its receipt went with it.
        assert_eq!(
            latest_undo(&root, &receipts[..1]).as_deref(),
            Some(older.as_str())
        );
    }

    #[test]
    fn a_ledger_lives_only_under_its_validated_undo_id_and_goes_with_it() {
        use super::{ledger, ledger_blob, next_sequence};
        let root = root("ledger");
        let id = "a".repeat(32);
        let manifest = blazingly_json::json!({"sequence": 4});
        assert!(store_ledger(&root, "../escape", &manifest, &[]).is_err());
        assert!(store_ledger(&root, &id, &manifest, &[("../x".to_owned(), Vec::new())]).is_err());
        store_ledger(
            &root,
            &id,
            &manifest,
            &[("0.before".to_owned(), b"x".to_vec())],
        )
        .expect("ledger");
        assert_eq!(ledger_blob(&root, &id, "0.before"), Some(b"x".to_vec()));
        assert_eq!(ledger_blob(&root, &id, "../refactor-journal.json"), None);
        assert_eq!(next_sequence(&root), 5);
        note_apply(&root, &id, &[]);
        forget_undo(&root, &id);
        assert!(ledger(&root, &id).is_none());
        assert!(!root.join(".weavatrix/refactor-ledger").join(&id).exists());
        let ignore = std::fs::read_to_string(root.join(".weavatrix/.gitignore")).expect("ignore");
        assert!(ignore.contains("/refactor-ledger/") && !ignore.contains("\n*\n"));
    }

    /// The apply-order file alone never places a receipt it does not name: such a receipt could
    /// be newer than every apply it records.
    #[test]
    fn a_receipt_the_journal_does_not_name_leaves_no_apply_provably_newest() {
        let root = root("unrecorded");
        let (recorded, unrecorded) = ("1".repeat(32), "2".repeat(32));
        note_apply(&root, &recorded, &[]);
        let order = apply_order(&root, &[recorded, unrecorded.clone()]);
        assert_eq!(order.journal, JournalState::Present);
        assert_eq!(order.unordered, vec![unrecorded]);
        assert!(order.latest().is_none());
        assert!(order.evictable().is_empty());
    }

    #[test]
    fn one_unrecorded_receipt_is_still_the_one_to_roll_back() {
        let root = root("single");
        let only = vec!["a".repeat(32)];
        assert_eq!(latest_undo(&root, &only), Some(only[0].clone()));
        assert!(latest_undo(&root, &["a".repeat(32), "b".repeat(32)]).is_none());
    }

    #[test]
    fn empty_created_directories_are_removed_deepest_first() {
        let root = root("dirs");
        std::fs::create_dir_all(root.join("src/deep")).expect("dirs");
        std::fs::write(root.join("src/keep.txt"), "x").expect("file");
        prune_empty(&root, &["src".to_owned(), "src/deep".to_owned()]);
        assert!(!root.join("src/deep").exists());
        assert!(root.join("src/keep.txt").exists());
    }

    /// The guard cannot cross a thread. The probe drops it where it was taken.
    fn other_thread(root: &std::path::Path, exclusive: bool) -> String {
        let root = root.to_path_buf();
        std::thread::spawn(move || match acquire(&root, exclusive) {
            Ok(lock) => {
                drop(lock);
                "ok".to_owned()
            }
            Err(refusal) => refusal
                .get("status")
                .and_then(blazingly_json::Value::as_str)
                .unwrap_or("other")
                .to_owned(),
        })
        .join()
        .expect("probe")
    }

    #[test]
    fn a_held_lock_refuses_a_second_writer_and_releases_on_drop() {
        let root = root("lock");
        let first = acquire(&root, true).expect("first");
        assert_eq!(other_thread(&root, true), "REPO_BUSY");
        drop(first);
        assert_eq!(other_thread(&root, true), "ok");
    }

    #[test]
    fn readers_share_a_repository_and_exclude_a_writer() {
        let root = root("readers");
        let first = acquire(&root, false).expect("reader");
        assert_eq!(other_thread(&root, false), "ok");
        assert_eq!(other_thread(&root, true), "REPO_BUSY");
        drop(first);
        assert_eq!(other_thread(&root, true), "ok");
    }

    #[test]
    fn a_lock_taken_by_this_thread_can_be_taken_again() {
        let root = root("reenter");
        let outer = acquire(&root, true).expect("outer");
        let inner = acquire(&root, false).expect("covered read");
        assert_eq!(other_thread(&root, false), "REPO_BUSY");
        drop(inner);
        assert_eq!(other_thread(&root, true), "REPO_BUSY");
        drop(outer);
        assert_eq!(other_thread(&root, false), "ok");
    }

    fn nested(parent: &std::path::Path, name: &str) -> std::path::PathBuf {
        let path = parent.join(name);
        std::fs::create_dir_all(&path).expect("nested directory");
        path
    }

    #[test]
    fn one_hundred_repositories_lock_together() {
        let parent = root("hundred");
        let mut paths = vec![parent.clone()];
        for index in 0..99 {
            paths.push(nested(&parent, &format!("repo-{index}")));
        }
        let ready = std::sync::Arc::new(std::sync::Barrier::new(paths.len()));
        let mut handles = Vec::new();
        for path in paths {
            let ready = std::sync::Arc::clone(&ready);
            handles.push(std::thread::spawn(move || {
                let lock = acquire(&path, true);
                let status = lock.is_ok();
                ready.wait();
                drop(lock);
                status
            }));
        }
        for handle in handles {
            assert!(handle.join().expect("worker"));
        }
        let lock_file = parent.join(".weavatrix").join("refactor-write.lock");
        assert!(lock_file.is_file());
        assert_eq!(
            std::fs::metadata(&lock_file).expect("lock metadata").len(),
            0
        );
    }
}
