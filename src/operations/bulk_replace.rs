//! Occurrence-selective replacement over the indexed files.
//!
//! Two stages on purpose. The first returns every code occurrence with a stable id and changes
//! nothing. Comments and strings are included only when `include_trivia` is set, so a replace
//! does not quietly edit a literal or a comment; code inside an interpolation (`${x}`,
//! `f"{x}"`, a Rust format capture in a format string) is code and is always included. In an
//! HTML, Vue or Svelte file the rendered text is text too: element text and plain attribute
//! values are skipped like strings, and only `<script>` blocks and template expressions
//! (`{{ x }}`, Svelte `{x}`, `:prop="x"`, `@click="f()"`, `on:click={f}`) are code. A doc test
//! is code that runs although it sits in a comment or a string: a match in the code of a Rust
//! doc comment's code block (`cargo test --doc`) or of a Python doctest example is listed as
//! code (`DOC_TEST`), and one the scan cannot tell — a doctest's expected output, say — keeps
//! the plan `PARTIAL`.
//! The second stage takes the ids the caller chose, or an exact count of everything, and only
//! then produces a plan.
//!
//! # What a plan claims
//!
//! `COMPLETE` means the plan edits every match of the pattern there is. Anything the scan saw
//! and did not plan keeps it `PARTIAL` and is reported by name:
//!
//! * a listing cut short by the batch cap — the plan carries the first batch, `remaining` says
//!   how many are left, and a call after the apply lists the next batch. When the replacement
//!   matches the pattern again, a new scan would list the edited sites too, so the batch ends at
//!   a file boundary and the rest is reached file by file; a single file over the cap is
//!   `BLOCKED` until the pattern stops matching its replacement;
//! * a match that covers code and also a string or comment (`let s = "a"; // b` for
//!   `let s = .*`), a `{name}` in a Rust string handed to a macro that may or may not format
//!   it, the name in a `{name}` field of a Python string that `.format(...)` fills, a match in
//!   a file the lexer could not read with confidence, and a match in a doc test that is not
//!   plainly its code — none is edited, and none is dropped silently;
//! * an indexed file that could not be read, and a file outside the index (`Cargo.toml`, a
//!   lock file, a source the indexer could not read) that matches.
//!
//! A plan of selected `occurrence_ids` follows the same rule: a listed match left out is the
//! caller's choice, but a match the scan saw and could not offer for choosing — any of the
//! above, or one past a capped listing — keeps it `PARTIAL`.
//!
//! Every edit is `LEXICAL_EXACT`: a match of the caller's pattern, classified as code (or, with
//! `include_trivia`, as text) by the lexer. That is the whole of what a text replacement claims,
//! so it does not hold `COMPLETE` back; whether the scan saw a match it did not plan does.
//!
//! The pattern runs over whole files, so it can match across lines; `^` and `$` anchor at every
//! line, as they did when the scan went line by line, and `s` lets `.` cross a line end.

mod classify;
mod doc_sites;
mod outside;
mod python_format;
mod rust_format;
mod sites;

use crate::operations::name_net::{Completeness, Provenance};
use crate::plan::PlanBuilder;
use blazingly_json::{Value, json};
use regex::{Regex, RegexBuilder};
use sites::{Found, Limits, Occurrence, Request};
use std::collections::BTreeSet;
use weavatrix_rust::RepositoryState;

const MAX_PATTERN_BYTES: usize = 1_000;

/// How many sites, files or names one report lists before it only counts.
const REPORT_CAP: usize = 40;

