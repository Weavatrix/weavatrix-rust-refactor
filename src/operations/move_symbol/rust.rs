//! Planning a Rust move.
//!
//! The item moves whole: its attached doc comments and attributes, and for a struct, enum or
//! union every `impl` block of it in the old file — an inherent `impl` left behind cannot reach
//! the type's private fields from another module. What the moved code names in its old module is
//! imported into the new one (see [`super::rust_needs`]); every reference in the repository is
//! accounted for (see [`super::rust_refs`]).
//!
//! The old path keeps resolving whenever anything still names it: the old module gains
//! `use <new path>::name;` at the item's own visibility (`pub use` for a `pub` item, `pub(crate)
//! use` for a `pub(crate)` one, a private `use` for a private one), so `super::name`,
//! `crate::old::name` and a `use super::*` in a test module all keep compiling. An item that was
//! private, or visible only to an ancestor (`pub(super)`, `pub(in ..)`), becomes `pub(crate)`
//! where it lands whenever code outside the new module names it.
//!
//! A destination that does not exist is created through the plan's `creates`, and its parent
//! module gains `pub(crate) mod name;`: the removal and the insertion are one plan, never one
//! without the other.

use super::rust_globs::Globs;
use super::rust_items::{self, Cfg, Item, Kind, Leaf, RustFile, Vis};
use super::rust_modules::{self, Files, ModDecl, Module};
use super::rust_needs::{self, Needs};
use super::rust_refs::{self, References};
use super::rust_traits::{Calls, TraitUse, trait_use};
use super::text::{self, Before, Eol};
use super::{Planned, Request};
use crate::declaration::{DeclarationRange, removal_span};
use blazingly_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Where the move happens in the crate's module tree.
pub(super) struct Layout {
    /// The crate directory, `""` or `crates/x/`.
    pub(super) prefix: String,
    /// The crate root file the module paths were read from.
    pub(super) root: String,
    pub(super) from: Module,
    pub(super) to: Module,
    /// `(parent file, module name)` when `to` does not exist yet and must be declared.
    pub(super) declare: Option<(String, String)>,
}

impl Layout {
    /// The module path of `file` in this crate, or `None` when the file belongs to another
    /// crate: another crate directory, the other crate root (`src/main.rs` next to
    /// `src/lib.rs`), or a module only that other root declares. Their `crate::` is not ours.
    pub(super) fn module_of(&self, files: &mut Files<'_>, file: &str) -> Option<Vec<String>> {
        let (prefix, path) = rust_modules::locate(file)?;
        if prefix != self.prefix {
            return None;
        }
        if path.is_empty() {
            return (file == self.root).then_some(path);
        }
        if rust_modules::module(files, &prefix, &self.root, &path).is_err() {
            let other_root = rust_modules::roots(files, &prefix)
                .into_iter()
                .filter(|root| *root != self.root)
                .any(|root| rust_modules::module(files, &prefix, &root, &path).is_ok());
            if other_root {
                return None;
            }
        }
        Some(path)
    }

    /// The modules whose private items, fields and methods the moved code can no longer reach:
    /// the old module and its ancestors below the deepest module that also contains the
    /// destination. Empty when the destination is inside the old module.
    pub(super) fn lost_scope(&self) -> Option<Vec<String>> {
        let common = self
            .from
            .path
            .iter()
            .zip(&self.to.path)
            .take_while(|(left, right)| left == right)
            .count();
        self.from.path.get(..=common).map(<[String]>::to_vec)
    }
}

/// The moved item and everything that travels with it.
pub(super) struct Moving {
    pub(super) item: Item,
    pub(super) impls: Vec<Item>,
    /// What leaves the old file: whole lines, attached docs and attributes included.
    pub(super) cuts: Vec<(usize, usize)>,
    /// The declaration from its attached trivia through its end, as written.
    declaration: String,
    /// Where the visibility sits in `declaration`: the written one, or an empty range.
    vis_at: (usize, usize),
    impl_texts: Vec<String>,
    /// Everything that moves, strings and comments blanked, for name lookups.
    pub(super) code: String,
}

impl Moving {
    /// Whether `item` is the moved item or one of its `impl` blocks.
    pub(super) fn contains(&self, item: &Item) -> bool {
        item.start == self.item.start || self.impls.iter().any(|block| block.start == item.start)
    }

    fn private_members(&self) -> BTreeSet<String> {
        self.item
            .private_members
            .iter()
            .chain(
                self.impls
                    .iter()
                    .flat_map(|block| block.private_members.iter()),
            )
            .cloned()
            .collect()
    }

