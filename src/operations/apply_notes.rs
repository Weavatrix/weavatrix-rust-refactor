//! What a plan says it left open, carried from the plan to the agent through preview and apply.
//!
//! A planner that could not prove every reference marks its plan `PARTIAL` and lists the
//! references it left open. An agent that reads only the apply answer must still see that: an
//! `APPLIED` that reads like a complete change is the most expensive kind of wrong. So preview
//! and apply repeat the plan's completeness, a count and a capped list of its uncertain
//! references, and its warnings. A claim the plan contradicts itself on is reported at the
//! weaker reading, with a warning saying why.
//!
//! None of this is part of what gets written, so none of it takes part in the confirmation
//! token's fingerprint: the token stores the notes beside the plan for a token-only apply.

use blazingly_json::{Value, json};

/// How many uncertain references an answer lists; `uncertainReferenceCount` has them all.
pub(super) const UNCERTAIN_LISTED: usize = 20;

/// The envelope members a plan carries its notes in.
const NOTE_KEYS: [&str; 4] = [
    "completeness",
    "uncertainReferences",
    "uncertainReferenceCount",
    "warnings",
];

/// A plan's completeness, uncertain references and warnings, as read from its envelope.
pub(super) struct PlanNotes {
    completeness: Option<&'static str>,
    uncertain: Vec<Value>,
    /// How many uncertain references the planner found; at least `uncertain.len()`.
    uncertain_total: usize,
    warnings: Vec<String>,
}

impl PlanNotes {
    /// The note members of an envelope, copied verbatim, for storing beside a token.
    pub(super) fn carried(plan: &Value) -> Value {
        let mut carried = json!({});
        if let Some(object) = carried.as_object_mut() {
            for key in NOTE_KEYS {
                if let Some(value) = plan.get(key) {
                    object.insert(key.to_owned(), value.clone());
                }
            }
        }
        carried
    }

    /// Reads the notes of an envelope (or of [`Self::carried`]). Never refuses: a malformed note
    /// is reported as a warning and read at its weakest meaning.
    pub(super) fn read(plan: &Value) -> Self {
        let mut warnings = match plan.get("warnings") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(entries)) => entries.iter().map(text_of).collect(),
            Some(other) => vec![text_of(other)],
        };
        let uncertain = match plan.get("uncertainReferences") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(entries)) => entries.clone(),
            Some(other) => {
                warnings.push(
                    "the plan's uncertainReferences is not a list; it is reported as one \
                     uncertain reference"
                        .to_owned(),
                );
                vec![other.clone()]
            }
        };
        let declared_total = plan
            .get("uncertainReferenceCount")
            .and_then(Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(0);
        let uncertain_total = declared_total.max(uncertain.len());
        let completeness = completeness(plan.get("completeness"), uncertain_total, &mut warnings);
        Self {
            completeness,
            uncertain,
            uncertain_total,
            warnings,
        }
    }

    /// Whether the plan is known to leave something open.
    pub(super) fn partial(&self) -> bool {
        self.completeness == Some("PARTIAL")
    }

    /// A preview's `next`: a `PARTIAL` plan first says what applying it leaves open, naming only
    /// the notes it carries — uncertain references, warnings, or both.
    pub(super) fn preview_next(&self, next: &str) -> String {
        if !self.partial() {
            return next.to_owned();
        }
        let open = match (self.uncertain_total > 0, !self.warnings.is_empty()) {
            (true, true) => "its uncertainReferences and what its warnings name",
            (true, false) => "its uncertainReferences",
            (false, true) => "what its warnings name",
            (false, false) => "what it does not say",
        };
        format!("the plan is PARTIAL: applying it leaves {open} open. To apply anyway, {next}")
    }

    /// An apply's `next`: after a `PARTIAL` plan, what it left as it was, then `next`.
    pub(super) fn applied_next(&self, next: &str) -> String {
        if !self.partial() {
            return next.to_owned();
        }
        let left = if self.uncertain_total > 0 {
            "the uncertainReferences it lists were not changed and may still need it"
        } else if self.warnings.is_empty() {
            "it did not say what it left open"
        } else {
            "what its warnings name is still open"
        };
        format!("the plan was PARTIAL: {left}; build and test. {next}")
            .trim_end()
            .to_owned()
    }

    /// Writes the notes into an answer: `completeness`, `uncertainReferences` (capped),
    /// `uncertainReferenceCount`, `uncertainReferencesTruncated`, and `warnings` — the plan's
    /// own first, then `own`, which are the applier's.
    pub(super) fn record(&self, answer: &mut Value, own: Vec<String>) {
        let Some(object) = answer.as_object_mut() else {
            return;
        };
        if let Some(completeness) = self.completeness {
            object.insert("completeness".to_owned(), completeness.into());
        }
        if self.uncertain_total > 0 {
            let listed = self
                .uncertain
                .iter()
                .take(UNCERTAIN_LISTED)
                .cloned()
                .collect::<Vec<_>>();
            let truncated = listed.len() < self.uncertain_total;
            object.insert("uncertainReferences".to_owned(), Value::Array(listed));
            object.insert(
                "uncertainReferenceCount".to_owned(),
                json!(self.uncertain_total),
            );
            object.insert("uncertainReferencesTruncated".to_owned(), truncated.into());
        }
        let mut warnings = self.warnings.clone();
        warnings.extend(own);
        if !warnings.is_empty() {
            object.insert(
                "warnings".to_owned(),
                Value::Array(warnings.into_iter().map(Value::from).collect()),
            );
        }
    }
}

