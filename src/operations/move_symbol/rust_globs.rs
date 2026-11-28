//! Glob imports, and the names they carry without spelling them.
//!
//! `use a::*` makes every item of `a` a name of the importing module, and `pub use a::*` passes
//! them on, so a caller can reach a moved item through a chain of globs that never spells its
//! name (`pub use a::*;` in `x`, then `use super::*;` in `x::b`). A move changes what such a
//! chain supplies: the old module stops supplying the item, the destination starts, and a
//! module that already draws the same name from another glob either becomes ambiguous (E0659)
//! or silently changes meaning when the destination declares it. The chains are read once per
//! move, from every Rust file of the crate that writes a glob.

use super::rust::Layout;
use super::rust_items::Kind;
use super::rust_modules::{self, Files};
use std::collections::BTreeSet;
use weavatrix_rust::{NodeKind, RepositoryState};

/// One `use path::*`.
struct Glob {
    file: String,
    /// The module the glob is written in (the file's module, plus any inline module).
    importer: Vec<String>,
    /// The globbed path, absolute from the crate root; `None` for another crate.
    target: Option<Vec<String>>,
}

/// Every glob import of the crate a move happens in.
#[derive(Default)]
pub(super) struct Globs {
    globs: Vec<Glob>,
}

impl Globs {
    /// Reads the globs of every graph-indexed Rust file of the move's crate.
    pub(super) fn read(state: &RepositoryState, layout: &Layout, files: &mut Files<'_>) -> Self {
        let mut found = Self::default();
        for file in rust_files(state, &layout.prefix) {
            let Some(text) = files.text(&file) else {
                continue;
            };
            // Only a file with a `*` somewhere can write a glob; the rest need no parse.
            if !text.contains('*') {
                continue;
            }
            let Some(module) = layout.module_of(files, &file) else {
                continue;
            };
            let Some(parsed) = files.parsed(&file) else {
                continue;
            };
            for written in &parsed.uses {
                let mut importer = module.clone();
                importer.extend(written.scope.iter().cloned());
                let local = |name: &str| {
                    written.scope.is_empty()
                        && parsed
                            .items
                            .iter()
                            .any(|item| item.name.as_deref() == Some(name))
                };
                for leaf in written.tree.leaves() {
                    if leaf.name == "*" {
                        found.globs.push(Glob {
                            file: file.clone(),
                            importer: importer.clone(),
                            target: rust_modules::absolute(&importer, &leaf.path, &local),
                        });
                    }
                }
            }
        }
        found
    }

    /// The modules that see `module`'s items through glob chains, `module` included.
    pub(super) fn closure(&self, module: &[String]) -> BTreeSet<Vec<String>> {
        let mut reached = BTreeSet::from([module.to_vec()]);
        loop {
            let before = reached.len();
            for glob in &self.globs {
                if glob
                    .target
                    .as_ref()
                    .is_some_and(|target| reached.contains(target))
                {
                    reached.insert(glob.importer.clone());
                }
            }
            if reached.len() == before {
                return reached;
            }
        }
    }

    /// The crate-relative targets of the globs written in `file`, in any of its modules.
    pub(super) fn targets_in(&self, file: &str) -> Vec<Vec<String>> {
        self.globs
            .iter()
            .filter(|glob| glob.file == file)
            .filter_map(|glob| glob.target.clone())
            .collect()
    }

    /// The crate-relative targets of the globs written directly in module `module`.
    pub(super) fn targets_of(&self, module: &[String]) -> Vec<Vec<String>> {
        self.globs
            .iter()
            .filter(|glob| glob.importer == module)
            .filter_map(|glob| glob.target.clone())
            .collect()
    }

    /// Whether module `module` gives the name `name` to a glob importing it, bound to something
    /// other than `ours` (the moved item's old path): an item it declares, a `use` of another
    /// item, or another glob that does.
    pub(super) fn supplies_other(
        &self,
        files: &mut Files<'_>,
        layout: &Layout,
        module: &[String],
        name: &str,
        ours: &[String],
    ) -> bool {
        let mut seen = BTreeSet::new();
        self.supplies(files, layout, module, name, ours, &mut seen)
    }

    fn supplies(
        &self,
        files: &mut Files<'_>,
        layout: &Layout,
        module: &[String],
        name: &str,
        ours: &[String],
        seen: &mut BTreeSet<Vec<String>>,
    ) -> bool {
        if !seen.insert(module.to_vec()) {
            return false;
        }
        if binds_other(files, layout, module, name, ours) {
            return true;
        }
        self.targets_of(module)
            .iter()
            .any(|target| self.supplies(files, layout, target, name, ours, seen))
    }
}

/// Whether the file of `module` declares `name`, or imports it from anywhere but `ours`.
fn binds_other(
    files: &mut Files<'_>,
    layout: &Layout,
    module: &[String],
    name: &str,
    ours: &[String],
) -> bool {
    let Some(file) = rust_modules::module_file(files, &layout.prefix, &layout.root, module) else {
        return false;
    };
    let Some(parsed) = files.parsed(&file) else {
        return false;
    };
    let declared = parsed.items.iter().any(|item| {
        item.name.as_deref() == Some(name) && !matches!(item.kind, Kind::Use | Kind::Impl)
    });
    if declared {
        return true;
    }
    let local = |segment: &str| {
        parsed
            .items
            .iter()
            .any(|item| item.name.as_deref() == Some(segment))
    };
    parsed.top_uses().any(|written| {
        written.tree.leaves().iter().any(|leaf| {
            leaf.binding() == Some(name)
                && rust_modules::absolute(module, &leaf.path_with_name(), &local).as_deref()
                    != Some(ours)
        })
    })
}

/// Every graph-indexed `.rs` file under the crate directory `prefix`.
fn rust_files(state: &RepositoryState, prefix: &str) -> Vec<String> {
    let mut files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|path| path.starts_with(prefix) && super::super::edits::is_rust(path))
        .collect::<Vec<_>>();
    files.sort_unstable();
    files.dedup();
    files
}