    /// The text written into the destination, LF endings, with `visibility` written in.
    fn render(&self, visibility: Option<&str>) -> String {
        let (start, end) = self.vis_at;
        let declaration = match (
            visibility,
            self.declaration.get(..start),
            self.declaration.get(end..),
        ) {
            (Some(written), Some(head), Some(tail)) => format!("{head}{written}{tail}"),
            _ => self.declaration.clone(),
        };
        let mut pieces = vec![text::lf(&declaration)];
        pieces.extend(self.impl_texts.iter().map(|piece| text::lf(piece)));
        pieces.join("\n\n")
    }
}

fn blocked(request: &Request<'_>, reason: impl Into<String>) -> Value {
    request.refuse("BLOCKED", reason, Vec::new())
}

/// The old file, what moves, where, and the destination as it is.
struct Read {
    source: RustFile,
    moving: Moving,
    layout: Layout,
    destination: Option<RustFile>,
}

fn read(request: &Request<'_>, files: &mut Files<'_>) -> Result<Read, Value> {
    let source = rust_items::parse(request.source).ok_or_else(|| {
        blocked(
            request,
            format!(
                "{} does not parse, so its items cannot be proven",
                request.from
            ),
        )
    })?;
    let moving = moving(request, &source)?;
    guard_relative_paths(request, &moving)?;
    let layout = layout(request, files)?;
    let destination = match request.destination {
        Some(text) => Some(
            rust_items::parse(text)
                .ok_or_else(|| blocked(request, format!("{} does not parse", request.to)))?,
        ),
        None => None,
    };
    Ok(Read {
        source,
        moving,
        layout,
        destination,
    })
}

/// Plans the move, or refuses it with the status that says why.
pub(super) fn plan(request: &Request<'_>) -> Result<Planned, Value> {
    let mut files = Files::new(request.state);
    let Read {
        source,
        moving,
        layout,
        destination,
    } = read(request, &mut files)?;
    let globs = Globs::read(request.state, &layout, &mut files);
    let context = rust_needs::Context {
        request,
        layout: &layout,
        source: &source,
        moving: &moving,
        globs: &globs,
    };
    let needs = rust_needs::needs(&context, &mut files, destination.as_ref())?;
    let mut planned = Planned::default();
    let references = rust_refs::scan(
        request,
        &layout,
        &globs,
        &mut files,
        &moving.cuts,
        !moving.private_members().is_empty(),
        &mut planned.edits,
    );
    let keep = keep_old_path(request, &layout, &moving, &references)?;
    let named_outside = keep.is_some() || !references.rewritten.is_empty();
    let visibility = match moving.item.vis {
        Vis::Private if named_outside => Some("pub(crate) "),
        Vis::Super | Vis::InSelf | Vis::In(_) => Some("pub(crate)"),
        _ => None,
    };
    let mut excluded = tidy_source(request, &layout, &mut files, &source, &moving, &mut planned);
    excluded.extend(moving.cuts.iter().copied());
    write_source(
        request,
        &layout,
        &source,
        &moving,
        &excluded,
        keep.as_deref(),
        &mut planned,
    );
    let writing = Writing {
        request,
        moving: &moving,
        visibility,
        needs: &needs,
        references: &references,
    };
    writing.destination(destination.as_ref(), &mut planned);
    if let Some((parent, stem)) = &layout.declare {
        let excluded = if parent == request.from {
            excluded
        } else {
            Vec::new()
        };
        declare_module(request, &mut files, &excluded, parent, stem, &mut planned)?;
    }
    private_member_risk(request, &moving, &mut planned);
    finish(
        &layout,
        &moving,
        visibility,
        needs,
        references,
        &mut planned,
    );
    Ok(planned)
}

fn finish(
    layout: &Layout,
    moving: &Moving,
    visibility: Option<&str>,
    needs: Needs,
    references: References,
    planned: &mut Planned,
) {
    if visibility.is_some() {
        planned.adjustments.push(format!(
            "made `{}` pub(crate): code outside {} names it",
            moving.item.name.as_deref().unwrap_or_default(),
            layout.to.rust_path()
        ));
    }
    if !references.rewritten.is_empty() {
        planned.adjustments.push(format!(
            "retargeted the imports of {} file(s) at {}",
            references.rewritten.len(),
            layout.to.rust_path()
        ));
    }
    if !moving.impls.is_empty() {
        planned.adjustments.push(format!(
            "moved {} impl block(s) of the type with it",
            moving.impls.len()
        ));
    }
    if !needs.lines.is_empty() {
        planned.adjustments.push(format!(
            "imported {} name(s) the moved code uses: {}",
            needs.lines.len(),
            needs.lines.join(" ")
        ));
    }
    planned.uncertain.extend(needs.uncertain);
    planned.uncertain.extend(references.uncertain);
    planned.explained = references.explained;
    planned.rewritten = references.rewritten;
}

