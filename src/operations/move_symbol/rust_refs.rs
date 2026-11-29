//! Every place in the repository that names a moved Rust item, and what keeps each one resolving.
//!
//! The graph's import edges miss `super::stale_graph(..)`, `crate::core::helper()` with no
//! `use`, a name inside a macro argument and a `use` in a function body. So the reference set is
//! the repository-wide word scan, not the edges: each occurrence of the name is read in its file
//! and accounted for.
//!
//! * a `use` that imports the item from its old module is rewritten to the new path when the new
//!   module is reachable from there (at the destination it is removed: the item is local now);
//! * an occurrence after `.` is a field or a method, never a free item;
//! * a path (`a::name`), a `use` the plan did not rewrite, a glob of the old module (directly or
//!   through a chain of globs, see [`super::rust_globs`]), or anything in the old file keeps
//!   naming the old path — and the plan keeps that path resolving with a re-export there, at the
//!   item's own visibility;
//! * a bare name in a file that neither imports the old module nor draws on it through globs is
//!   not this item: a Rust name in another module only resolves through an import. If that file
//!   glob-imports the destination, the moved item joins what the name could mean there: a second
//!   glob that supplies it makes the move a `CONFLICT` (E0659), anything else leaves it
//!   `PARTIAL`.
//!
//! Each occurrence accounted for is handed to [`NameNet`](crate::operations::name_net::NameNet)
//! as explained; whatever is left (a file that does not parse, one that cannot be read) keeps the
//! plan `PARTIAL`.

use super::Request;
use super::rust::Layout;
use super::rust_globs::Globs;
use super::rust_items::{Leaf, RustFile, Tree, Use};
use super::rust_modules::{self, Files};
use super::text::{self, Before, Edits};
use crate::declaration::{DeclarationRange, removal_span};
use crate::lexical::{Occurrence, repository_occurrences};
use crate::operations::name_net::Explained;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What the scan found and planned.
#[derive(Default)]
pub(super) struct References {
    pub(super) explained: Explained,
    /// Files other than the destination whose `use` was retargeted.
    pub(super) rewritten: BTreeSet<String>,
    /// `file:line` of each reference that still names the old path.
    pub(super) keep_old_path: Vec<String>,
    /// `use` items the destination loses entirely, so nothing is inserted inside them.
    pub(super) removed_at_destination: Vec<(usize, usize)>,
    pub(super) uncertain: Vec<Value>,
    /// Files where the moved name would become ambiguous, each `{file, reason}`.
    pub(super) conflicts: Vec<Value>,
}

/// What a file's `use` items do with the moved item.
#[derive(Default)]
struct FileUses {
    /// Rewritten `use` items, whole.
    rewritten: Vec<(usize, usize)>,
    /// A glob of the old module, or an import of the item that was not rewritten.
    unrewritten: bool,
}

/// Which modules see the old and the new place of the item through globs.
struct GlobReach<'g> {
    globs: &'g Globs,
    /// Modules that see the old module's items, the old module included.
    old: BTreeSet<Vec<String>>,
    /// Modules that see the destination's items, the destination included.
    new: BTreeSet<Vec<String>>,
}

/// Scans every occurrence of the moved name and plans the `use` rewrites into `edits`.
pub(super) fn scan(
    request: &Request<'_>,
    layout: &Layout,
    globs: &Globs,
    files: &mut Files<'_>,
    cuts: &[(usize, usize)],
    private_members: bool,
    edits: &mut Edits,
) -> References {
    let (found, _) = repository_occurrences(request.state, request.name);
    let mut by_file: BTreeMap<String, Vec<Occurrence>> = BTreeMap::new();
    for occurrence in found {
        if occurrence.occurrence.context.is_code() {
            by_file
                .entry(occurrence.file)
                .or_default()
                .push(occurrence.occurrence);
        }
    }
    let reach = GlobReach {
        globs,
        old: globs.closure(&layout.from.path),
        new: globs.closure(&layout.to.path),
    };
    let mut scanner = Scanner {
        request,
        layout,
        reach,
        private_members,
        edits,
        references: References::default(),
    };
    for (file, occurrences) in by_file {
        if file == request.from {
            scanner.in_source(cuts, &occurrences);
        } else if super::super::edits::is_rust(&file) {
            scanner.in_rust_file(files, &file, &occurrences);
        } else {
            // Another language cannot name a Rust path.
            for occurrence in &occurrences {
                scanner
                    .references
                    .explained
                    .range(&file, occurrence.start, occurrence.end);
            }
        }
    }
    scanner.references
}