fn text_of(value: &Value) -> String {
    value.as_str().map_or_else(
        || blazingly_json::to_string(value).unwrap_or_default(),
        str::to_owned,
    )
}

/// The completeness to report, downgraded to `PARTIAL` when the plan contradicts it or names
/// something other than `COMPLETE` or `PARTIAL`.
fn completeness(
    declared: Option<&Value>,
    uncertain: usize,
    warnings: &mut Vec<String>,
) -> Option<&'static str> {
    match declared.and_then(Value::as_str) {
        Some("PARTIAL") => Some("PARTIAL"),
        Some("COMPLETE") if uncertain == 0 => Some("COMPLETE"),
        Some("COMPLETE") => {
            warnings.push(format!(
                "the plan claims COMPLETE but lists {uncertain} uncertain reference(s); it is \
                 reported as PARTIAL"
            ));
            Some("PARTIAL")
        }
        Some(other) => {
            warnings.push(format!(
                "the plan declares completeness {other:?}, which is neither COMPLETE nor \
                 PARTIAL; it is reported as PARTIAL"
            ));
            Some("PARTIAL")
        }
        None => match declared {
            Some(Value::Null) | None if uncertain == 0 => None,
            Some(Value::Null) | None => {
                warnings.push(format!(
                    "the plan declares no completeness but lists {uncertain} uncertain \
                     reference(s); it is reported as PARTIAL"
                ));
                Some("PARTIAL")
            }
            Some(other) => {
                warnings.push(format!(
                    "the plan declares completeness {}, which is neither COMPLETE nor \
                     PARTIAL; it is reported as PARTIAL",
                    text_of(other)
                ));
                Some("PARTIAL")
            }
        },
    }
}