/// The moved item, its `impl` blocks and the whole-line spans they leave.
fn moving(request: &Request<'_>, source: &RustFile) -> Result<Moving, Value> {
    let range = request.range;
    let found = source.items.iter().find(|item| {
        item.name.as_deref() == Some(request.name)
            && item.start <= range.start
            && range.start < item.end
    });
    let Some(item) = found.filter(|item| item.kind.movable()) else {
        return Err(request.refuse(
            "NOT_SUPPORTED",
            format!(
                "`{}` is not a top-level function, type, trait, const or static of {}; only those \
                 move (a method moves with its type, and a module or macro moves as a file)",
                request.name, request.from
            ),
            Vec::new(),
        ));
    };
    let impls = impl_blocks(request, source, item)?;
    let previous_end = source
        .items
        .iter()
        .filter(|other| other.end <= item.start)
        .map(|other| other.end)
        .max()
        .unwrap_or(0);
    let leading = if range.leading >= previous_end && range.leading <= item.start {
        range.leading
    } else {
        item.start
    };
    let cuts = cuts(request, source, item, &impls, leading)?;
    let declaration_start = text::line_start(request.source, leading);
    let vis_at = item.vis_span.unwrap_or((item.head, item.head));
    let piece = |start: usize, end: usize| request.source.get(start..end).map(str::to_owned);
    let declaration = piece(declaration_start, item.end)
        .ok_or_else(|| super::super::stale_graph(request.from))?;
    let impl_texts = impls
        .iter()
        .map(|block| piece(text::line_start(request.source, block.start), block.end))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| super::super::stale_graph(request.from))?;
    let mut all = text::lf(&declaration);
    for piece in &impl_texts {
        all.push_str("\n\n");
        all.push_str(&text::lf(piece));
    }
    Ok(Moving {
        item: item.clone(),
        code: crate::lexical::code_only(request.from, &all),
        vis_at: (
            vis_at.0.saturating_sub(declaration_start),
            vis_at.1.saturating_sub(declaration_start),
        ),
        declaration,
        impl_texts,
        impls,
        cuts,
    })
}

/// The `impl` blocks of a moved type, refusing one that names it in a shape not moved with it.
fn impl_blocks(request: &Request<'_>, source: &RustFile, item: &Item) -> Result<Vec<Item>, Value> {
    if !item.kind.has_impls() {
        return Ok(Vec::new());
    }
    let mut blocks = Vec::new();
    for block in source.items.iter().filter(|other| other.kind == Kind::Impl) {
        let Some(target) = &block.impl_target else {
            continue;
        };
        if target.ident.as_deref() == Some(request.name) {
            blocks.push(block.clone());
            continue;
        }
        let written = request
            .source
            .get(target.span.0..target.span.1)
            .unwrap_or_default();
        if text::words(written)
            .iter()
            .any(|(_, word)| *word == request.name)
        {
            return Err(blocked(
                request,
                format!(
                    "an impl block for `{written}` in {} names `{}` in a form that does not move \
                     with it; move or rewrite that impl first",
                    request.from, request.name
                ),
            ));
        }
    }
    Ok(blocks)
}

/// Whole-line removal spans, refusing spans that overlap or would take another item with them.
fn cuts(
    request: &Request<'_>,
    source: &RustFile,
    item: &Item,
    impls: &[Item],
    leading: usize,
) -> Result<Vec<(usize, usize)>, Value> {
    let span = |leading: usize, end: usize| {
        removal_span(
            request.source,
            &DeclarationRange {
                leading,
                start: leading,
                end,
                end_proven: true,
            },
        )
    };
    let mut cuts = vec![span(leading, item.end)];
    cuts.extend(impls.iter().map(|block| span(block.start, block.end)));
    let mut cuts = cuts
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| blocked(request, "the extent of the declaration could not be proven"))?;
    cuts.sort_unstable();
    let overlapping = cuts.windows(2).any(|pair| pair[0].1 > pair[1].0);
    let swallowed = source.items.iter().any(|other| {
        other.start != item.start
            && !impls.iter().any(|block| block.start == other.start)
            && cuts
                .iter()
                .any(|(start, end)| other.start < *end && other.end > *start)
    });
    if overlapping || swallowed {
        return Err(blocked(
            request,
            "cutting the declaration would also cut another item of the file",
        ));
    }
    Ok(cuts)
}

