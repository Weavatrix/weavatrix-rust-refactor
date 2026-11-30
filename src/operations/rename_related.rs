//! Renaming several symbols as one transaction.
//!
//! The reason this is not a loop over `rename_symbol` is that the interesting cases only exist
//! between the renames. Two symbols given the same new name collide. Two renames landing on the
//! same identifier contradict each other. And a batch that half-applies leaves the tree in a
//! state no single rename would have produced, so any sub-rename that refuses stops all of them.
//!
//! Chains (`a -> b` while `b -> c`) and swaps (`a -> b` while `b -> a`) are *not* refused. Every
//! edit here is anchored to a position and carries its own `before`, so the whole batch is
//! applied simultaneously rather than in sequence: `b`'s sites become `c` and `a`'s become `b`,
//! with no cascade. That is almost certainly what was meant, but it is the opposite of what
//! running two renames back to back would do, so it is reported rather than left to be assumed.

use super::name_net::Completeness;
use super::rename_checks;
use super::rename_symbol::{Rename, Site, build_plan, conflict_answer, sites, warnings};
use crate::envelope::read_envelope;
use crate::token::TokenStore;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::RepositoryState;
use weavatrix_worktree::Worktree;

/// One requested rename, as the agent wrote it.
struct Request {
    symbol: String,
    new_name: String,
}

/// Reads and validates the `renames` array before any graph work happens.
fn requests(arguments: &Value) -> Result<Vec<Request>, Value> {
    let Some(entries) = arguments.get("renames").and_then(Value::as_array) else {
        return Err(super::invalid_args("rename_related_symbols", &["renames"]));
    };
    if entries.is_empty() || entries.len() > 50 {
        return Err(json!({
            "status": "INVALID_ARGS",
            "operation": "rename_related_symbols",
            "reason": format!(
                "renames must hold between 1 and 50 entries; {} were given",
                entries.len()
            ),
        }));
    }
    let mut requests = Vec::with_capacity(entries.len());
    for (position, entry) in entries.iter().enumerate() {
        let symbol = entry.get("symbol").and_then(Value::as_str);
        let new_name = entry.get("new_name").and_then(Value::as_str);
        let (Some(symbol), Some(new_name)) = (symbol, new_name) else {
            return Err(json!({
                "status": "INVALID_ARGS",
                "operation": "rename_related_symbols",
                "reason": format!("renames[{position}] needs both symbol and new_name"),
            }));
        };
        requests.push(Request {
            symbol: symbol.to_owned(),
            new_name: new_name.to_owned(),
        });
    }
    Ok(requests)
}

/// Two renames that would write different names over the same identifier.
///
/// This is the failure a batch exists to catch. Each rename is individually correct; together
/// they disagree about one position, and whichever the applier ordered last would silently win.
fn overlaps(renames: &[Rename]) -> Vec<Value> {
    let mut claimed: BTreeMap<(&str, Site), &str> = BTreeMap::new();
    let mut found = Vec::new();
    for rename in renames {
        for (path, (_, file_sites)) in &rename.files {
            for site in file_sites {
                if let Some(previous) = claimed.insert((path, *site), &rename.new_name)
                    && previous != rename.new_name
                {
                    found.push(json!({
                        "file": path,
                        "line": site.line,
                        "kind": "CONTESTED_SITE",
                        "reason": format!(
                            "two renames claim this identifier, one writing {previous:?} and one \
                             writing {:?}",
                            rename.new_name
                        ),
                    }));
                }
            }
        }
    }
    found
}

/// Renames whose target name is another rename's source, reported rather than refused.
fn chains(renames: &[Rename]) -> Vec<Value> {
    let sources: BTreeSet<&str> = renames.iter().map(|r| r.old_name.as_str()).collect();
    let mut found = Vec::new();
    for rename in renames {
        if !sources.contains(rename.new_name.as_str()) {
            continue;
        }
        let swap = renames
            .iter()
            .any(|other| other.old_name == rename.new_name && other.new_name == rename.old_name);
        found.push(json!({
            "kind": if swap { "SWAP" } else { "CHAIN" },
            "from": rename.old_name,
            "to": rename.new_name,
            "reason": "the target name is also being renamed; every edit is positional, so the \
                       batch applies simultaneously and this does not cascade",
        }));
    }
    found
}

/// The refusal of the whole batch for one sub-rename that cannot be planned, carrying its cause.
fn blocked(request: &Request, count: usize, cause: &Value) -> Value {
    json!({
        "status": "BLOCKED",
        "reason": format!(
            "{} could not be renamed, so none of the {count} renames were planned",
            request.symbol
        ),
        "failed": {"symbol": request.symbol, "newName": request.new_name},
        "cause": cause.clone(),
    })
}