struct Scanner<'s, 'r> {
    request: &'s Request<'r>,
    layout: &'s Layout,
    reach: GlobReach<'s>,
    private_members: bool,
    edits: &'s mut Edits,
    references: References,
}

impl Scanner<'_, '_> {
    fn in_source(&mut self, cuts: &[(usize, usize)], occurrences: &[Occurrence]) {
        let request = self.request;
        for occurrence in occurrences {
            self.references
                .explained
                .range(request.from, occurrence.start, occurrence.end);
            let moved = cuts
                .iter()
                .any(|(start, end)| occurrence.start >= *start && occurrence.end <= *end);
            if !moved && text::before(request.source, occurrence.start) != Before::Member {
                self.references
                    .keep_old_path
                    .push(format!("{}:{}", request.from, occurrence.line));
            }
        }
    }

    fn in_rust_file(&mut self, files: &mut Files<'_>, file: &str, occurrences: &[Occurrence]) {
        let Some(source) = files.text(file) else {
            return; // the name net reports a file nobody read
        };
        let Some(parsed) = files.parsed(file) else {
            self.references.uncertain.push(json!({
                "file": file,
                "reason": "the file does not parse, so its references to the moved item are unknown",
            }));
            self.references
                .keep_old_path
                .push(format!("{file}: does not parse"));
            return;
        };
        let module = self.layout.module_of(files, file);
        let mut uses = match &module {
            Some(module) => self.rewrite_uses(file, &source, &parsed, module),
            // Another crate names the item through this crate's name; only the old path serves it.
            None => FileUses {
                rewritten: Vec::new(),
                unrewritten: true,
            },
        };
        let targets = self.reach.globs.targets_in(file);
        let fed_old = targets.iter().any(|target| self.reach.old.contains(target));
        // A caller that reaches the item through a chain of globs keeps naming the old module.
        uses.unrewritten |= fed_old;
        if self.private_members
            && module
                .as_ref()
                .is_some_and(|module| module.starts_with(&self.layout.from.path))
        {
            self.references.uncertain.push(json!({
                "file": file,
                "reason": format!(
                    "this module is inside {} and names `{}`, whose private fields or methods it \
                     may use; after the move they are private to {}",
                    self.layout.from.rust_path(),
                    self.request.name,
                    self.layout.to.rust_path()
                ),
            }));
        }
        let bare = self.classify(file, &source, occurrences, &uses);
        let fed_new = targets.iter().any(|target| self.reach.new.contains(target));
        if bare && fed_new && !fed_old && file != self.request.from && file != self.request.to {
            self.glob_clash(files, file, &parsed, &targets);
        }
    }

    /// A file that names the moved item's name bare, does not bind it itself, and glob-imports
    /// the destination: after the move the destination's glob supplies the name too.
    fn glob_clash(
        &mut self,
        files: &mut Files<'_>,
        file: &str,
        parsed: &RustFile,
        targets: &[Vec<String>],
    ) {
        let name = self.request.name;
        let binds = parsed
            .items
            .iter()
            .any(|item| item.name.as_deref() == Some(name))
            || parsed.uses.iter().any(|written| {
                written
                    .tree
                    .leaves()
                    .iter()
                    .any(|leaf| leaf.binding() == Some(name))
            });
        if binds {
            return;
        }
        let mut ours = self.layout.from.path.clone();
        ours.push(name.to_owned());
        let others = targets
            .iter()
            .filter(|target| !self.reach.new.contains(*target))
            .filter(|target| {
                self.reach
                    .globs
                    .supplies_other(files, self.layout, target, name, &ours)
            })
            .map(|target| rust_modules::rust_path(target))
            .collect::<Vec<_>>();
        if others.is_empty() {
            self.references.uncertain.push(json!({
                "file": file,
                "reason": format!(
                    "this file names `{name}` and glob-imports {}; after the move that glob \
                     supplies `{name}` too, which changes what the name means here unless it is a \
                     local",
                    self.layout.to.rust_path()
                ),
            }));
        } else {
            self.references.conflicts.push(json!({
                "file": file,
                "reason": format!(
                    "this file glob-imports {} and {}, which already supplies `{name}`; after the \
                     move the name would be ambiguous (E0659)",
                    self.layout.to.rust_path(),
                    others.join(", ")
                ),
            }));
        }
    }