/// Refuses moved code that writes `self::` or `super::`, whose meaning changes with the module.
fn guard_relative_paths(request: &Request<'_>, moving: &Moving) -> Result<(), Value> {
    let relative = text::words(&moving.code).into_iter().any(|(offset, word)| {
        matches!(word, "self" | "super")
            && text::before(&moving.code, offset) != Before::Path
            && moving
                .code
                .get(offset + word.len()..)
                .is_some_and(|rest| rest.trim_start().starts_with("::"))
    });
    if relative {
        return Err(blocked(
            request,
            "the moved code writes `self::` or `super::` paths, which would name different \
             modules from its new place; rewrite them as `crate::` paths first",
        ));
    }
    Ok(())
}

fn layout(request: &Request<'_>, files: &mut Files<'_>) -> Result<Layout, Value> {
    let not_a_module = |file: &str| {
        blocked(
            request,
            format!(
                "{file} is not a module file under a crate's src/ (src/bin, tests, examples and \
                 names that are not identifiers are not covered), so the paths a move writes \
                 cannot be proven"
            ),
        )
    };
    let (prefix, from_path) =
        rust_modules::locate(request.from).ok_or_else(|| not_a_module(request.from))?;
    let (to_prefix, to_path) =
        rust_modules::locate(request.to).ok_or_else(|| not_a_module(request.to))?;
    if prefix != to_prefix {
        return Err(blocked(
            request,
            format!(
                "{} and {} belong to different crates; a move between crates is not planned",
                request.from, request.to
            ),
        ));
    }
    let mut failure = format!("no crate root (src/lib.rs or src/main.rs) under '{prefix}'");
    let mut two_roots = false;
    for root in rust_modules::roots(files, &prefix) {
        // `src/lib.rs` and `src/main.rs` are both the path `crate`, of two different crates: a
        // root file belongs only to its own root.
        let other_root = |file: &str, path: &[String]| path.is_empty() && file != root;
        if other_root(request.from, &from_path) || other_root(request.to, &to_path) {
            two_roots = true;
            continue;
        }
        let modules = rust_modules::module(files, &prefix, &root, &from_path).and_then(|from| {
            destination_module(request, files, &prefix, &root, &to_path).map(|to| (from, to))
        });
        match modules {
            Ok((from, (to, declare))) => {
                let layout = Layout {
                    prefix,
                    root,
                    from,
                    to,
                    declare,
                };
                return cfg_guard(request, layout);
            }
            Err(reason) => failure = reason,
        }
    }
    if two_roots {
        return Err(blocked(
            request,
            format!(
                "{} and {} do not belong to one crate root: src/lib.rs and src/main.rs compile as \
                 two crates, each with its own `crate::`, so a move between them is not planned",
                request.from, request.to
            ),
        ));
    }
    Err(blocked(
        request,
        format!("the module tree cannot be proven: {failure}"),
    ))
}

type Destination = (Module, Option<(String, String)>);

fn destination_module(
    request: &Request<'_>,
    files: &mut Files<'_>,
    prefix: &str,
    root: &str,
    path: &[String],
) -> Result<Destination, String> {
    if request.destination.is_some() {
        return rust_modules::module(files, prefix, root, path).map(|module| (module, None));
    }
    let Some((stem, parent)) = path.split_last() else {
        return Err("a crate root cannot be created by a move".to_owned());
    };
    let mut module = rust_modules::module(files, prefix, root, parent)?;
    let parent_file = rust_modules::module_file(files, prefix, root, parent)
        .ok_or_else(|| format!("the file of {} cannot be identified", module.rust_path()))?;
    let parsed = files
        .parsed(&parent_file)
        .ok_or_else(|| format!("{parent_file} cannot be read or does not parse"))?;
    if parsed
        .items
        .iter()
        .any(|item| item.name.as_deref() == Some(stem.as_str()))
    {
        return Err(format!(
            "{parent_file} already declares `{stem}`; {} would not become that module",
            request.to
        ));
    }
    module.path.push(stem.clone());
    module.decls.push(ModDecl {
        scope: Vec::new(),
        public: false,
        cfg: false,
    });
    Ok((module, Some((parent_file, stem.clone()))))
}

