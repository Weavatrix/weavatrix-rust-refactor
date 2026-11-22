//! Building a `weavatrix.edit-plan.v1` envelope.
//!
//! Every planner emits the same shape, so it is built in one place. The alternative — each
//! engine assembling its own JSON — is how one of them ends up omitting a hash or spelling a
//! field differently, and the applier would refuse it long after the mistake was made.

use blazingly_json::{Value, json};
use std::collections::BTreeMap;

/// The hash the applier will re-check before writing.
#[must_use]
pub fn sha256_of(text: &str) -> String {
    weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string()
}

/// Accumulates files and their edits into one envelope.
pub struct PlanBuilder {
    operation: String,
    files: Vec<(String, String, Vec<Value>)>,
    index: BTreeMap<String, usize>,
    /// The file `edit` writes. Reopening a path selects it again.
    current: Option<usize>,
    renames: Vec<Value>,
    deletes: Vec<Value>,
    creates: Vec<Value>,
}

impl PlanBuilder {
    /// Starts a plan for one operation.
    #[must_use]
    pub fn new(operation: impl Into<String>) -> Self {
        Self {
            operation: operation.into(),
            files: Vec::new(),
            index: BTreeMap::new(),
            current: None,
            renames: Vec::new(),
            deletes: Vec::new(),
            creates: Vec::new(),
        }
    }

    /// Opens or reuses a file entry. Edits added after this land on it.
    ///
    /// Reusing keeps one entry per path: two entries for the same file would each carry the
    /// same "before" hash and the second would be applied to bytes the first already changed.
    #[must_use]
    pub fn file(mut self, path: &str, sha256: &str) -> Self {
        if let Some(&existing) = self.index.get(path) {
            self.current = Some(existing);
            return self;
        }
        self.index.insert(path.to_owned(), self.files.len());
        self.files
            .push((path.to_owned(), sha256.to_owned(), Vec::new()));
        self.current = Some(self.files.len() - 1);
        self
    }

    /// Records a filesystem rename. Text edits on `from` travel with the rename.
    #[must_use]
    pub fn rename(mut self, from: &str, to: &str, sha256: &str) -> Self {
        self.renames.push(json!({
            "from": from,
            "to": to,
            "sha256": sha256,
        }));
        self
    }

    /// Records a filesystem delete of one exact file.
    #[must_use]
    pub fn delete_path(mut self, path: &str, sha256: &str) -> Self {
        self.deletes.push(json!({"path": path, "sha256": sha256}));
        self
    }

    /// Records a new file with exactly `content` at a repository-relative `path`.
    ///
    /// The applier refuses the whole plan if `path` already exists or leaves the repository,
    /// creates missing parent directories, and `rollback_last_apply` deletes the file again.
    /// A file being created takes no text edits: its content is final here.
    #[must_use]
    pub fn create(mut self, path: &str, content: impl Into<String>) -> Self {
        self.creates
            .push(json!({"path": path, "content": content.into()}));
        self
    }

    /// Adds one byte-exact edit to the file opened last.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn edit(
        mut self,
        start_line: u32,
        start_char: u32,
        end_line: u32,
        end_char: u32,
        before: impl Into<String>,
        after: impl Into<String>,
        provenance: &str,
    ) -> Self {
        if let Some(current) = self.current {
            self.files[current].2.push(json!({
                "startLine": start_line,
                "startChar": start_char,
                "endLine": end_line,
                "endChar": end_char,
                "before": before.into(),
                "after": after.into(),
                "provenance": provenance,
            }));
        }
        self
    }

    /// Whether anything would actually be written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.renames.is_empty()
            && self.deletes.is_empty()
            && self.creates.is_empty()
            && self.files.iter().all(|(_, _, edits)| edits.is_empty())
    }

    /// Finishes the envelope.
    #[must_use]
    pub fn build(self) -> Value {
        let mut plan = json!({
            "schemaVersion": "weavatrix.edit-plan.v1",
            "operation": self.operation,
            "files": self.files.into_iter()
                .filter(|(_, _, edits)| !edits.is_empty())
                .map(|(path, sha256, edits)| json!({
                    "path": path,
                    "sha256": sha256,
                    "edits": edits,
                }))
                .collect::<Vec<_>>(),
        });
        if !self.renames.is_empty() {
            plan["renames"] = Value::Array(self.renames);
        }
        if !self.deletes.is_empty() {
            plan["deletes"] = Value::Array(self.deletes);
        }
        if !self.creates.is_empty() {
            plan["creates"] = Value::Array(self.creates);
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::{PlanBuilder, sha256_of};
    use blazingly_json::Value;

    #[test]
    fn the_envelope_carries_the_frozen_schema_version() {
        let plan = PlanBuilder::new("edit_symbol")
            .file("a.rs", &sha256_of("x"))
            .edit(1, 0, 1, 1, "x", "y", "EXTRACTED")
            .build();
        assert_eq!(
            plan.get("schemaVersion").and_then(Value::as_str),
            Some("weavatrix.edit-plan.v1")
        );
    }

    #[test]
    fn one_path_gets_one_file_entry_however_many_edits() {
        let plan = PlanBuilder::new("bulk_replace")
            .file("a.rs", &sha256_of("x"))
            .edit(1, 0, 1, 1, "x", "y", "LEXICAL_EXACT")
            .file("a.rs", &sha256_of("x"))
            .edit(2, 0, 2, 1, "x", "y", "LEXICAL_EXACT")
            .build();
        let files = plan.get("files").and_then(Value::as_array).expect("files");
        assert_eq!(
            files.len(),
            1,
            "a second entry would apply to already-edited bytes"
        );
        assert_eq!(
            files[0]
                .get("edits")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn a_file_with_no_edits_is_dropped_rather_than_shipped_empty() {
        let plan = PlanBuilder::new("bulk_replace")
            .file("untouched.rs", &sha256_of("x"))
            .build();
        assert_eq!(
            plan.get("files").and_then(Value::as_array).map(Vec::len),
            Some(0)
        );
    }

    #[test]
    fn emptiness_is_visible_before_building() {
        let empty = PlanBuilder::new("bulk_replace").file("a.rs", "hash");
        assert!(empty.is_empty());
        let filled = PlanBuilder::new("bulk_replace").file("a.rs", "hash").edit(
            1,
            0,
            1,
            1,
            "x",
            "y",
            "LEXICAL_EXACT",
        );
        assert!(!filled.is_empty());
    }

    #[test]
    fn a_create_is_carried_and_is_not_empty() {
        let builder = PlanBuilder::new("move_symbol").create("src/b.rs", "pub fn b() {}\n");
        assert!(!builder.is_empty());
        let plan = builder.build();
        assert_eq!(
            plan.get("creates")
                .and_then(Value::as_array)
                .and_then(|creates| creates.first())
                .and_then(|create| create.get("path"))
                .and_then(Value::as_str),
            Some("src/b.rs")
        );
    }

    #[test]
    fn the_hash_is_the_one_the_applier_recomputes() {
        // Same input, same digest as weavatrix-worktree computes when it re-reads the file.
        let text = "pub fn one() {}\n";
        assert_eq!(
            sha256_of(text),
            weavatrix_worktree::Sha256Hash::compute(text.as_bytes()).to_string()
        );
    }
}