/// Compiles the caller's pattern, refusing anything the scanner could not run safely.
fn matcher(pattern: &str, literal: bool, flags: Option<&str>) -> Result<Regex, Value> {
    if pattern.is_empty() {
        return Err(invalid_pattern("pattern must not be empty"));
    }
    if pattern.len() > MAX_PATTERN_BYTES {
        return Err(invalid_pattern(format!(
            "pattern exceeds {MAX_PATTERN_BYTES} bytes"
        )));
    }
    let flags = flags.unwrap_or_default();
    // `g` is deliberately absent: every match is always collected, so accepting the flag would
    // imply a choice the caller does not have.
    if flags.chars().any(|flag| !"ims".contains(flag)) {
        return Err(invalid_pattern("flags may only contain i, m or s"));
    }
    let source = if literal {
        regex::escape(pattern)
    } else {
        pattern.to_owned()
    };
    // The scan is over whole files. `^` and `$` keep meaning "at a line" (`m` is implied), and
    // a CRLF line end is one line end.
    RegexBuilder::new(&source)
        .case_insensitive(flags.contains('i'))
        .multi_line(true)
        .crlf(true)
        .dot_matches_new_line(flags.contains('s'))
        .size_limit(1 << 20)
        .build()
        .map_err(|error| invalid_pattern(error.to_string()))
}

fn invalid_pattern(reason: impl Into<String>) -> Value {
    json!({"status": "INVALID_PATTERN", "reason": reason.into()})
}

/// Refuses a replacement that names a capture group the pattern does not define.
///
/// `$name` runs through every letter, digit and underscore after the `$`, so `$1_src` is the
/// group named `1_src`, not group 1 followed by `_src`. An undefined group expands to an empty
/// string, and a plan built from it would delete the text it was meant to rename.
fn check_template(regex: &Regex, template: &str) -> Result<(), Value> {
    let names = regex.capture_names().flatten().collect::<BTreeSet<_>>();
    let defined = |name: &str| match name.parse::<usize>() {
        Ok(index) => index < regex.captures_len(),
        Err(_) => names.contains(name),
    };
    let bytes = template.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            index += 1;
            continue;
        }
        let (name, next) = match bytes.get(index + 1) {
            Some(b'$') => (None, index + 2),
            // `${}` names the group "", which no pattern defines: it expands to nothing.
            Some(b'{') => template[index + 2..]
                .find('}')
                .map_or((None, index + 1), |close| {
                    (
                        Some(&template[index + 2..index + 2 + close]),
                        index + 3 + close,
                    )
                }),
            _ => {
                let length = bytes[index + 1..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
                    .count();
                let name = &template[index + 1..index + 1 + length];
                ((!name.is_empty()).then_some(name), index + 1 + length)
            }
        };
        if let Some(name) = name.filter(|name| !defined(name)) {
            return Err(unknown_group(name));
        }
        index = next.max(index + 1);
    }
    Ok(())
}

fn unknown_group(name: &str) -> Value {
    let digits = name.bytes().take_while(u8::is_ascii_digit).count();
    let advice = if name.is_empty() {
        "`${}` names no group; remove it".to_owned()
    } else if digits > 0 && digits < name.len() {
        format!(
            "write `${{{}}}{}` for group {} followed by text",
            &name[..digits],
            &name[digits..],
            &name[..digits]
        )
    } else {
        "brace a group name followed by text, as in `${1}_x`".to_owned()
    };
    json!({
        "status": "INVALID_PATTERN",
        "reason": format!(
            "the replacement refers to capture group `{name}`, which the pattern does not \
             define, so it would expand to an empty string. A name after `$` runs through every \
             letter, digit and underscore: {advice}, or `$$` for a literal dollar. Nothing was \
             planned."
        ),
        "replacement": name,
    })
}

/// `src\a.rs`, `./src/a.rs` and `/src/a.rs` all mean the graph's `src/a.rs`.
fn normalize_prefix(raw: &str) -> Option<String> {
    let slashed = raw.trim().replace('\\', "/");
    let mut prefix = slashed.as_str();
    loop {
        if let Some(rest) = prefix.strip_prefix("./") {
            prefix = rest;
        } else if let Some(rest) = prefix.strip_prefix('/') {
            prefix = rest;
        } else {
            break;
        }
    }
    (!prefix.is_empty() && prefix != ".").then(|| prefix.to_owned())
}

/// The caller's arguments, read and checked before anything is scanned.
struct Arguments {
    regex: Regex,
    expansion: String,
    prefix: Option<String>,
    include_trivia: bool,
}