/// Refuses a destination compiled only under `#[cfg]` that the old module is not inside.
fn cfg_guard(request: &Request<'_>, layout: Layout) -> Result<Layout, Value> {
    if let Some(depth) = layout.to.cfg_gated() {
        let gated = layout.to.path.get(..depth).unwrap_or_default();
        if !layout.from.path.starts_with(gated) {
            return Err(blocked(
                request,
                format!(
                    "{} is compiled only under a #[cfg] that {} is not; the item would vanish \
                     from other builds",
                    rust_modules::rust_path(gated),
                    layout.from.rust_path()
                ),
            ));
        }
    }
    Ok(layout)
}

/// Why the old path must keep resolving, or `None` when nothing names it any more; or the
/// refusal when references would clash or the old path cannot be kept.
fn keep_old_path(
    request: &Request<'_>,
    layout: &Layout,
    moving: &Moving,
    references: &References,
) -> Result<Option<String>, Value> {
    if !references.conflicts.is_empty() {
        return Err(request.refuse(
            "CONFLICT",
            format!(
                "after the move, file(s) that glob-import {} would see `{}` from two places \
                 (E0659)",
                layout.to.rust_path(),
                request.name
            ),
            references.conflicts.clone(),
        ));
    }
    let keep = if let Some(first) = references.keep_old_path.first() {
        Some(format!(
            "{} reference(s) still name the old path (first: {first})",
            references.keep_old_path.len()
        ))
    } else {
        let library = layout.root.ends_with("lib.rs");
        (library && layout.from.public() && moving.item.vis == Vis::Public)
            .then(|| format!("{} is public API of the library", layout.from.rust_path()))
    };
    if keep.is_some() && !layout.to.reachable_from(&layout.from.path) {
        return Err(blocked(
            request,
            format!(
                "{} still names `{}`, and {} cannot be named from {}; the old path could not be \
                 kept resolving",
                request.from,
                request.name,
                layout.to.rust_path(),
                layout.from.rust_path()
            ),
        ));
    }
    Ok(keep)
}

/// Drops the old file's private `use` leaves that only the moved code used — by name, or as the
/// trait its method calls or `write!` needed — so the old file is not left with an unused
/// import, and returns the `use` items removed whole. A leaf the code left behind still needs
/// for its own method calls (a trait) stays; so does one that may be such a trait but whose
/// methods cannot be listed, with a doubt that says so.
fn tidy_source(
    request: &Request<'_>,
    layout: &Layout,
    files: &mut Files<'_>,
    source: &RustFile,
    moving: &Moving,
    planned: &mut Planned,
) -> Vec<(usize, usize)> {
    let usage = Usage::of(request, source, moving);
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for found in source.top_uses() {
        let cut = moving
            .cuts
            .iter()
            .any(|(start, end)| found.start < *end && found.end > *start);
        if cut || found.prefix.contains("pub") || found.prefix.contains("#[") {
            continue;
        }
        let drops = found
            .tree
            .leaves()
            .into_iter()
            .filter(|leaf| usage.drops(layout, files, source, leaf, &mut kept))
            .collect::<Vec<_>>();
        if drops.is_empty() {
            continue;
        }
        if let Some(tree) = found
            .tree
            .without(&mut Vec::new(), &|leaf| drops.contains(leaf))
        {
            planned.edits.replace(
                request.from,
                request.source,
                found.tree_span.0,
                found.tree_span.1,
                &tree.print(),
            );
        } else {
            let whole = DeclarationRange {
                leading: found.start,
                start: found.start,
                end: found.end,
                end_proven: true,
            };
            let span = removal_span(request.source, &whole).unwrap_or((found.start, found.end));
            planned
                .edits
                .replace(request.from, request.source, span.0, span.1, "");
            removed.push(span);
        }
        planned.adjustments.push(format!(
            "removed the import of {} from {}: only the moved code used it",
            drops
                .iter()
                .filter_map(Leaf::binding)
                .collect::<Vec<_>>()
                .join(", "),
            request.from
        ));
    }
    if !kept.is_empty() {
        planned.uncertain.push(json!({
            "file": request.from,
            "reason": format!(
                "{} keeps `use` of {}: the moved code used it, and the code left behind calls \
                 methods it may provide (a trait whose methods cannot be listed, or that share \
                 their names with inherent ones); if it does not, the import is now unused",
                request.from,
                kept.join(", ")
            ),
        }));
    }
    removed
}

/// What the moved code and the code it leaves behind in the old file use: names and calls.
struct Usage {
    /// Free names of the moved code.
    moved: BTreeSet<String>,
    /// Every word of the old file outside the moved code and its `use` items.
    left: BTreeSet<String>,
    moved_calls: Calls,
    left_calls: Calls,
    /// The old file, strings and comments blanked.
    old_code: String,
}

