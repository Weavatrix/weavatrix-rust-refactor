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
use super::rust_items::{Kind, Vis};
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
    /// The globbed path as written (`std::collections`).
    written: String,
    /// The visibility written on the `use`: a `pub use a::*` passes the names on.
    vis: Vis,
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
            // A glob is written `path::*` or inside a group (`a::{b, *}`); a file with neither
            // needs no parse.
            let glob = text.match_indices("::").any(|(at, _)| {
                let rest = text.get(at + 2..).unwrap_or_default().trim_start();
                rest.starts_with('*') || rest.starts_with('{')
            });
            if !glob || !text.contains('*') {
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
                            written: leaf.path.join("::"),
                            vis: written.vis.clone(),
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

    /// The globs of other crates written directly in module `module`, as written (`std::io`),
    /// each with whether it is `pub` (re-exported).
    pub(super) fn externals_of(&self, module: &[String]) -> Vec<(String, bool)> {
        self.globs
            .iter()
            .filter(|glob| glob.importer == module && glob.target.is_none())
            .map(|glob| (glob.written.clone(), glob.vis != Vis::Private))
            .collect()
    }

    /// The globs written directly in `module` that a glob in the query's viewer receives.
    fn passed_on<'g>(
        &'g self,
        query: &'g Query<'_>,
        module: &'g [String],
    ) -> impl Iterator<Item = &'g Glob> + 'g {
        self.globs
            .iter()
            .filter(move |glob| glob.importer == module && query.sees(&glob.vis, module))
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
        let query = Query {
            layout,
            name,
            ours,
            viewer: None,
        };
        self.supply(files, &query, module) == Supply::Other
    }

    /// What module `module` gives a glob in `viewer` under the name `name`; through inline
    /// modules, re-exports and further globs. Items `viewer` cannot see are not given.
    pub(super) fn supply_to(
        &self,
        files: &mut Files<'_>,
        layout: &Layout,
        module: &[String],
        name: &str,
        ours: &[String],
    ) -> Supply {
        let query = Query {
            layout,
            name,
            ours,
            viewer: Some(&layout.to.path),
        };
        self.supply(files, &query, module)
    }

    fn supply(&self, files: &mut Files<'_>, query: &Query<'_>, module: &[String]) -> Supply {
        let mut seen = BTreeSet::new();
        self.supplies(files, query, module, &mut seen)
    }

    fn supplies(
        &self,
        files: &mut Files<'_>,
        query: &Query<'_>,
        module: &[String],
        seen: &mut BTreeSet<Vec<String>>,
    ) -> Supply {
        if !seen.insert(module.to_vec()) {
            return Supply::Nothing;
        }
        let mut found = binds_other(files, query, module);
        if found == Supply::Other {
            return found;
        }
        let passed = self.passed_on(query, module).collect::<Vec<_>>();
        if let Some(external) = passed.iter().find(|glob| glob.target.is_none()) {
            found = Supply::Unknown(format!(
                "{} glob-imports {}::* from another crate",
                rust_modules::rust_path(module),
                external.written
            ));
        }
        let targets = passed
            .iter()
            .filter_map(|glob| glob.target.clone())
            .collect::<Vec<_>>();
        for target in targets {
            match self.supplies(files, query, &target, seen) {
                Supply::Other => return Supply::Other,
                Supply::Unknown(reason) => found = Supply::Unknown(reason),
                Supply::Nothing => {}
            }
        }
        found
    }
}

/// What a glob of a module gives under the moved name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Supply {
    /// Nothing of that name, or only the moved item itself.
    Nothing,
    /// Another item of that name.
    Other,
    /// It cannot be read whether it does, and why.
    Unknown(String),
}

/// One supply question: which name, which item is ours, and who looks.
struct Query<'q> {
    layout: &'q Layout,
    name: &'q str,
    /// The moved item's old path.
    ours: &'q [String],
    /// The module whose glob receives the names; `None` counts every item as visible.
    viewer: Option<&'q [String]>,
}

impl Query<'_> {
    /// Whether an item of `module` with visibility `vis` can be named from the viewer.
    fn sees(&self, vis: &Vis, module: &[String]) -> bool {
        let Some(viewer) = self.viewer else {
            return true;
        };
        vis.scope(module)
            .is_none_or(|scope| viewer.starts_with(&scope))
    }
}

/// Whether module `module` (a file, or an inline module inside one) declares the name, imports
/// it from anywhere but `ours`, or invokes an item macro that may declare it.
fn binds_other(files: &mut Files<'_>, query: &Query<'_>, module: &[String]) -> Supply {
    let layout = query.layout;
    let name = query.name;
    let Some((file, scope)) =
        rust_modules::module_scope(files, &layout.prefix, &layout.root, module)
    else {
        return Supply::Unknown(format!(
            "the file of {} cannot be identified",
            rust_modules::rust_path(module)
        ));
    };
    let Some(parsed) = files.parsed(&file) else {
        return Supply::Unknown(format!("{file} cannot be read or does not parse"));
    };
    let declared = parsed.items_in(&scope).any(|item| {
        item.name.as_deref() == Some(name)
            && !matches!(item.kind, Kind::Use | Kind::Impl)
            && query.sees(&item.vis, module)
    });
    if declared {
        return Supply::Other;
    }
    let local = |segment: &str| {
        parsed
            .items_in(&scope)
            .any(|item| item.name.as_deref() == Some(segment))
    };
    let imported = parsed
        .uses
        .iter()
        .filter(|written| written.scope == scope && query.sees(&written.vis, module))
        .any(|written| {
            written.tree.leaves().iter().any(|leaf| {
                leaf.binding() == Some(name)
                    && rust_modules::absolute(module, &leaf.path_with_name(), &local).as_deref()
                        != Some(query.ours)
            })
        });
    if imported {
        return Supply::Other;
    }
    let generated = parsed.items_in(&scope).find_map(|item| {
        let (path, arguments) = item.macro_arguments.as_ref()?;
        (item.declares.iter().any(|declared| declared == name)
            || arguments.iter().any(|argument| argument == name))
        .then(|| path.clone())
    });
    generated.map_or(Supply::Nothing, |path| {
        Supply::Unknown(format!(
            "{} invokes the item macro `{path}!` with `{name}`, which it may declare",
            rust_modules::rust_path(module)
        ))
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
