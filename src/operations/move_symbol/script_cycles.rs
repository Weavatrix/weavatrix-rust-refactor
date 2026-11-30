//! The ES-module import cycles a script move creates or lengthens, and whether load order can
//! break them.
//!
//! A module's static imports and re-exports load before its own code runs. Inside a cycle that
//! cannot hold for every module: whichever module of the cycle loads first runs its top-level
//! code only after the others, which then run while its bindings are still uninitialized. A
//! `const`, `let` or `class` binding read at that moment is a TDZ `ReferenceError`, and which
//! module loads first is decided by whoever imports the cycle, not by the cycle itself.
//!
//! So the projection is made from the modules, as the plan leaves them: the static links (see
//! [`move_imports::links`]) of every indexed script before the move, and of every file the plan
//! writes or creates after it. Graph edges would not do: they stand for calls and type uses,
//! and the binding that breaks a cycle is as often a `const` read.
//!
//! A cycle the move creates or lengthens is refused when one of its modules reads, while it
//! loads (see [`load_time`]), a value another module of it binds — a binding the move put on a
//! cycle, or a read the move added to one that was already there. One that carries only
//! functions and types used after loading is planned, and the projection names it.

use super::super::move_imports::{self, Link, Retargets};
use super::{Cycles, Planned, Request, load_time};
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

/// Projects the move's module cycles, or refuses it when a cycle it creates or changes reads a
/// binding at load time. `None` when the planned edits do not resolve (the plan is refused for
/// that when it is built).
pub(super) fn project(
    request: &Request<'_>,
    retargets: &Retargets,
    planned: &Planned,
) -> Result<Option<Cycles>, Value> {
    let Ok(results) = planned.edits.results() else {
        return Ok(None);
    };
    let mut sources = Sources {
        root: request.state.root(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
    };
    for (path, before, after) in results {
        if move_imports::is_script(&path) {
            sources.before.insert(path.clone(), before);
            sources.after.insert(path, after);
        }
    }
    let mut index = retargets.index.clone();
    for (path, content) in &planned.creates {
        if move_imports::is_script(path) {
            index.insert(path.clone());
            sources.after.insert(path.clone(), content.clone());
        }
    }
    let mut after_links = retargets.links.clone();
    for (path, text) in &sources.after {
        let imports = weavatrix_parse::extract_path(path, text)
            .map(|facts| facts.imports)
            .unwrap_or_default();
        after_links.insert(
            path.clone(),
            move_imports::links(path, text, &imports, &index),
        );
    }
    let modules = Modules::new(&retargets.links, &after_links);
    let before = modules.cyclic(Version::Before);
    let after = modules.cyclic(Version::After);
    let introduced = after.difference(&before).copied().collect::<Vec<_>>();
    let touched = sources
        .after
        .keys()
        .filter_map(|path| modules.ids.get(path).copied())
        .collect::<BTreeSet<_>>();
    let mut reads = Reads::new(&modules, &sources);
    let mut hazards = Vec::new();
    for &(importer, loaded) in &introduced {
        for local in reads.values(importer, loaded, Version::After) {
            hazards.push((importer, loaded, local));
        }
    }
    for &(importer, loaded) in after.intersection(&before) {
        if !touched.contains(&importer) {
            continue;
        }
        let old = reads.values(importer, loaded, Version::Before);
        for local in reads.values(importer, loaded, Version::After) {
            if !old.contains(&local) {
                hazards.push((importer, loaded, local));
            }
        }
    }
    if !hazards.is_empty() {
        return Err(refusal(request, &modules, &hazards));
    }
    Ok(Some(Cycles {
        introduced: modules.named(&introduced),
        removed: modules.named(&before.difference(&after).copied().collect::<Vec<_>>()),
        before: before.len(),
        after: after.len(),
        new_dependencies: modules.named(&modules.new_edges()),
        paths: modules.paths(&introduced, &touched),
    }))
}

/// The refusal for a cycle a module reads at load time, naming the cycle and the reads.
fn refusal(request: &Request<'_>, modules: &Modules, hazards: &[(usize, usize, String)]) -> Value {
    let details = hazards
        .iter()
        .map(|(importer, loaded, local)| {
            json!({
                "file": modules.name(*importer),
                "reads": local,
                "from": modules.name(*loaded),
                "cycle": modules.cycle_through(*importer, *loaded),
            })
        })
        .collect::<Vec<_>>();
    let (importer, loaded, local) = hazards
        .first()
        .map_or((0, 0, ""), |(importer, loaded, local)| {
            (*importer, *loaded, local.as_str())
        });
    let cycle = modules.cycle_through(importer, loaded).join(" -> ");
    request.refuse(
        "BLOCKED",
        format!(
            "the move creates or changes the ES-module import cycle {cycle}, and {importer} \
             reads `{local}` from {loaded} while it loads. The module of a cycle a program \
             imports first runs its code last, so depending on import order {importer} reads \
             that binding before {loaded} has initialized it (a TDZ ReferenceError at load \
             time). Keep `{}` in {}, or move what it needs with it so that no cycle forms",
            request.name,
            request.from,
            importer = modules.name(importer),
            loaded = modules.name(loaded),
        ),
        details,
    )
}

/// Which side of the move a question is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Version {
    Before,
    After,
}