impl Usage {
    fn of(request: &Request<'_>, source: &RustFile, moving: &Moving) -> Self {
        let mut hidden = moving.cuts.clone();
        hidden.extend(source.top_uses().map(|found| (found.start, found.end)));
        let old_code = crate::lexical::code_only(request.from, request.source);
        let remaining = text::blank(&old_code, &hidden);
        Self {
            moved: text::free_names(&moving.code).into_iter().collect(),
            left: text::words(&remaining)
                .into_iter()
                .map(|(_, word)| word.to_owned())
                .collect(),
            moved_calls: Calls::of(&moving.code),
            left_calls: Calls::of(&remaining),
            old_code,
        }
    }

    /// Whether the old file drops `leaf` of one of its private `use` items: the moved code
    /// used it (by name, or as a trait its calls need) and the code left behind does not. A leaf
    /// that may be a trait serving the calls left behind (one that shares its method names with
    /// inherent ones, or whose methods cannot be listed) stays — at worst an unused import — and
    /// is named in `kept` for the plan's doubt.
    fn drops(
        &self,
        layout: &Layout,
        files: &mut Files<'_>,
        source: &RustFile,
        leaf: &Leaf,
        kept: &mut Vec<String>,
    ) -> bool {
        let binding = leaf.binding();
        if leaf.name == "*" || binding.is_some_and(|binding| self.left.contains(binding)) {
            return false;
        }
        let local = |name: &str| {
            source
                .items
                .iter()
                .any(|item| item.name.as_deref() == Some(name) && item.kind != Kind::Use)
        };
        let absolute = rust_modules::absolute(&layout.from.path, &leaf.path_with_name(), &local);
        let absolute = absolute.as_deref();
        let taken = binding.is_some_and(|binding| self.moved.contains(binding))
            || matches!(
                trait_use(
                    layout,
                    files,
                    leaf,
                    absolute,
                    &self.moved_calls,
                    &self.old_code
                ),
                TraitUse::Needed | TraitUse::Possible
            );
        if !taken {
            return false;
        }
        match trait_use(
            layout,
            files,
            leaf,
            absolute,
            &self.left_calls,
            &self.old_code,
        ) {
            TraitUse::Needed => false,
            TraitUse::Possible => {
                kept.push(leaf.path_with_name().join("::"));
                false
            }
            TraitUse::Unknown if self.left_calls.may_need_traits() => {
                kept.push(leaf.path_with_name().join("::"));
                false
            }
            TraitUse::Unknown | TraitUse::NotNeeded | TraitUse::NotTrait => true,
        }
    }
}

/// Cuts the declaration and, when anything still names it, leaves the re-export.
fn write_source(
    request: &Request<'_>,
    layout: &Layout,
    source: &RustFile,
    moving: &Moving,
    excluded: &[(usize, usize)],
    keep: Option<&str>,
    planned: &mut Planned,
) {
    for (start, end) in &moving.cuts {
        planned
            .edits
            .replace(request.from, request.source, *start, *end, "");
    }
    let Some(reason) = keep else {
        return;
    };
    let line = format!(
        "{}use {}::{};",
        moving.item.vis.prefix(),
        layout.to.rust_path(),
        request.name
    );
    for (at, inserted) in import_insertion(
        request.source,
        source,
        excluded,
        std::slice::from_ref(&line),
    ) {
        planned
            .edits
            .insert(request.from, request.source, at, &inserted);
    }
    planned.adjustments.push(format!(
        "left `{line}` in {} so the old path keeps resolving: {reason}",
        request.from
    ));
}

/// Whether nothing but what `excluded` removes lies between `start` and `end`.
fn only_removed(start: usize, end: usize, excluded: &[(usize, usize)]) -> bool {
    start >= end
        || excluded
            .iter()
            .any(|(from, to)| *from <= start && *to >= end)
}

/// Runs of `spans` (sorted) on consecutive lines of `text`, what `excluded` removes not counting
/// as a gap: the groups rustfmt sorts within.
fn line_groups(
    text: &str,
    spans: &[(usize, usize)],
    excluded: &[(usize, usize)],
) -> Vec<Vec<(usize, usize)>> {
    let mut groups: Vec<Vec<(usize, usize)>> = Vec::new();
    for span in spans {
        let joined = groups
            .last()
            .and_then(|group| group.last())
            .is_some_and(|last| {
                only_removed(
                    text::line_end(text, last.1),
                    text::line_start(text, span.0),
                    excluded,
                )
            });
        match groups.last_mut() {
            Some(group) if joined => group.push(*span),
            _ => groups.push(vec![*span]),
        }
    }
    groups
}