/// Copies a planner's completeness, uncertain references and warnings into the edit plan its
/// answer carries, where the plan does not already say them.
///
/// The plan is what an agent hands to `apply_edit_plan`; notes left beside it in the planner's
/// answer never reach the applier, which then cannot repeat them. The uncertain list is capped
/// here as it is in an apply answer, with the full count beside it: the larger of the list's
/// length and the count the planner declared (`uncertainCount` or `uncertainReferenceCount`),
/// since a planner's own list is often capped already.
pub(super) fn stamp_into_plan(answer: &mut Value) {
    let Some(object) = answer.as_object_mut() else {
        return;
    };
    let completeness = object
        .get("completeness")
        .filter(|value| value.is_string())
        .cloned();
    let uncertain = object
        .get("uncertainReferences")
        .or_else(|| object.get("uncertain"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let declared = ["uncertainCount", "uncertainReferenceCount"]
        .iter()
        .filter_map(|key| object.get(*key).and_then(Value::as_u64))
        .filter_map(|count| usize::try_from(count).ok())
        .max()
        .unwrap_or(0);
    let total = uncertain.len().max(declared);
    let warnings = object
        .get("warnings")
        .filter(|value| value.is_array())
        .cloned();
    let Some(plan) = object.get_mut("plan").and_then(Value::as_object_mut) else {
        return;
    };
    if plan.get("schemaVersion").and_then(Value::as_str) != Some("weavatrix.edit-plan.v1") {
        return;
    }
    if let Some(completeness) = completeness
        && !plan.contains_key("completeness")
    {
        plan.insert("completeness".to_owned(), completeness);
    }
    if total > 0 && !plan.contains_key("uncertainReferences") {
        plan.insert(
            "uncertainReferences".to_owned(),
            Value::Array(uncertain.into_iter().take(UNCERTAIN_LISTED).collect()),
        );
    }
    let listed = plan
        .get("uncertainReferences")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if total > listed && !plan.contains_key("uncertainReferenceCount") {
        plan.insert("uncertainReferenceCount".to_owned(), json!(total));
    }
    if let Some(warnings) = warnings
        && warnings
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty())
        && !plan.contains_key("warnings")
    {
        plan.insert("warnings".to_owned(), warnings);
    }
}

/// Stores the notes a planner's answer stamped into its plan beside the confirmation that
/// answer carries, when the planner previewed its own plan and issued the token itself.
///
/// The planner issues its token before it has finished its answer, so the token knew nothing
/// of the plan being `PARTIAL`; an agent that then applies with the token alone — through
/// `apply_edit_plan` or the planner's own apply mode — must still be told.
pub(super) fn attach_to_token(answer: &Value, tokens: &crate::token::TokenStore) {
    let (Some(token), Some(plan)) = (
        answer.get("confirmToken").and_then(Value::as_str),
        answer.get("plan"),
    ) else {
        return;
    };
    let carried = PlanNotes::carried(plan);
    if carried.as_object().is_some_and(|notes| !notes.is_empty()) {
        tokens.attach_notes(token, carried);
    }
}

/// Repeats the notes a confirmation was issued with on an `APPLIED` answer that a writer other
/// than `apply_edit_plan`'s produced and that does not say them yet. Its own warnings are kept,
/// after the plan's; a `PARTIAL` plan's `next` says so first.
pub(super) fn repeat_on_apply(answer: &mut Value, notes: &Value) {
    if notes.is_null()
        || answer.get("status").and_then(Value::as_str) != Some("APPLIED")
        || answer.get("completeness").is_some()
    {
        return;
    }
    let read = PlanNotes::read(notes);
    let own = match answer.get("warnings") {
        Some(Value::Array(entries)) => entries.iter().map(text_of).collect(),
        _ => Vec::new(),
    };
    read.record(answer, own);
    if read.partial()
        && let Some(object) = answer.as_object_mut()
    {
        let next = object
            .get("next")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        object.insert("next".to_owned(), read.applied_next(&next).into());
    }
}

#[cfg(test)]
mod tests {
    use super::{PlanNotes, UNCERTAIN_LISTED, repeat_on_apply, stamp_into_plan};
    use blazingly_json::{Value, json};

    fn recorded(plan: &Value) -> Value {
        let mut answer = json!({"status": "PREVIEW_OK"});
        PlanNotes::read(plan).record(&mut answer, vec!["own".to_owned()]);
        answer
    }

    #[test]
    fn a_plan_without_notes_adds_only_the_appliers_warnings() {
        let answer = recorded(&json!({}));
        assert!(answer.get("completeness").is_none());
        assert!(answer.get("uncertainReferences").is_none());
        assert_eq!(answer.get("warnings"), Some(&json!(["own"])));
    }

    #[test]
    fn uncertain_references_without_a_claim_make_the_plan_partial() {
        let answer = recorded(&json!({"uncertainReferences": [{"path": "a.rs"}]}));
        assert_eq!(answer.get("completeness"), Some(&json!("PARTIAL")));
        assert_eq!(answer.get("uncertainReferenceCount"), Some(&json!(1)));
    }

    #[test]
    fn a_declared_count_larger_than_the_list_is_kept() {
        let answer = recorded(&json!({
            "completeness": "PARTIAL",
            "uncertainReferences": [{"path": "a.rs"}],
            "uncertainReferenceCount": 70,
        }));
        assert_eq!(answer.get("uncertainReferenceCount"), Some(&json!(70)));
        assert_eq!(
            answer.get("uncertainReferencesTruncated"),
            Some(&json!(true))
        );
    }

    #[test]
    fn a_planner_answer_is_stamped_into_its_plan_without_overwriting() {
        let mut answer = json!({
            "status": "PLANNED",
            "completeness": "PARTIAL",
            "uncertain": (0..30).map(|line| json!({"line": line})).collect::<Vec<_>>(),
            "warnings": ["OCCURRENCE_COUNTED_WITHIN_FILE"],
            "plan": {"schemaVersion": "weavatrix.edit-plan.v1", "warnings": ["kept"]},
        });
        stamp_into_plan(&mut answer);
        let plan = answer.get("plan").expect("plan");
        assert_eq!(plan.get("completeness"), Some(&json!("PARTIAL")));
        assert_eq!(
            plan.get("uncertainReferences")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(UNCERTAIN_LISTED)
        );
        assert_eq!(plan.get("uncertainReferenceCount"), Some(&json!(30)));
        assert_eq!(plan.get("warnings"), Some(&json!(["kept"])));
    }

    #[test]
    fn a_planners_declared_count_wins_over_its_capped_list() {
        let mut answer = json!({
            "status": "PLANNED",
            "completeness": "PARTIAL",
            "uncertainReferences": (0..5).map(|line| json!({"line": line})).collect::<Vec<_>>(),
            "uncertainCount": 210,
            "plan": {"schemaVersion": "weavatrix.edit-plan.v1"},
        });
        stamp_into_plan(&mut answer);
        let plan = answer.get("plan").expect("plan");
        assert_eq!(plan.get("uncertainReferenceCount"), Some(&json!(210)));
        let recorded = recorded(plan);
        assert_eq!(recorded.get("uncertainReferenceCount"), Some(&json!(210)));
        assert_eq!(
            recorded.get("uncertainReferencesTruncated"),
            Some(&json!(true))
        );
    }

    #[test]
    fn an_apply_answer_without_notes_gets_the_tokens() {
        let mut applied = json!({"status": "APPLIED", "next": "undo with rollback_last_apply."});
        repeat_on_apply(
            &mut applied,
            &json!({"completeness": "PARTIAL", "uncertainReferences": [{"line": 1}],
                    "warnings": ["GRAPH_PROVEN_SITES_ONLY"]}),
        );
        assert_eq!(applied.get("completeness"), Some(&json!("PARTIAL")));
        assert_eq!(applied.get("uncertainReferenceCount"), Some(&json!(1)));
        assert!(
            applied
                .get("next")
                .and_then(Value::as_str)
                .is_some_and(|next| next.starts_with("the plan was PARTIAL"))
        );
        let mut refused = json!({"status": "STALE"});
        repeat_on_apply(&mut refused, &json!({"completeness": "PARTIAL"}));
        assert!(refused.get("completeness").is_none());
    }

    #[test]
    fn a_partial_plans_next_names_only_the_notes_it_carries() {
        let read = |plan: Value| PlanNotes::read(&plan);
        let warned = read(json!({"completeness": "PARTIAL",
                                 "warnings": ["SYNTAX_CHECK_LEXICAL_ONLY"]}));
        assert!(!warned.preview_next("go").contains("uncertainReferences"));
        assert!(warned.preview_next("go").contains("what its warnings name"));
        assert!(!warned.applied_next("go").contains("uncertainReferences"));
        let listed = read(json!({"completeness": "PARTIAL", "uncertainReferences": [{"line": 1}]}));
        assert!(
            listed
                .preview_next("go")
                .contains("leaves its uncertainReferences open")
        );
        assert!(
            listed
                .applied_next("go")
                .contains("the uncertainReferences it lists")
        );
        let both = read(
            json!({"completeness": "PARTIAL", "uncertainReferences": [{"line": 1}],
                               "warnings": ["SIGNATURE_CHANGED"]}),
        );
        assert!(
            both.preview_next("go")
                .contains("its uncertainReferences and what its warnings name")
        );
        let bare = read(json!({"completeness": "PARTIAL"}));
        assert!(!bare.preview_next("go").contains("uncertainReferences"));
        assert!(!bare.applied_next("go").contains("uncertainReferences"));
        let complete = read(json!({"completeness": "COMPLETE"}));
        assert_eq!(complete.preview_next("go"), "go");
        assert_eq!(complete.applied_next("go"), "go");
        let mut applied = json!({"status": "APPLIED", "next": "undo."});
        repeat_on_apply(
            &mut applied,
            &json!({"completeness": "PARTIAL", "warnings": ["SYNTAX_CHECK_LEXICAL_ONLY"]}),
        );
        let next = applied
            .get("next")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            next.starts_with("the plan was PARTIAL") && !next.contains("uncertainReferences"),
            "{next}"
        );
    }
}