/// The text of the files the plan writes, before and after; every other file as it is.
struct Sources<'a> {
    root: &'a Path,
    before: BTreeMap<String, String>,
    after: BTreeMap<String, String>,
}

impl Sources<'_> {
    fn text(&self, path: &str, version: Version) -> Option<String> {
        let written = match version {
            Version::Before => self.before.get(path),
            Version::After => self.after.get(path),
        };
        written
            .cloned()
            .or_else(|| crate::evidence::read_source(self.root, path))
    }
}

/// The module graph before and after the move, over one set of file ids.
struct Modules {
    names: Vec<String>,
    ids: BTreeMap<String, usize>,
    before: Graph,
    after: Graph,
}

/// One version of the module graph.
struct Graph {
    forward: Vec<BTreeSet<usize>>,
    /// What each `(importer, loaded)` link carries.
    carried: BTreeMap<(usize, usize), Vec<move_imports::Carried>>,
    /// The strongly connected component of each file.
    component: Vec<usize>,
}

impl Modules {
    fn new(before: &BTreeMap<String, Vec<Link>>, after: &BTreeMap<String, Vec<Link>>) -> Self {
        let mut names = BTreeSet::new();
        for links in [before, after] {
            for (file, found) in links {
                names.insert(file.clone());
                names.extend(found.iter().map(|link| link.target.clone()));
            }
        }
        let names = names.into_iter().collect::<Vec<_>>();
        let ids = names
            .iter()
            .enumerate()
            .map(|(id, name)| (name.clone(), id))
            .collect::<BTreeMap<_, _>>();
        Self {
            before: Graph::new(before, &ids),
            after: Graph::new(after, &ids),
            names,
            ids,
        }
    }

    fn graph(&self, version: Version) -> &Graph {
        match version {
            Version::Before => &self.before,
            Version::After => &self.after,
        }
    }

    fn name(&self, id: usize) -> &str {
        self.names.get(id).map_or("", String::as_str)
    }

    fn named(&self, pairs: &[(usize, usize)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(from, to)| (self.name(*from).to_owned(), self.name(*to).to_owned()))
            .collect()
    }

    /// Every link that lies on a cycle: both ends in one strongly connected component.
    fn cyclic(&self, version: Version) -> BTreeSet<(usize, usize)> {
        let graph = self.graph(version);
        graph
            .carried
            .keys()
            .filter(|(from, to)| {
                graph.component.get(*from).is_some()
                    && graph.component.get(*from) == graph.component.get(*to)
            })
            .copied()
            .collect()
    }

    /// Links the move adds.
    fn new_edges(&self) -> Vec<(usize, usize)> {
        self.after
            .carried
            .keys()
            .filter(|pair| !self.before.carried.contains_key(pair))
            .copied()
            .collect()
    }

    /// The cycle after the move that runs through `importer -> loaded`, as file names, the
    /// importer repeated at the end.
    fn cycle_through(&self, importer: usize, loaded: usize) -> Vec<String> {
        let mut parent: BTreeMap<usize, usize> = BTreeMap::new();
        let mut queue = VecDeque::from([loaded]);
        let mut seen = BTreeSet::from([loaded]);
        while let Some(current) = queue.pop_front() {
            if current == importer {
                break;
            }
            for next in self.after.forward.get(current).into_iter().flatten() {
                if seen.insert(*next) {
                    parent.insert(*next, current);
                    queue.push_back(*next);
                }
            }
        }
        let mut back = vec![importer];
        let mut current = importer;
        while current != loaded {
            let Some(previous) = parent.get(&current).copied() else {
                break;
            };
            back.push(previous);
            current = previous;
        }
        back.push(importer);
        back.reverse();
        back.into_iter()
            .map(|id| self.name(id).to_owned())
            .collect()
    }

    /// One cycle per component the move created or grew, through a link it introduced —
    /// preferably one a file the plan writes holds.
    fn paths(&self, introduced: &[(usize, usize)], touched: &BTreeSet<usize>) -> Vec<Vec<String>> {
        let mut chosen: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
        for &(importer, loaded) in introduced {
            let Some(component) = self.after.component.get(importer).copied() else {
                continue;
            };
            let better = chosen
                .get(&component)
                .is_none_or(|(held, _)| !touched.contains(held) && touched.contains(&importer));
            if better {
                chosen.insert(component, (importer, loaded));
            }
        }
        chosen
            .values()
            .map(|(importer, loaded)| self.cycle_through(*importer, *loaded))
            .collect()
    }
}

impl Graph {
    fn new(links: &BTreeMap<String, Vec<Link>>, ids: &BTreeMap<String, usize>) -> Self {
        let mut forward = vec![BTreeSet::new(); ids.len()];
        let mut carried: BTreeMap<(usize, usize), Vec<move_imports::Carried>> = BTreeMap::new();
        for (file, found) in links {
            let Some(from) = ids.get(file).copied() else {
                continue;
            };
            for link in found {
                let Some(to) = ids.get(&link.target).copied() else {
                    continue;
                };
                if let Some(targets) = forward.get_mut(from) {
                    targets.insert(to);
                }
                carried
                    .entry((from, to))
                    .or_default()
                    .extend(link.carried.iter().cloned());
            }
        }
        let component = components(&forward);
        Self {
            forward,
            carried,
            component,
        }
    }
}