/// Where a line joins a run of lines: before `next` (the first that sorts after it), else on the
/// line after the run's `last` byte; with the newline an unterminated last line needs first.
fn run_insertion(text: &str, next: Option<usize>, last: usize) -> (usize, &'static str) {
    if let Some(start) = next {
        return (text::line_start(text, start), "");
    }
    let at = text::line_end(text, last);
    let open = at == text.len() && !text.ends_with('\n');
    (at, if open { "\n" } else { "" })
}

/// Where `lines` go in a file's import block, and the text to insert at each place.
///
/// Into the last group of top-level `use` items, each line where rustfmt sorts it; else above
/// the first item; else where the first removed item was; else at the end. Items inside
/// `excluded` (what the plan removes) do not count.
fn import_insertion(
    text: &str,
    file: &RustFile,
    excluded: &[(usize, usize)],
    lines: &[String],
) -> Vec<(usize, String)> {
    let kept =
        |start: usize, end: usize| !excluded.iter().any(|(from, to)| start < *to && end > *from);
    let uses = file
        .top_uses()
        .filter(|found| kept(found.start, found.end))
        .map(|found| {
            (
                (found.start, found.end),
                format!("use {};", found.tree.print()),
            )
        })
        .collect::<Vec<_>>();
    let spans = uses.iter().map(|(span, _)| *span).collect::<Vec<_>>();
    if let Some(group) = line_groups(text, &spans, excluded).pop() {
        let mut sorted = lines.to_vec();
        sorted.sort_by(|left, right| text::use_order(left, right));
        let mut at: BTreeMap<usize, String> = BTreeMap::new();
        let last = group.last().map_or(0, |span| span.1);
        for line in sorted {
            let next = uses.iter().find(|(span, written)| {
                group.contains(span) && text::use_order(written, &line) == Ordering::Greater
            });
            let (offset, gap) = run_insertion(text, next.map(|(span, _)| span.0), last);
            let entry = at.entry(offset).or_insert_with(|| gap.to_owned());
            entry.push_str(&line);
            entry.push('\n');
        }
        return at.into_iter().collect();
    }
    let block = text::block(lines);
    if let Some(first) = file
        .items
        .iter()
        .filter(|item| kept(item.start, item.end))
        .map(|item| item.start)
        .min()
    {
        return vec![(text::line_start(text, first), format!("{block}\n"))];
    }
    // Nothing else is left: the lines take the place of what the plan removes.
    if let Some(removed) = excluded.iter().map(|(start, _)| *start).min() {
        return vec![(text::line_start(text, removed), block)];
    }
    vec![(text.len(), format!("{}{block}", gap_before_end(text)))]
}

/// What separates existing text from a block appended after it.
fn gap_before_end(text: &str) -> &'static str {
    if text.trim().is_empty() || text.ends_with("\n\n") || text.ends_with("\r\n\r\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    }
}

/// Everything the destination gains.
struct Writing<'w, 'r> {
    request: &'w Request<'r>,
    moving: &'w Moving,
    visibility: Option<&'w str>,
    needs: &'w Needs,
    references: &'w References,
}

impl Writing<'_, '_> {
    fn destination(&self, existing: Option<&RustFile>, planned: &mut Planned) {
        let request = self.request;
        let rendered = self.moving.render(self.visibility);
        let (Some(text), Some(file)) = (request.destination, existing) else {
            let mut content = String::new();
            if !self.needs.lines.is_empty() {
                content.push_str(&self.needs.lines.join("\n"));
                content.push_str("\n\n");
            }
            content.push_str(&rendered);
            content.push('\n');
            planned.creates.push((
                request.to.to_owned(),
                Eol::of(request.source).apply(&content),
            ));
            return;
        };
        if !self.needs.lines.is_empty() {
            for (at, inserted) in import_insertion(
                text,
                file,
                &self.references.removed_at_destination,
                &self.needs.lines,
            ) {
                planned.edits.insert(request.to, text, at, &inserted);
            }
        }
        let (at, inserted) = declaration_insertion(text, file, &rendered);
        planned.edits.insert(request.to, text, at, &inserted);
    }
}