/// A Rust trait method the batch renames whole — the trait's declaration and every
/// implementation, to one new name — has its `.name(..)` calls attributed once the whole batch
/// is known: every `fn` such a call could reach in the repository is renamed with it. The first
/// rename of each such trait method is planned again with its calls; the others keep theirs
/// out, so no call is edited twice.
fn attribute_trait_calls(
    state: &RepositoryState,
    requested: &[Request],
    renames: &mut [Rename],
) -> Result<(), Value> {
    let groups = renames
        .iter()
        .enumerate()
        .filter_map(|(index, rename)| {
            super::rename_calls::trait_group(state, rename, renames).map(|group| (index, group))
        })
        .collect::<Vec<_>>();
    let mut done = BTreeSet::new();
    for (index, group) in groups {
        let (Some(request), Some(rename)) = (requested.get(index), renames.get(index)) else {
            continue;
        };
        if !done.insert((rename.old_name.clone(), rename.new_name.clone())) {
            continue;
        }
        let found =
            super::rename_symbol::sites_in(state, &request.symbol, &request.new_name, Some(&group))
                .map_err(|refusal| blocked(request, requested.len(), &refusal))?;
        if let Some(slot) = renames.get_mut(index) {
            *slot = found;
        }
    }
    Ok(())
}

/// `rename_related_symbols`: one plan, one token, all or nothing.
pub(super) fn rename_related_symbols(
    state: &RepositoryState,
    tokens: &TokenStore,
    arguments: &Value,
    write_allowed: bool,
) -> Value {
    let requested = match requests(arguments) {
        Ok(requested) => requested,
        Err(refusal) => return refusal,
    };

    // Any sub-rename that refuses stops the batch, and its own refusal is carried out unchanged:
    // an agent that knows how to read NOT_FOUND from rename_symbol reads it here too.
    let mut renames = Vec::with_capacity(requested.len());
    for request in &requested {
        match sites(state, &request.symbol, &request.new_name) {
            Ok(found) => renames.push(found),
            Err(refusal) => return blocked(request, requested.len(), &refusal),
        }
    }
    if let Err(refusal) = attribute_trait_calls(state, &requested, &mut renames) {
        return refusal;
    }

    // Contradictions inside the batch, then clashes with what the tree already declares,
    // imports or binds around a call. A name another rename moves away is not in the way.
    let contested = overlaps(&renames);
    let colliding = rename_checks::conflicts(state, &renames);
    if !contested.is_empty() || !colliding.is_empty() {
        let mut answer =
            conflict_answer(&contested.into_iter().chain(colliding).collect::<Vec<_>>());
        if let Some(object) = answer.as_object_mut() {
            object.insert(
                "reason".to_owned(),
                Value::from(
                    "the requested renames contradict each other or the names already in the \
                     tree; nothing was planned",
                ),
            );
        }
        return answer;
    }

    let previewing = arguments.get("mode").and_then(Value::as_str) != Some("apply");
    if previewing {
        rename_checks::settle(state, &mut renames);
        // A method whose callers stay unproven is refused here exactly as rename_symbol refuses
        // it, so a batch never renames a declaration out from under its own call sites.
        for (rename, request) in renames.iter().zip(&requested) {
            if let Some(cause) = super::rename_calls::left_calls(state, rename, &renames)
                .or_else(|| rename_checks::left_unrenamed(rename, &renames))
            {
                return blocked(request, requested.len(), &cause);
            }
        }
    }
    let (uncertain, uncertain_count) = rename_checks::merged_uncertain(&renames);
    let (text, text_count) = rename_checks::merged_text(&renames);
    let batch = Batch {
        plan: build_plan("rename_related_symbols", &renames),
        uncertain,
        uncertain_count,
        text,
        text_count,
        completeness: renames
            .iter()
            .fold(Completeness::Complete, |batch, rename| {
                batch.and(rename.completeness)
            }),
        names: renames
            .iter()
            .map(|rename| json!({"from": rename.old_name, "to": rename.new_name}))
            .collect(),
        total: renames.iter().map(Rename::edits).sum(),
        ordering: chains(&renames),
        lexical: renames.iter().any(|rename| !rename.lexical.is_empty()),
    };

    if previewing {
        return preview(state.root(), tokens, &batch);
    }
    if !write_allowed {
        return json!({
            "status": "WRITE_GATE_CLOSED",
            "reason": "the server was started without source edits enabled",
        });
    }
    apply(state.root(), tokens, arguments, &batch)
}

/// Everything the batch resolved to, shared by the preview and the write.
///
/// Both halves report the same renames and the same count, so they read one value rather than
/// each rebuilding it — a preview that described a different batch than the apply wrote would be
/// the worst possible bug in a tool whose whole promise is that you confirm what you saw.
struct Batch {
    plan: Value,
    names: Vec<Value>,
    ordering: Vec<Value>,
    uncertain: Vec<Value>,
    uncertain_count: usize,
    /// String and comment text spelling an old name: reported, not edited, never open.
    text: Vec<Value>,
    text_count: usize,
    /// `COMPLETE` only when every rename is: each site backed, each net clear.
    completeness: Completeness,
    total: usize,
    /// Some call sites are proven by a method name nothing else carries.
    lexical: bool,
}