/// The strongly connected component of every node (Kosaraju, iterative).
fn components(forward: &[BTreeSet<usize>]) -> Vec<usize> {
    let count = forward.len();
    let mut seen = vec![false; count];
    let mut order = Vec::with_capacity(count);
    for start in 0..count {
        if seen.get(start).copied().unwrap_or(true) {
            continue;
        }
        if let Some(flag) = seen.get_mut(start) {
            *flag = true;
        }
        let mut stack = vec![(
            start,
            forward
                .get(start)
                .map(|next| next.iter().copied().collect::<Vec<_>>())
                .unwrap_or_default(),
            0_usize,
        )];
        while let Some((node, next, at)) = stack.last_mut() {
            let node = *node;
            if let Some(child) = next.get(*at).copied() {
                *at += 1;
                if !seen.get(child).copied().unwrap_or(true) {
                    if let Some(flag) = seen.get_mut(child) {
                        *flag = true;
                    }
                    let children = forward
                        .get(child)
                        .map(|next| next.iter().copied().collect::<Vec<_>>())
                        .unwrap_or_default();
                    stack.push((child, children, 0));
                }
            } else {
                order.push(node);
                stack.pop();
            }
        }
    }
    let mut backward = vec![Vec::new(); count];
    for (from, targets) in forward.iter().enumerate() {
        for to in targets {
            if let Some(sources) = backward.get_mut(*to) {
                sources.push(from);
            }
        }
    }
    let mut component = vec![usize::MAX; count];
    for (label, &root) in order.iter().rev().enumerate() {
        if component
            .get(root)
            .is_none_or(|assigned| *assigned != usize::MAX)
        {
            continue;
        }
        let mut stack = vec![root];
        if let Some(slot) = component.get_mut(root) {
            *slot = label;
        }
        while let Some(node) = stack.pop() {
            for previous in backward.get(node).into_iter().flatten() {
                if component.get(*previous) == Some(&usize::MAX) {
                    if let Some(slot) = component.get_mut(*previous) {
                        *slot = label;
                    }
                    stack.push(*previous);
                }
            }
        }
    }
    component
}

/// What modules read at load time, and which names they bind only as types, memoized.
struct Reads<'a> {
    modules: &'a Modules,
    sources: &'a Sources<'a>,
    load_time: BTreeMap<(usize, Version), BTreeSet<String>>,
    types: BTreeMap<(usize, Version), BTreeSet<String>>,
}

impl<'a> Reads<'a> {
    fn new(modules: &'a Modules, sources: &'a Sources<'a>) -> Self {
        Self {
            modules,
            sources,
            load_time: BTreeMap::new(),
            types: BTreeMap::new(),
        }
    }

    /// The value bindings `importer` takes from `loaded` and reads while it loads.
    fn values(&mut self, importer: usize, loaded: usize, version: Version) -> BTreeSet<String> {
        let Some(carried) = self
            .modules
            .graph(version)
            .carried
            .get(&(importer, loaded))
            .cloned()
        else {
            return BTreeSet::new();
        };
        let wanted = carried
            .iter()
            .filter(|binding| !binding.local.is_empty() && !binding.type_only)
            .collect::<Vec<_>>();
        if wanted.is_empty() {
            return BTreeSet::new();
        }
        let read = self.read_at_load(importer, version).clone();
        let types = self.types_of(loaded, version).clone();
        wanted
            .into_iter()
            .filter(|binding| read.contains(&binding.local) && !types.contains(&binding.imported))
            .map(|binding| binding.local.clone())
            .collect()
    }

    fn read_at_load(&mut self, file: usize, version: Version) -> &BTreeSet<String> {
        let (modules, sources) = (self.modules, self.sources);
        self.load_time.entry((file, version)).or_insert_with(|| {
            let name = modules.name(file);
            sources
                .text(name, version)
                .map(|text| load_time::names(name, &text))
                .unwrap_or_default()
        })
    }

    /// The names `file` declares as a TypeScript interface or type alias.
    fn types_of(&mut self, file: usize, version: Version) -> &BTreeSet<String> {
        let (modules, sources) = (self.modules, self.sources);
        self.types.entry((file, version)).or_insert_with(|| {
            let name = modules.name(file);
            sources
                .text(name, version)
                .and_then(|text| weavatrix_parse::extract_path(name, &text))
                .map(|facts| {
                    facts
                        .declarations
                        .into_iter()
                        .filter(|declaration| {
                            matches!(
                                declaration.kind,
                                weavatrix_parse::DeclarationKind::Interface
                                    | weavatrix_parse::DeclarationKind::TypeAlias
                            )
                        })
                        .map(|declaration| declaration.name)
                        .collect()
                })
                .unwrap_or_default()
        })
    }
}
