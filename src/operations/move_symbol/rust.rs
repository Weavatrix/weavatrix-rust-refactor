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

use super::rust_items::{self, Cfg, Item, Kind, Leaf, RustFile, Vis};
use super::rust_modules::{self, Files, ModDecl, Module};
use super::rust_needs::{self, Needs};
use super::rust_refs::{self, References};
use super::text::{self, Before, Eol};
use super::{Planned, Request};
use crate::declaration::{DeclarationRange, removal_span};
use blazingly_json::{Value, json};
use std::collections::BTreeSet;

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

/// Plans the move, or refuses it with the status that says why.
pub(super) fn plan(request: &Request<'_>) -> Result<Planned, Value> {
    let mut files = Files::new(request.state);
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
    let layout = layout(request, &mut files)?;
    let destination = match request.destination {
        Some(text) => Some(
            rust_items::parse(text)
                .ok_or_else(|| blocked(request, format!("{} does not parse", request.to)))?,
        ),
        None => None,
    };
    let needs = rust_needs::needs(
        request,
        &layout,
        &mut files,
        &source,
        &moving,
        destination.as_ref(),
    )?;
    let mut planned = Planned::default();
    let references = rust_refs::scan(
        request,
        &layout,
        &mut files,
        &moving.cuts,
        !moving.private_members().is_empty(),
        &mut planned.edits,
    );
    let keep = keep_old_path(&layout, &moving, &references);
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
    for root in rust_modules::roots(files, &prefix) {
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

/// Why the old path must keep resolving, or `None` when nothing names it any more.
fn keep_old_path(layout: &Layout, moving: &Moving, references: &References) -> Option<String> {
    if let Some(first) = references.keep_old_path.first() {
        return Some(format!(
            "{} reference(s) still name the old path (first: {first})",
            references.keep_old_path.len()
        ));
    }
    let library = layout.root.ends_with("lib.rs");
    (library && layout.from.public() && moving.item.vis == Vis::Public)
        .then(|| format!("{} is public API of the library", layout.from.rust_path()))
}

/// Drops the old file's private `use` leaves that only the moved code named, so the old file is
/// not left with an unused import, and returns the `use` items removed whole. A leaf the code
/// left behind may still need for its method calls (a trait) stays.
fn tidy_source(
    request: &Request<'_>,
    layout: &Layout,
    files: &mut Files<'_>,
    source: &RustFile,
    moving: &Moving,
    planned: &mut Planned,
) -> Vec<(usize, usize)> {
    let moved = text::free_names(&moving.code)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let mut hidden = moving.cuts.clone();
    hidden.extend(source.top_uses().map(|found| (found.start, found.end)));
    let remaining = text::blank(
        &crate::lexical::code_only(request.from, request.source),
        &hidden,
    );
    let left = text::words(&remaining)
        .into_iter()
        .map(|(_, word)| word.to_owned())
        .collect::<BTreeSet<_>>();
    let methods = text::calls_methods(&remaining);
    let local = |name: &str| {
        source
            .items
            .iter()
            .any(|item| item.name.as_deref() == Some(name) && item.kind != Kind::Use)
    };
    let mut removed = Vec::new();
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
            .filter(|leaf| {
                let only_moved = leaf
                    .binding()
                    .is_some_and(|binding| moved.contains(binding) && !left.contains(binding));
                only_moved && {
                    let absolute =
                        rust_modules::absolute(&layout.from.path, &leaf.path_with_name(), &local);
                    !(methods && rust_needs::trait_like(layout, files, leaf, absolute.as_deref()))
                }
            })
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
    removed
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
    let (at, inserted) = import_insertion(
        request.source,
        source,
        excluded,
        std::slice::from_ref(&line),
    );
    planned
        .edits
        .insert(request.from, request.source, at, &inserted);
    planned.adjustments.push(format!(
        "left `{line}` in {} so the old path keeps resolving: {reason}",
        request.from
    ));
}

/// Where `lines` go in a file's import block, and the text to insert there.
///
/// After the last top-level `use`; else above the first item; else at the end. Items inside
/// `excluded` (what the plan removes) do not count.
fn import_insertion(
    text: &str,
    file: &RustFile,
    excluded: &[(usize, usize)],
    lines: &[String],
) -> (usize, String) {
    let block = text::block(lines);
    let kept =
        |start: usize, end: usize| !excluded.iter().any(|(from, to)| start < *to && end > *from);
    if let Some(last) = file
        .top_uses()
        .filter(|found| kept(found.start, found.end))
        .map(|found| found.end)
        .max()
    {
        let at = text::line_end(text, last);
        let gap = if at == text.len() && !text.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        return (at, format!("{gap}{block}"));
    }
    if let Some(first) = file
        .items
        .iter()
        .filter(|item| kept(item.start, item.end))
        .map(|item| item.start)
        .min()
    {
        return (text::line_start(text, first), format!("{block}\n"));
    }
    (text.len(), format!("{}{block}", gap_before_end(text)))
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
            let (at, inserted) = import_insertion(
                text,
                file,
                &self.references.removed_at_destination,
                &self.needs.lines,
            );
            planned.edits.insert(request.to, text, at, &inserted);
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
    let last_module = file
        .items
        .iter()
        .filter(|item| item.kind == Kind::Mod && !item.inline)
        .filter(|item| {
            !excluded
                .iter()
                .any(|(start, end)| item.start < *end && item.end > *start)
        })
        .map(|item| item.end)
        .max();
    let (at, inserted) = match last_module {
        Some(end) => {
            let at = text::line_end(&text, end);
            let gap = if at == text.len() && !text.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            (at, format!("{gap}{line}\n"))
        }
        None => import_insertion(&text, &file, excluded, std::slice::from_ref(&line)),
    };
    planned.edits.insert(parent, &text, at, &inserted);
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
    let named = text::words(&code).into_iter().any(|(offset, word)| {
        let member = members.contains(word) && text::before(&code, offset) == Before::Member;
        let built = word == request.name
            && code
                .get(offset + word.len()..)
                .is_some_and(|rest| rest.trim_start().starts_with(['{', '(']));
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