/// Verifies the batch against the working tree and issues the token that unlocks it.
fn preview(root: &std::path::Path, tokens: &TokenStore, batch: &Batch) -> Value {
    let envelope = match read_envelope(&batch.plan) {
        Ok(envelope) => envelope,
        Err(error) => return json!({"status": error.code, "reason": error.reason}),
    };
    let tree = match Worktree::open(root) {
        Ok(tree) => tree,
        Err(error) => {
            return json!({
                "status": "REPO_BUSY",
                "reason": format!("the repository could not be opened for writing: {error}"),
            });
        }
    };
    let dry_run = tree.dry_run(&envelope);
    if dry_run.is_ok()
        && let Some(refusal) = super::apply::syntax_preview_refusal(root, &envelope)
    {
        return refusal;
    }
    match dry_run {
        Ok(report) => {
            let (capacity, pending) = super::apply::store_outlook(root, &tree, &envelope);
            if let Some(refusal) = capacity
                .as_ref()
                .and_then(|outlook| outlook.refusal("PREVIEW_BLOCKED"))
            {
                return refusal;
            }
            let token = tokens.issue(&envelope, root);
            let mut answer = json!({
                "status": "PREVIEW_OK",
                "completeness": batch.completeness.as_str(),
                "backend": "graph+lexical",
                "renames": batch.names.clone(),
                "renamedEdits": batch.total,
                "files": report.files().iter()
                    .map(|file| file.path().to_owned())
                    .collect::<Vec<_>>(),
                "ordering": batch.ordering.clone(),
                "uncertainReferences": batch.uncertain.clone(),
                "uncertainCount": batch.uncertain_count,
                "textOccurrences": batch.text.clone(),
                "textOccurrenceCount": batch.text_count,
                "warnings": warnings(batch.completeness, batch.lexical),
                "plan": batch.plan.clone(),
                "confirmToken": token.value,
                "expiresAt": token.expires_at,
                "next": "call again with the identical renames, mode=\"apply\", and this \
                         confirm_token. The token is single-use and bound to this exact plan.",
            });
            super::apply::record_eviction(&mut answer, capacity.as_ref());
            if pending {
                super::apply::record_pending(root, &mut answer);
            }
            answer
        }
        Err(error) => json!({
            "status": "PREVIEW_BLOCKED",
            "reason": format!(
                "the plan does not match the working tree, so nothing can be applied. Preview \
                 again for a fresh plan: {error}"
            ),
        }),
    }
}

/// Writes the batch atomically, keeping the previous contents for `rollback_last_apply`.
///
/// The write goes through the same writer as `rename_symbol`'s and `apply_edit_plan`'s, so the
/// answer carries the same `syntaxGate`, line-ending report and notes of what the previewed
/// batch left open.
fn apply(root: &std::path::Path, tokens: &TokenStore, arguments: &Value, batch: &Batch) -> Value {
    let envelope = match read_envelope(&batch.plan) {
        Ok(envelope) => envelope,
        Err(error) => return json!({"status": error.code, "reason": error.reason}),
    };
    let presented = arguments.get("confirm_token").and_then(Value::as_str);
    let _lock = match super::journal::acquire(root, true) {
        Ok(lock) => lock,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = super::apply_paths::reserved(&envelope) {
        return refusal;
    }
    let tree = match super::apply::worktree(root) {
        Ok(tree) => tree,
        Err(refusal) => return refusal,
    };
    // An interrupted transaction is recovered before the token is spent.
    let recovered = match super::apply_recovery::before_write(root, &tree) {
        Ok(recovery) => recovery.map(|recovery| recovery.value),
        Err(refusal) => return refusal,
    };
    // What the preview said it left open rides beside its token; read before the token is spent.
    let previewed = tokens.notes(presented);
    // The token is bound to the plan, and the plan was just recomputed from the current graph.
    // A batch whose sites moved therefore fails here rather than writing something else.
    // The lock is already held, so a busy repository does not spend the token, and neither do
    // arguments that plan something else: the previewed batch can still be applied with it.
    if let Some(mut refusal) = tokens.consume_matching(presented, &envelope, root) {
        super::apply_recovery::attach(&mut refusal, recovered.as_ref());
        return refusal;
    }
    // The same writer as apply_edit_plan's: syntax gate, recovery, undo capacity, the apply order.
    let mut answer =
        super::apply::write_confirmed(root, &tree, &envelope, &previewed, recovered.as_ref());
    if answer.get("status").and_then(Value::as_str) == Some("APPLIED")
        && let Some(object) = answer.as_object_mut()
    {
        object.insert("renames".to_owned(), Value::Array(batch.names.clone()));
        object.insert("renamedEdits".to_owned(), json!(batch.total));
        let next = object
            .get("next")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        object.insert(
            "next".to_owned(),
            Value::from(format!(
                "every rename landed in one transaction; rollback_last_apply undoes all of them. \
                 {next}"
            )),
        );
    }
    answer
}