    /// Accounts for each occurrence; whether any is a bare name outside a `use`.
    fn classify(
        &mut self,
        file: &str,
        source: &str,
        occurrences: &[Occurrence],
        uses: &FileUses,
    ) -> bool {
        let code = crate::lexical::code_only(file, source);
        let statements = text::use_statements(&code);
        let mut bare = false;
        for occurrence in occurrences {
            self.references
                .explained
                .range(file, occurrence.start, occurrence.end);
            let inside = |spans: &[(usize, usize)]| {
                spans
                    .iter()
                    .any(|(start, end)| occurrence.start >= *start && occurrence.end <= *end)
            };
            if inside(&uses.rewritten) {
                continue;
            }
            let keeps = match text::before(source, occurrence.start) {
                Before::Member => false,
                Before::Path => true,
                Before::Other => {
                    let statement = inside(&statements);
                    bare |= !statement;
                    statement || (file != self.request.to && uses.unrewritten)
                }
            };
            if keeps {
                self.references
                    .keep_old_path
                    .push(format!("{file}:{}", occurrence.line));
            }
        }
        bare
    }

    /// Rewrites each `use` in `file` that imports the moved item from its old module.
    fn rewrite_uses(
        &mut self,
        file: &str,
        source: &str,
        parsed: &RustFile,
        module: &[String],
    ) -> FileUses {
        let request = self.request;
        let layout = self.layout;
        let mut found = FileUses::default();
        for item in &parsed.uses {
            let mut scope = module.to_vec();
            scope.extend(item.scope.iter().cloned());
            let local = |name: &str| {
                item.scope.is_empty()
                    && parsed
                        .items
                        .iter()
                        .any(|declared| declared.name.as_deref() == Some(name))
            };
            let names_old_module = |leaf: &Leaf| {
                rust_modules::absolute(&scope, &leaf.path, &local).as_deref()
                    == Some(layout.from.path.as_slice())
            };
            let ours = |leaf: &Leaf| leaf.name == request.name && names_old_module(leaf);
            let leaves = item.tree.leaves();
            if leaves
                .iter()
                .any(|leaf| leaf.name == "*" && names_old_module(leaf))
            {
                found.unrewritten = true;
            }
            let matching = leaves.into_iter().filter(&ours).collect::<Vec<_>>();
            if matching.is_empty() {
                continue;
            }
            let at_destination = file == request.to && item.scope.is_empty();
            if !at_destination && !layout.to.reachable_from(&scope) {
                found.unrewritten = true;
                continue;
            }
            let remaining = item.tree.without(&mut Vec::new(), &ours);
            // An alias the destination wrote (`use crate::a::helper as h;`) is still called by
            // that name: it keeps the alias, of the item's new path in the same file.
            let aliased = matching
                .iter()
                .filter(|leaf| leaf.alias.as_deref().is_some_and(|alias| alias != "_"))
                .cloned()
                .collect::<Vec<_>>();
            if at_destination && !aliased.is_empty() {
                self.retarget(file, source, parsed, item, &aliased, remaining.as_ref());
            } else if at_destination {
                self.remove_at_destination(file, source, item, remaining.as_ref());
            } else {
                self.retarget(file, source, parsed, item, &matching, remaining.as_ref());
                self.references.rewritten.insert(file.to_owned());
            }
            found.rewritten.push((item.start, item.end));
        }
        found
    }

    fn remove_at_destination(
        &mut self,
        file: &str,
        source: &str,
        item: &Use,
        remaining: Option<&Tree>,
    ) {
        if let Some(tree) = remaining {
            let (start, end) = item.tree_span;
            self.edits.replace(file, source, start, end, &tree.print());
            return;
        }
        let range = DeclarationRange {
            leading: item.start,
            start: item.start,
            end: item.end,
            end_proven: true,
        };
        let (start, end) = removal_span(source, &range).unwrap_or((item.start, item.end));
        self.edits.replace(file, source, start, end, "");
        self.references.removed_at_destination.push((start, end));
    }