/// Above a `#[cfg(test)]` module when there is one, else at the end.
fn declaration_insertion(text: &str, file: &RustFile, rendered: &str) -> (usize, String) {
    if let Some(tests) = file
        .items
        .iter()
        .find(|item| item.kind == Kind::Mod && item.cfg == Cfg::Test)
    {
        let at = text::line_start(text, tests.start);
        let head = text.get(..at).unwrap_or_default();
        let gap = if head.trim().is_empty() || head.ends_with("\n\n") || head.ends_with("\r\n\r\n")
        {
            ""
        } else {
            "\n"
        };
        return (at, format!("{gap}{rendered}\n\n"));
    }
    (text.len(), format!("{}{rendered}\n", gap_before_end(text)))
}

/// Declares a created module in its parent: `pub(crate) mod name;` after the parent's last
/// module declaration, or in its import block.
fn declare_module(
    request: &Request<'_>,
    files: &mut Files<'_>,
    excluded: &[(usize, usize)],
    parent: &str,
    stem: &str,
    planned: &mut Planned,
) -> Result<(), Value> {
    let unreadable = || {
        blocked(
            request,
            format!("{parent} cannot be read or does not parse"),
        )
    };
    let text = files.text(parent).ok_or_else(unreadable)?;
    let file = files.parsed(parent).ok_or_else(unreadable)?;
    let line = format!("pub(crate) mod {stem};");
    let modules = file
        .items
        .iter()
        .filter(|item| item.kind == Kind::Mod && !item.inline)
        .filter(|item| {
            !excluded
                .iter()
                .any(|(start, end)| item.start < *end && item.end > *start)
        })
        .collect::<Vec<_>>();
    let spans = modules
        .iter()
        .map(|item| (item.start, item.end))
        .collect::<Vec<_>>();
    let insertions = match line_groups(&text, &spans, excluded).pop() {
        Some(group) => {
            // rustfmt sorts a run of `mod` declarations by name unless one carries attributes.
            let plain = modules
                .iter()
                .filter(|item| group.contains(&(item.start, item.end)))
                .all(|item| item.start == item.head);
            let next = modules.iter().find(|item| {
                plain
                    && group.contains(&(item.start, item.end))
                    && item.name.as_deref().is_some_and(|name| name > stem)
            });
            let last = group.last().map_or(0, |span| span.1);
            let (at, gap) = run_insertion(&text, next.map(|item| item.start), last);
            vec![(at, format!("{gap}{line}\n"))]
        }
        None => import_insertion(&text, &file, excluded, std::slice::from_ref(&line)),
    };
    for (at, inserted) in insertions {
        planned.edits.insert(parent, &text, at, &inserted);
    }
    planned.adjustments.push(format!(
        "created {} and declared `{line}` in {parent}",
        request.to
    ));
    Ok(())
}

/// Notes code left in the old file that may read private fields or call private methods.
fn private_member_risk(request: &Request<'_>, moving: &Moving, planned: &mut Planned) {
    let members = moving.private_members();
    if members.is_empty() {
        return;
    }
    let code = text::blank(
        &crate::lexical::code_only(request.from, request.source),
        &moving.cuts,
    );
    // The type's own private members are its fields; its `impl` blocks' are methods. `.x()`
    // calls a method and `.x` reads a field, so a public method named like a private field
    // (`p.x()` beside `x: u32`) is no risk.
    let fields = &moving.item.private_members;
    let methods = moving
        .impls
        .iter()
        .flat_map(|block| block.private_members.iter())
        .collect::<BTreeSet<_>>();
    let named = text::words(&code).into_iter().any(|(offset, word)| {
        let call = code.get(offset + word.len()..).is_some_and(|rest| {
            let rest = rest.trim_start();
            rest.starts_with('(') || rest.starts_with("::")
        });
        let private = if call {
            methods.iter().any(|method| method.as_str() == word)
        } else {
            fields.iter().any(|field| field == word)
        };
        let member = private && text::before(&code, offset) == Before::Member;
        let built = word == request.name
            && text::before(&code, offset) != Before::Member
            && text::builds(&code, offset, word);
        member || built
    });
    let indexed = members
        .iter()
        .filter(|member| member.starts_with(|first: char| first.is_ascii_digit()))
        .any(|member| {
            code.match_indices(&format!(".{member}")).any(|(at, _)| {
                code.get(..at)
                    .and_then(|head| head.chars().next_back())
                    .is_some_and(|previous| {
                        previous.is_alphabetic() || matches!(previous, '_' | ')' | ']')
                    })
            })
        });
    if named || indexed {
        planned.uncertain.push(json!({
            "file": request.from,
            "reason": format!(
                "code left in {} may read private fields or call private methods of `{}` ({}); \
                 after the move they are private to {}",
                request.from,
                request.name,
                members.iter().cloned().collect::<Vec<_>>().join(", "),
                request.to
            ),
        }));
    }
}