impl Arguments {
    fn read(arguments: &Value) -> Result<Self, Value> {
        let Some(pattern) = arguments.get("pattern").and_then(Value::as_str) else {
            return Err(super::invalid_args("bulk_replace", &["pattern"]));
        };
        let Some(replacement) = arguments.get("replacement").and_then(Value::as_str) else {
            return Err(super::invalid_args("bulk_replace", &["replacement"]));
        };
        let literal = arguments
            .get("literal")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let regex = matcher(
            pattern,
            literal,
            arguments.get("flags").and_then(Value::as_str),
        )?;
        // In literal mode the replacement is text, not a template: `$1` in a name is a name.
        let expansion = if literal {
            replacement.replace('$', "$$")
        } else {
            check_template(&regex, replacement)?;
            replacement.to_owned()
        };
        Ok(Self {
            regex,
            expansion,
            prefix: arguments
                .get("path_prefix")
                .and_then(Value::as_str)
                .and_then(normalize_prefix),
            include_trivia: arguments
                .get("include_trivia")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

pub(super) fn bulk_replace(state: &RepositoryState, arguments: &Value) -> Value {
    let request = match Arguments::read(arguments) {
        Ok(request) => request,
        Err(refusal) => return refusal,
    };
    let files = sites::indexed_files(state);
    let prefix = request.prefix.as_deref();
    let mut found = sites::collect(
        state,
        &files,
        &Request {
            regex: &request.regex,
            replacement: &request.expansion,
            prefix,
            include_trivia: request.include_trivia,
            limits: Limits::applier(),
        },
    );
    let outside = outside::collect(state, &request.regex, prefix, &files);
    // When the replacement matches the pattern again, a fresh scan after the apply would list
    // the edited sites as the next batch. The batch then ends at a file boundary, so every file
    // past it holds only unedited sites; a single file over the cap cannot be batched at all.
    let rematches = found.capped()
        && found
            .occurrences
            .iter()
            .any(|occurrence| request.regex.is_match(&occurrence.after));
    let overflow = rematches && !found.close_at_file_boundary();
    let scan = Scan {
        found: &found,
        outside: &outside,
        prefix,
        rematches,
        overflow,
    };
    if found.total == 0 || found.occurrences.is_empty() {
        return scan.empty();
    }
    let selection = arguments.get("occurrence_ids").and_then(Value::as_array);
    let expected = arguments.get("expected_count").and_then(Value::as_u64);
    if selection.is_none() && expected.is_none() {
        return scan.preview();
    }
    scan.plan(selection, expected)
}

/// One finished scan, inside and outside the index.
struct Scan<'a> {
    found: &'a Found,
    outside: &'a outside::Outside,
    prefix: Option<&'a str>,
    /// A listed replacement matches the pattern itself, so "scan again" is no continuation.
    rematches: bool,
    /// `rematches`, and the one listed file holds more matches than a batch carries.
    overflow: bool,
}

impl Scan<'_> {
    /// Whether anything the scan saw could still be a match it did not plan.
    fn doubtful(&self) -> bool {
        self.found.uncertain_count > 0
            || !self.found.unreadable.is_empty()
            || !self.outside.is_clear()
    }

    fn unreadable(&self) -> Vec<String> {
        let mut files = self
            .found
            .unreadable
            .iter()
            .chain(&self.outside.unreadable)
            .cloned()
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    fn not_indexed(&self) -> Value {
        Value::Array(
            self.outside
                .matched
                .iter()
                .take(REPORT_CAP)
                .map(|(file, matches)| json!({"file": file, "matches": matches}))
                .collect(),
        )
    }

    fn uncertain(&self) -> Value {
        Value::Array(
            self.found
                .uncertain
                .iter()
                .take(REPORT_CAP)
                .map(|site| {
                    json!({
                        "file": site.file,
                        "line": site.line,
                        "context": site.context,
                        "before": site.before,
                        "reason": site.reason,
                    })
                })
                .collect(),
        )
    }

    /// How many matches or files the scan saw and a plan leaves open: matches it could not
    /// plan, unread files, matching files outside the index, a walk that stopped early, and —
    /// when `listing_counts` — matches past a capped listing, which no caller was offered.
    fn open(&self, listing_counts: bool) -> usize {
        let found = self.found;
        let unlisted = if listing_counts && found.capped() {
            found.total - found.occurrences.len()
        } else {
            0
        };
        unlisted
            + found.uncertain_count
            + self.unreadable().len()
            + self.outside.matched.len()
            + usize::from(self.outside.truncated)
    }

    /// What was and was not searched. A fact is listed only when it is not empty, so a plain
    /// answer stays short.
    fn evidence(&self) -> Vec<(&'static str, Value)> {
        let found = self.found;
        let unreadable = self.unreadable();
        let mut facts = vec![("scannedFiles", json!(found.scanned))];
        if found.skipped_trivia > 0 {
            facts.push(("skippedTrivia", json!(found.skipped_trivia)));
        }
        if found.uncertain_count > 0 {
            facts.push(("uncertain", self.uncertain()));
            facts.push(("uncertainCount", json!(found.uncertain_count)));
        }
        if !unreadable.is_empty() {
            facts.push(("unreadableFiles", json!(unreadable)));
        }
        if !self.outside.matched.is_empty() {
            facts.push(("notIndexed", self.not_indexed()));
            facts.push(("notIndexedCount", json!(self.outside.matched.len())));
        }
        if self.outside.truncated {
            facts.push(("walkTruncated", json!(true)));
        }
        if found.reserved > 0 {
            facts.push(("reservedSkipped", json!(found.reserved)));
        }
        facts
    }

    fn with_evidence(&self, mut answer: Value) -> Value {
        if let Some(object) = answer.as_object_mut() {
            for (key, value) in self.evidence() {
                object.entry(key).or_insert(value);
            }
        }
        answer
    }

    /// No match the request could plan.
    fn empty(&self) -> Value {
        let found = self.found;
        if found.zero_width > 0 && !self.doubtful() {
            return json!({
                "status": "ZERO_WIDTH_UNSUPPORTED",
                "reason": format!(
                    "the pattern matched {} zero-width position(s); bulk_replace only replaces \
                     non-empty matches. Use edit_symbol for an insertion.",
                    found.zero_width
                ),
            });
        }
        if self.doubtful() {
            return self.with_evidence(json!({
                "status": "UNPROVEN",
                "reason": format!(
                    "no match can be planned, and absence is not proven: {}",
                    self.doubts().join("; ")
                ),
            }));
        }
        if let Some(prefix) = self.prefix.filter(|_| found.in_scope == 0) {
            return self.with_evidence(json!({
                "status": "NOT_FOUND",
                "reason": format!(
                    "path_prefix `{prefix}` matches no indexed file{}. It is a \
                     repository-relative path such as `src/` or `src/lib.rs`.",
                    if found.reserved > 0 { " outside .git and .weavatrix" } else { "" }
                ),
                "pathPrefix": prefix,
            }));
        }
        let trivia = if found.skipped_trivia > 0 {
            format!(
                "; {} match(es) are inside strings or comments, which include_trivia=true \
                 includes",
                found.skipped_trivia
            )
        } else {
            String::new()
        };
        self.with_evidence(json!({
            "status": "NO_MATCHES",
            "reason": format!(
                "no code occurrence of the pattern exists in the {} indexed file(s) searched{trivia}",
                found.scanned
            ),
        }))
    }

    /// Why the scan cannot claim it saw every match.
    fn doubts(&self) -> Vec<String> {
        let mut doubts = Vec::new();
        if self.found.uncertain_count > 0 {
            doubts.push(format!(
                "{} match(es) were seen and not planned (see uncertain)",
                self.found.uncertain_count
            ));
        }
        let unreadable = self.unreadable();
        if !unreadable.is_empty() {
            doubts.push(format!(
                "{} file(s) could not be read as UTF-8 within the size limit (see unreadableFiles)",
                unreadable.len()
            ));
        }
        if !self.outside.matched.is_empty() {
            doubts.push(format!(
                "{} file(s) the graph does not index also match and are never edited (see \
                 notIndexed)",
                self.outside.matched.len()
            ));
        }
        if self.outside.truncated {
            doubts.push("the walk of files outside the index stopped early".to_owned());
        }
        doubts
    }

    /// How a caller reaches the matches past a capped listing.
    fn continuation(&self) -> String {
        let remaining = self.found.total - self.found.occurrences.len();
        if self.overflow {
            self.overflow_reason()
        } else if self.rematches {
            format!(
                "after the apply, reach the {remaining} occurrence(s) left with path_prefix set \
                 to one file of unlistedFiles at a time. This batch ends at a file boundary, so \
                 those files hold only unedited sites; a new scan of the whole scope would list \
                 the edited sites again, because the replacement matches the pattern. A pattern \
                 that does not match its replacement (word boundaries, more context) reaches \
                 them all with one call instead"
            )
        } else {
            format!(
                "after the apply, call bulk_replace again with the same arguments: the \
                 {remaining} occurrence(s) left are listed next"
            )
        }
    }

    /// Why a batch of the one file the listing stopped inside cannot be planned.
    fn overflow_reason(&self) -> String {
        let found = self.found;
        let listed = found.occurrences.len();
        let file = found
            .occurrences
            .first()
            .map(|occurrence| occurrence.file.as_str())
            .unwrap_or_default();
        let in_file = listed + found.unlisted.get(file).copied().unwrap_or_default();
        format!(
            "{file} alone holds {in_file} matches, more than one plan carries ({listed}), and the \
             replacement matches the pattern: after a first batch no new scan could tell the \
             edited sites from the ones left, so a plan of every match is BLOCKED. Use a pattern \
             that does not match its replacement (word boundaries, more context), or select \
             occurrence_ids to plan part of the file knowingly"
        )
    }

    /// A plan of every match, refused: see [`Self::overflow_reason`].
    fn overflowing(&self) -> Value {
        self.with_evidence(json!({
            "status": "BLOCKED",
            "reason": format!("{}. Nothing was planned.", self.overflow_reason()),
            "total": self.found.total,
            "listed": self.found.occurrences.len(),
            "warnings": ["REPLACEMENT_MATCHES_PATTERN"],
        }))
    }

    fn preview(&self) -> Value {
        let found = self.found;
        let listed = found.occurrences.len();
        let capped = found.capped();
        let next = if self.overflow {
            format!(
                "only the first {listed} of {} occurrences are listed. {}.",
                found.total,
                self.overflow_reason()
            )
        } else if capped {
            format!(
                "only the first {listed} of {} occurrences are listed. expected_count={} plans \
                 this batch as a PARTIAL plan; {}.",
                found.total,
                found.total,
                self.continuation()
            )
        } else {
            "call again with occurrence_ids=[...] to plan a selection, or expected_count=<total> \
             to plan every one of them"
                .to_owned()
        };
        let mut answer = json!({
            "status": "PREVIEW",
            "total": found.total,
            "listed": listed,
            "capped": capped,
            "occurrences": found.occurrences.iter().map(occurrence_json).collect::<Vec<_>>(),
            "next": next,
        });
        if self.rematches {
            answer["warnings"] = json!(["REPLACEMENT_MATCHES_PATTERN"]);
        }
        with_batch(&mut answer, found);
        self.with_evidence(answer)
    }

    fn plan(&self, selection: Option<&Vec<Value>>, expected: Option<u64>) -> Value {
        let found = self.found;
        let chosen = if let Some(selection) = selection {
            match selected(found, selection, expected) {
                Ok(chosen) => chosen,
                Err(refusal) => return refusal,
            }
        } else {
            let expected = expected.unwrap_or_default();
            if expected != found.total as u64 {
                return count_mismatch(expected, found);
            }
            if self.overflow {
                return self.overflowing();
            }
            found.occurrences.iter().collect()
        };
        let mut builder = PlanBuilder::new("bulk_replace");
        for occurrence in &chosen {
            let Some(hash) = found.hashes.get(&occurrence.file) else {
                return json!({
                    "status": "SOURCE_UNAVAILABLE",
                    "reason": format!("{}: unreadable while planning", occurrence.file),
                });
            };
            builder = builder.file(&occurrence.file, hash).edit(
                occurrence.line,
                occurrence.start_char,
                occurrence.end_line,
                occurrence.end_char,
                occurrence.before.clone(),
                occurrence.after.clone(),
                Provenance::LexicalExact.as_str(),
            );
        }
        if selection.is_some() {
            return self.planned_selection(builder, chosen.len());
        }
        self.planned_all(builder, chosen.len())
    }

    /// The plan of the occurrences the caller chose. A listed match left out is the caller's
    /// choice; a match the scan saw and could not offer — one it could not plan, one in an
    /// unread or unindexed file, one past a capped listing — is not, so it keeps the plan
    /// `PARTIAL` and is named.
    fn planned_selection(&self, builder: PlanBuilder, total: usize) -> Value {
        let found = self.found;
        // Every edit is a match of the caller's pattern, which is all a text replacement claims.
        let completeness = Completeness::from_evidence(0, self.open(true));
        let mut warnings = vec!["INDEXED_FILES_ONLY"];
        if self.rematches {
            warnings.push("REPLACEMENT_MATCHES_PATTERN");
        }
        let mut answer = json!({
            "status": "PLANNED",
            "completeness": completeness.as_str(),
            "total": total,
            "matched": found.total,
            "scannedFiles": found.scanned,
            "plan": builder.build(),
            "uncertainReferences": self.uncertain_references(),
            "warnings": warnings,
            "next": "apply with apply_edit_plan (preview -> confirm)",
        });
        self.with_uncertain_total(&mut answer);
        with_batch(&mut answer, found);
        answer
    }

    /// The plan of every listed match. `COMPLETE` only when that is every match there is.
    fn planned_all(&self, builder: PlanBuilder, total: usize) -> Value {
        let found = self.found;
        // Every edit is a match of the caller's pattern, which is all a text replacement claims;
        // what decides completeness is whether the scan saw a match it did not plan.
        let completeness = Completeness::from_evidence(0, self.open(true));
        let mut warnings = vec!["INDEXED_FILES_ONLY"];
        if found.capped() {
            warnings.push("BATCH_CAPPED");
        }
        if found.uncertain_count > 0 {
            warnings.push("UNCERTAIN_MATCHES");
        }
        // A file outside the index that could not be read is among the unreadable files; only
        // one that matched is a not-indexed match, and a walk that stopped early is its own
        // doubt.
        if !self.unreadable().is_empty() {
            warnings.push("UNREADABLE_FILES");
        }
        if !self.outside.matched.is_empty() {
            warnings.push("NOT_INDEXED_MATCHES");
        }
        if self.outside.truncated {
            warnings.push("WALK_TRUNCATED");
        }
        if self.rematches {
            warnings.push("REPLACEMENT_MATCHES_PATTERN");
        }
        let next = if found.capped() {
            format!(
                "apply with apply_edit_plan (preview -> confirm); {}.",
                self.continuation()
            )
        } else {
            "apply with apply_edit_plan (preview -> confirm)".to_owned()
        };
        let mut answer = json!({
            "status": "PLANNED",
            "completeness": completeness.as_str(),
            "total": total,
            "matched": found.total,
            "scannedFiles": found.scanned,
            "plan": builder.build(),
            "uncertainReferences": self.uncertain_references(),
            "warnings": warnings,
            "next": next,
        });
        self.with_uncertain_total(&mut answer);
        with_batch(&mut answer, found);
        if found.skipped_trivia > 0 {
            answer["skippedTrivia"] = json!(found.skipped_trivia);
        }
        if self.outside.truncated {
            answer["walkTruncated"] = json!(true);
        }
        answer
    }

    /// How many entries [`Self::uncertain_references`] holds before its caps, and whether a cap
    /// left any out: a caller must be able to tell a listing of 40 from 40 of 50.
    fn uncertain_total(&self) -> (usize, bool) {
        let found = self.found;
        let parts = [
            found.uncertain_count,
            self.unreadable().len(),
            self.outside.matched.len(),
            found.unlisted.len(),
            usize::from(self.outside.truncated),
        ];
        (
            parts.iter().sum(),
            parts.iter().any(|part| *part > REPORT_CAP),
        )
    }

    /// `uncertainCount` and `truncated` beside a plan's `uncertainReferences`.
    fn with_uncertain_total(&self, answer: &mut Value) {
        let (count, truncated) = self.uncertain_total();
        answer["uncertainCount"] = json!(count);
        answer["truncated"] = json!(truncated);
    }

    /// Every site or file a plan of everything leaves unedited without having proven it
    /// should be.
    fn uncertain_references(&self) -> Value {
        let mut references = match self.uncertain() {
            Value::Array(sites) => sites,
            _ => Vec::new(),
        };
        references.extend(self.unreadable().into_iter().take(REPORT_CAP).map(|file| {
            json!({"file": file, "reason": "the file could not be read as UTF-8 within the size limit"})
        }));
        references.extend(self.outside.matched.iter().take(REPORT_CAP).map(|(file, matches)| {
            json!({
                "file": file,
                "matches": matches,
                "reason": "the graph does not index this file; it matches and is never edited",
            })
        }));
        references.extend(self.found.unlisted.iter().take(REPORT_CAP).map(|(file, matches)| {
            json!({
                "file": file,
                "matches": matches,
                "reason": "matches past the listing cap: not in this plan, reached by the next \
                           batch after the apply",
            })
        }));
        if self.outside.truncated {
            // The one open "site" with no file of its own: the files the walk never reached.
            references.push(json!({
                "file": self.prefix.unwrap_or("."),
                "kind": "WALK_TRUNCATED",
                "reason": "the walk of files outside the index stopped early; a match in a file \
                           past that point was never seen",
            }));
        }
        Value::Array(references)
    }
}

/// When the listing stopped early: how many matches are left and in which files.
fn with_batch(answer: &mut Value, found: &Found) {
    if !found.capped() {
        return;
    }
    answer["remaining"] = json!(found.total - found.occurrences.len());
    answer["unlistedFiles"] = Value::Array(
        found
            .unlisted
            .iter()
            .take(REPORT_CAP)
            .map(|(file, count)| json!({"file": file, "count": count}))
            .collect(),
    );
    answer["unlistedFileCount"] = json!(found.unlisted.len());
}

fn occurrence_json(occurrence: &Occurrence) -> Value {
    let mut listed = json!({
        "id": occurrence.id,
        "file": occurrence.file,
        "line": occurrence.line,
        "context": occurrence.site.as_str(),
        "before": occurrence.before,
        "after": occurrence.after,
        "excerpt": occurrence.excerpt,
    });
    if occurrence.end_line != occurrence.line {
        listed["endLine"] = json!(occurrence.end_line);
    }
    listed
}

/// The occurrences a selection names, checked against the listing and the caller's count.
fn selected<'a>(
    found: &'a Found,
    selection: &[Value],
    expected: Option<u64>,
) -> Result<Vec<&'a Occurrence>, Value> {
    let wanted = selection
        .iter()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    if wanted.is_empty() {
        return Err(json!({
            "status": "NO_SELECTION",
            "reason": "occurrence_ids was empty; select at least one occurrence, or pass \
                       expected_count to plan them all",
        }));
    }
    let known = found
        .occurrences
        .iter()
        .map(|occurrence| occurrence.id.as_str())
        .collect::<BTreeSet<_>>();
    let unknown = wanted.difference(&known).copied().collect::<Vec<_>>();
    if !unknown.is_empty() {
        return Err(json!({
            "status": "UNKNOWN_OCCURRENCES",
            "reason": "some occurrence_ids are not in the current listing: the files changed \
                       since the preview, or the id is past the listing cap. Preview again and \
                       reselect.",
            "unknown": unknown,
        }));
    }
    if let Some(expected) = expected.filter(|expected| *expected != wanted.len() as u64) {
        return Err(json!({
            "status": "COUNT_MISMATCH",
            "reason": format!(
                "expected_count is {expected} but occurrence_ids selects {} occurrence(s). \
                 Nothing was planned.",
                wanted.len()
            ),
            "selected": wanted.len(),
        }));
    }
    Ok(found
        .occurrences
        .iter()
        .filter(|occurrence| wanted.contains(occurrence.id.as_str()))
        .collect())
}

fn count_mismatch(expected: u64, found: &Found) -> Value {
    let listed = if found.capped() {
        format!(" ({} listed in this batch)", found.occurrences.len())
    } else {
        String::new()
    };
    json!({
        "status": "COUNT_MISMATCH",
        "reason": format!(
            "expected_count is {expected} but the scan found {}{listed}. Nothing was planned. \
             Pass expected_count={} to plan them; if you edited the files after the preview, \
             preview again first.",
            found.total, found.total
        ),
        "total": found.total,
    })
}

#[cfg(test)]
mod scenarios;

#[cfg(test)]
mod tests {
    use super::{Limits, Request, check_template, matcher, normalize_prefix, sites};
    use crate::test_support::{fixture_repository, remove_fixture_path};