    fn retarget(
        &mut self,
        file: &str,
        source: &str,
        parsed: &RustFile,
        item: &Use,
        matching: &[Leaf],
        remaining: Option<&Tree>,
    ) {
        let indent = text::indentation(source, item.start).to_owned();
        let destination = self.layout.to.rust_path();
        let fresh = matching
            .iter()
            .map(|leaf| {
                let alias = leaf
                    .alias
                    .as_ref()
                    .map_or_else(String::new, |alias| format!(" as {alias}"));
                format!("{}use {destination}::{}{alias};", item.prefix, leaf.name)
            })
            .collect::<Vec<_>>();
        if item.scope.is_empty() && indent.is_empty() && !item.prefix.contains("#[") {
            self.retarget_sorted(file, source, parsed, item, &fresh, remaining);
            return;
        }
        let lines = fresh.join(&format!("\n{indent}"));
        match remaining {
            None => self
                .edits
                .replace(file, source, item.start, item.end, &lines),
            Some(tree) => {
                let (start, end) = item.tree_span;
                self.edits.replace(file, source, start, end, &tree.print());
                self.edits
                    .insert(file, source, item.end, &format!("\n{indent}{lines}"));
            }
        }
    }

    /// Retargets a top-level `use`, writing each new line where rustfmt sorts it within the run
    /// of `use` lines that holds the item, so `cargo fmt --check` stays clean.
    fn retarget_sorted(
        &mut self,
        file: &str,
        source: &str,
        parsed: &RustFile,
        item: &Use,
        fresh: &[String],
        remaining: Option<&Tree>,
    ) {
        let mut uses = parsed
            .top_uses()
            .map(|found| {
                let written = format!("{}use {};", found.prefix, found.tree.print());
                (found.start, found.end, written)
            })
            .collect::<Vec<_>>();
        uses.sort_by_key(|found| found.0);
        let adjacent = |earlier: &(usize, usize, String), later: &(usize, usize, String)| {
            text::line_end(source, earlier.1) == text::line_start(source, later.0)
        };
        let index = uses
            .iter()
            .position(|found| found.0 == item.start)
            .unwrap_or_default();
        let mut first = index;
        while first > 0
            && uses
                .get(first - 1)
                .zip(uses.get(first))
                .is_some_and(|(earlier, later)| adjacent(earlier, later))
        {
            first -= 1;
        }
        let mut last = index;
        while uses
            .get(last)
            .zip(uses.get(last + 1))
            .is_some_and(|(earlier, later)| adjacent(earlier, later))
        {
            last += 1;
        }
        let group = uses.get(first..=last).unwrap_or_default();
        if let Some(tree) = remaining {
            let (start, end) = item.tree_span;
            self.edits.replace(file, source, start, end, &tree.print());
        } else {
            let end = text::line_end(source, item.end);
            self.edits.replace(file, source, item.start, end, "");
        }
        let staying = group
            .iter()
            .filter_map(|(start, _, written)| {
                if *start == item.start {
                    remaining.map(|tree| (*start, format!("{}use {};", item.prefix, tree.print())))
                } else {
                    Some((*start, written.clone()))
                }
            })
            .collect::<Vec<_>>();
        let group_end = group
            .last()
            .map_or(text::line_end(source, item.end), |found| {
                text::line_end(source, found.1)
            });
        let mut sorted = fresh.to_vec();
        sorted.sort_by(|left, right| text::use_order(left, right));
        let mut at: BTreeMap<usize, String> = BTreeMap::new();
        for line in sorted {
            let next = staying.iter().find(|(_, written)| {
                text::use_order(written, &line) == std::cmp::Ordering::Greater
            });
            let offset = next.map_or(group_end, |(start, _)| text::line_start(source, *start));
            let entry = at.entry(offset).or_insert_with(|| {
                if offset == source.len() && !source.ends_with('\n') {
                    "\n".to_owned()
                } else {
                    String::new()
                }
            });
            entry.push_str(&line);
            entry.push('\n');
        }
        for (offset, inserted) in at {
            self.edits.insert(file, source, offset, &inserted);
        }
    }
}