    #[test]
    fn a_prefix_is_read_the_way_the_graph_spells_paths() {
        assert_eq!(normalize_prefix("src\\a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(normalize_prefix("./src/").as_deref(), Some("src/"));
        assert_eq!(normalize_prefix(".\\.\\src").as_deref(), Some("src"));
        assert_eq!(normalize_prefix("/src").as_deref(), Some("src"));
        assert_eq!(normalize_prefix("."), None);
        assert_eq!(normalize_prefix(""), None);
    }

    #[test]
    fn templates_name_only_groups_the_pattern_defines() {
        let regex = matcher("(?P<verb>read)_(source)", false, None).expect("regex");
        for good in [
            "$1", "${1}_src", "$verb", "${verb}x", "$$1_src", "$", "a$ b", "${",
        ] {
            assert!(check_template(&regex, good).is_ok(), "{good}");
        }
        for bad in [
            "$1_src", "$3", "${3}", "$verbs", "${nope}", "x${}y", "${ 1}",
        ] {
            assert!(check_template(&regex, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_small_cap_lists_a_prefix_and_counts_every_match() {
        let root = fixture_repository(
            "bulk-cap-unit",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
                ),
                ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
                ("src/a.rs", "fn x() { hit(); hit(); hit(); }\n"),
                ("src/b.rs", "fn y() { hit(); }\n"),
                ("src/c.rs", "fn z() { hit(); hit(); }\n"),
            ],
        );
        let engine = weavatrix_rust::Weavatrix::open(&root).expect("open");
        let regex = matcher("hit", true, None).expect("regex");
        let files = sites::indexed_files(engine.state());
        let request = |limits| Request {
            regex: &regex,
            replacement: "miss",
            prefix: Some("src/"),
            include_trivia: false,
            limits,
        };
        for (limits, listed) in [
            (
                Limits {
                    occurrences: 4,
                    files: 9,
                    per_file: 9,
                },
                4,
            ),
            (
                Limits {
                    occurrences: 9,
                    files: 9,
                    per_file: 2,
                },
                2,
            ),
            (
                Limits {
                    occurrences: 9,
                    files: 2,
                    per_file: 9,
                },
                4,
            ),
            (
                Limits {
                    occurrences: 9,
                    files: 9,
                    per_file: 9,
                },
                6,
            ),
        ] {
            let found = sites::collect(engine.state(), &files, &request(limits));
            assert_eq!(found.total, 6, "{limits:?}");
            assert_eq!(found.occurrences.len(), listed, "{limits:?}");
            assert_eq!(
                found.unlisted.values().sum::<usize>(),
                6 - listed,
                "{limits:?}"
            );
            assert_eq!(found.capped(), listed < 6);
        }
        remove_fixture_path(&root);
    }
}
