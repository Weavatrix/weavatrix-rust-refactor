//! Rust associated functions and methods, named by a path through their type.
//!
//! A method is in no module's scope: `name` alone never reaches it. It is named by a path whose
//! last segment is its type — `Type::name`, `crate::a::Type::name`, `Alias::name` after
//! `use a::Type as Alias`, `Self::name` inside an `impl` of the type, `<Type>::name` — or called
//! on a value, `x.name(..)`. The type segment resolves like any other Rust name, from the file's
//! items, `use` leaves and globs and the module path written before it, so a path either reaches
//! the owning type (the site is the method), provably names another type, trait or module (the
//! site is some other item), or cannot be resolved here and is left to the repository net.
//!
//! A `.name(..)` call needs its receiver's type, which no parse has; those sites are judged by
//! the caller (see `rename_calls`). A bare `name`, a field access `x.name` and a `name` declared
//! by another `fn` are never this method.

use super::{
    BinderKind, ModulePath, Namespaces, Parsed, Reach, Resolved, RustFile, Wanted, expand,
    file_labels, file_module, library_name, module_at, parse, parse_with, path_before, reach,
    resolve,
};
use crate::lexical::Occurrence;
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;
use syn::visit::Visit;
use weavatrix_rust::RepositoryState;

const TYPES: Namespaces = Namespaces {
    values: false,
    types: true,
};

/// One module-level `impl` block.
#[derive(Debug, Clone)]
pub(super) struct ImplBlock {
    /// Byte range of the whole block.
    range: (usize, usize),
    /// The self type as a plain path (`Type`, `crate::a::Type`, generic arguments dropped);
    /// `None` for a reference, a tuple, a qualified path or anything else.
    self_path: Option<Vec<String>>,
    /// Where the self type is written.
    self_at: usize,
    /// `impl Trait for Type`.
    trait_impl: bool,
    /// The functions it declares: name, the name's byte offset, and whether it takes `self`.
    fns: Vec<(String, usize, bool)>,
}

/// How a method is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::operations) enum Shape {
    /// In an inherent `impl` of a type; `receiver` when it takes `self`.
    Inherent { receiver: bool },
    /// In a trait, or in an `impl Trait for Type`.
    Trait,
    /// Not found in any `impl` or trait the parse saw.
    Unknown,
}

/// What a rename of a Rust associated function or method is looking for.
pub(in crate::operations) struct MethodWanted<'a> {
    /// The file declaring the method, and the byte offset of its name there.
    pub declaring: &'a str,
    pub declared: usize,
    pub name: &'a str,
    /// The code occurrences of the name, by file, as the caller already found them.
    pub occurrences: &'a BTreeMap<String, Vec<Occurrence>>,
    /// Code-only texts the caller already computed, by file.
    pub codes: &'a BTreeMap<String, String>,
}

/// What the paths to a method proved.
#[derive(Default)]
pub(in crate::operations) struct MethodSites {
    /// `Type::name`, `Self::name` and `<Type>::name` paths through the owning type.
    pub sites: Vec<(String, usize)>,
    /// Occurrences that provably name something else: another type's or a trait's item, a
    /// free function, a field, a binding, a declaration.
    pub other: BTreeSet<(String, usize)>,
}

/// Records what one module-level item says about methods: `impl` and `trait` blocks, and the
/// target of a type alias.
pub(super) fn note_item(item: &syn::Item, parsed: &mut Parsed) {
    match item {
        syn::Item::Impl(block) => {
            let range = block.span().byte_range();
            let fns = block
                .items
                .iter()
                .filter_map(|item| match item {
                    syn::ImplItem::Fn(function) => Some((
                        function.sig.ident.to_string(),
                        function.sig.ident.span().byte_range().start,
                        function.sig.receiver().is_some(),
                    )),
                    _ => None,
                })
                .collect();
            parsed.impls.push(ImplBlock {
                range: (range.start, range.end),
                self_path: plain_path(&block.self_ty),
                self_at: block.self_ty.span().byte_range().start,
                trait_impl: block.trait_.is_some(),
                fns,
            });
        }
        syn::Item::Trait(item) => {
            let range = item.span().byte_range();
            parsed.traits.push((range.start, range.end));
        }
        syn::Item::Type(alias) => {
            let mut names = Names::default();
            names.visit_type(&alias.ty);
            parsed.aliases.push((
                alias.ident.span().byte_range().start,
                alias.ident.to_string(),
                names.0,
            ));
        }
        _ => {}
    }
}

/// Every identifier a type mentions.
#[derive(Default)]
struct Names(Vec<String>);

impl<'ast> Visit<'ast> for Names {
    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        self.0.push(ident.to_string());
    }
}

/// A type written as a plain path, its segments' names; `None` for anything else.
fn plain_path(ty: &syn::Type) -> Option<Vec<String>> {
    match ty {
        syn::Type::Path(path) if path.qself.is_none() && path.path.leading_colon.is_none() => Some(
            path.path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect(),
        ),
        syn::Type::Paren(inner) => plain_path(&inner.elem),
        syn::Type::Group(inner) => plain_path(&inner.elem),
        _ => None,
    }
}

/// The `impl` block declaring the function named `name` at byte `declared`.
fn declaring_block<'p>(parsed: &'p Parsed, declared: usize, name: &str) -> Option<&'p ImplBlock> {
    parsed.impls.iter().find(|block| {
        block
            .fns
            .iter()
            .any(|(ident, at, _)| *at == declared && ident == name)
    })
}

fn shape_in(parsed: &Parsed, declared: usize, name: &str) -> (Shape, Option<String>) {
    match declaring_block(parsed, declared, name) {
        Some(block) if block.trait_impl => (Shape::Trait, None),
        Some(block) => (
            Shape::Inherent {
                receiver: block
                    .fns
                    .iter()
                    .any(|(_, at, receiver)| *at == declared && *receiver),
            },
            block
                .self_path
                .as_ref()
                .and_then(|path| path.last().cloned()),
        ),
        None if parsed
            .traits
            .iter()
            .any(|(start, end)| *start <= declared && declared < *end) =>
        {
            (Shape::Trait, None)
        }
        None => (Shape::Unknown, None),
    }
}

/// How the method declared at byte `declared` of `source` is declared, and the name of the type
/// an inherent `impl` gives it.
pub(in crate::operations) fn owner_of_method(
    source: &str,
    declared: usize,
    name: &str,
) -> (Shape, Option<String>) {
    crate::lexical::on_fresh_thread(|| {
        let parsed = parse(source);
        proc_macro2::extra::invalidate_current_thread_spans();
        parsed.map(|parsed| shape_in(&parsed, declared, name))
    })
    .flatten()
    .unwrap_or((Shape::Unknown, None))
}

/// The paths in `sources` that name the method in `wanted` through its type, and the occurrences
/// that provably name something else. `sources` has to hold the files mentioning the type's name
/// too, so the `use` items and re-exports reaching the type are read.
pub(in crate::operations) fn method_sites(
    state: &RepositoryState,
    wanted: &MethodWanted<'_>,
    sources: &BTreeMap<String, String>,
) -> MethodSites {
    let files = file_labels(state);
    let Some(base) = file_module(wanted.declaring, &files) else {
        return MethodSites::default();
    };
    let library = library_name(state, &base.krate);
    let mut modules = files
        .iter()
        .filter_map(|label| file_module(label, &files))
        .collect::<Vec<_>>();
    crate::lexical::on_fresh_thread(|| {
        let parsed = parse_with(sources, &files, wanted.codes);
        for file in &parsed {
            modules.extend(
                file.parsed
                    .modules
                    .iter()
                    .map(|(_, _, inside)| file.module(inside)),
            );
        }
        let library = library.as_deref().map(|name| (name, base.krate.as_str()));
        judge_all(&parsed, wanted, library, &modules)
    })
    .unwrap_or_default()
}

fn judge_all(
    parsed: &[RustFile<'_>],
    wanted: &MethodWanted<'_>,
    library: Option<(&str, &str)>,
    modules: &[ModulePath],
) -> MethodSites {
    let mut found = MethodSites::default();
    let Some(declaring) = parsed.iter().find(|file| file.path == wanted.declaring) else {
        return found;
    };
    let Some(block) = declaring_block(&declaring.parsed, wanted.declared, wanted.name) else {
        return found;
    };
    if block.trait_impl {
        return found;
    }
    let judge = Judge {
        owner: owner_type(parsed, declaring, block, library, modules),
    };
    for file in parsed {
        let Some(occurrences) = wanted.occurrences.get(file.path) else {
            continue;
        };
        for occurrence in occurrences {
            let at = occurrence.start;
            if !occurrence.context.is_code()
                || (file.path == wanted.declaring && at == wanted.declared)
            {
                continue;
            }
            let key = (file.path.to_owned(), at);
            match judge.judge(file, at, occurrence.end) {
                Verdict::Site => found.sites.push(key),
                Verdict::Other => {
                    found.other.insert(key);
                }
                Verdict::Call | Verdict::Unknown => {}
            }
        }
    }
    found
}

/// The one type item the `impl` block's self type resolves to, among the same-named type items
/// of the parsed files.
fn owner_type<'a>(
    parsed: &'a [RustFile<'a>],
    declaring: &RustFile<'_>,
    block: &ImplBlock,
    library: Option<(&'a str, &'a str)>,
    modules: &'a [ModulePath],
) -> Option<Owner<'a>> {
    let path = block.self_path.as_ref()?;
    let name = path.last()?;
    let mut proven = Vec::new();
    for file in parsed {
        for item in file
            .parsed
            .items
            .iter()
            .filter(|item| item.ident == *name && item.types && !item.module)
        {
            let Some(owner) = Owner::new(
                Known {
                    parsed,
                    modules,
                    library,
                },
                file,
                item.offset,
                &item.ident,
            ) else {
                continue;
            };
            if owner.type_at(declaring, block.self_at, path) == TypeVerdict::Ours {
                proven.push(owner);
            }
        }
    }
    if proven.len() == 1 {
        proven.pop()
    } else {
        None
    }
}

/// What one occurrence of the method's name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// A path through the owning type.
    Site,
    /// Provably something else.
    Other,
    /// `.name(..)`: a method call on a value of unknown type.
    Call,
    /// Unresolved.
    Unknown,
}

/// What a type path names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeVerdict {
    Ours,
    Elsewhere,
    Unknown,
}

/// What every path is resolved against: the parsed files, every module of the repository, and
/// the library's name.
#[derive(Clone, Copy)]
struct Known<'a> {
    parsed: &'a [RustFile<'a>],
    modules: &'a [ModulePath],
    library: Option<(&'a str, &'a str)>,
}

/// The owning type: where it is declared, every module it can be named through, and the other
/// names it may go by.
struct Owner<'a> {
    parsed: &'a [RustFile<'a>],
    modules: &'a [ModulePath],
    name: &'a str,
    file: &'a str,
    offset: usize,
    reach: Reach,
    library: Option<(&'a str, &'a str)>,
    /// `use .. as X` leaves of the type and `type X = ..` aliases mentioning it.
    aliases: BTreeSet<String>,
    /// Modules declaring a different type item of the same name.
    others: Vec<ModulePath>,
}

impl<'a> Owner<'a> {
    fn new(known: Known<'a>, file: &'a RustFile<'a>, offset: usize, name: &'a str) -> Option<Self> {
        let Known {
            parsed,
            modules,
            library,
        } = known;
        let wanted = Wanted {
            declaring: file.path,
            declared: offset,
            name,
            namespaces: TYPES,
            function: false,
        };
        let reach = reach(parsed, &wanted, library)?;
        let mut aliases = BTreeSet::new();
        let mut others = Vec::new();
        for other in parsed {
            for leaf in &other.parsed.leaves {
                if leaf.ident == name && !leaf.binds {
                    aliases.insert(leaf.local.clone());
                }
            }
            for (_, alias, mentions) in &other.parsed.aliases {
                if mentions.iter().any(|mention| mention == name) {
                    aliases.insert(alias.clone());
                }
            }
            for binder in &other.parsed.locals.binders {
                if let BinderKind::Use { ident, .. } = &binder.kind
                    && ident == name
                    && binder.ident != name
                {
                    aliases.insert(binder.ident.clone());
                }
            }
            for item in &other.parsed.items {
                if item.ident == name
                    && item.types
                    && !item.module
                    && !(other.path == file.path && item.offset == offset)
                {
                    others.push(other.module(&item.inside));
                }
            }
        }
        Some(Self {
            parsed,
            modules,
            name,
            file: file.path,
            offset,
            reach,
            library,
            aliases,
            others,
        })
    }

    /// Whether `ident` may be another name of the type.
    fn known(&self, ident: &str) -> bool {
        ident == self.name || self.aliases.contains(ident)
    }

    /// The type path `path` written at `at` of `file`.
    fn type_at(&self, file: &RustFile<'_>, at: usize, path: &[String]) -> TypeVerdict {
        let Some((last, head)) = path.split_last() else {
            return TypeVerdict::Unknown;
        };
        if head.is_empty() {
            return self.bare(file, at, last);
        }
        let inside = module_at(&file.parsed, at);
        let expanded = expand(&file.parsed, inside, head);
        let module = resolve(&file.module(inside), &expanded, self.library);
        self.in_module(file, &expanded, module.as_ref(), last)
    }

    /// `ident` named through the module path `written` (already expanded), which resolved to
    /// `module`.
    fn in_module(
        &self,
        file: &RustFile<'_>,
        written: &[String],
        module: Option<&ModulePath>,
        ident: &str,
    ) -> TypeVerdict {
        let local = written.first().is_some_and(|first| {
            matches!(first.as_str(), "crate" | "self" | "super")
                || self.library.is_some_and(|(library, _)| library == first)
                || file
                    .parsed
                    .items
                    .iter()
                    .any(|item| item.module && item.ident == *first)
        });
        if !local {
            // Another crate's item: never this repository's type.
            return TypeVerdict::Elsewhere;
        }
        let Some(module) = module else {
            return TypeVerdict::Unknown;
        };
        if ident == "self" {
            return TypeVerdict::Elsewhere;
        }
        if ident == self.name {
            return if self.reach.targets.contains(module) {
                TypeVerdict::Ours
            } else if self.others.contains(module) {
                TypeVerdict::Elsewhere
            } else {
                TypeVerdict::Unknown
            };
        }
        if self.aliases.contains(ident) {
            return TypeVerdict::Unknown;
        }
        let mut named = module.clone();
        named.segments.push(ident.to_owned());
        if self.modules.contains(&named) {
            // A module: `a::name` is a free function of it, never a method.
            return TypeVerdict::Elsewhere;
        }
        self.declared_in(module, ident)
    }

    /// Whether `module` declares `ident` as an item that is not a type alias: then a path to it
    /// names that item, never this type.
    fn declared_in(&self, module: &ModulePath, ident: &str) -> TypeVerdict {
        for file in self.parsed {
            for item in file.parsed.items.iter().filter(|item| item.ident == ident) {
                if file.module(&item.inside) != *module {
                    continue;
                }
                let alias = file
                    .parsed
                    .aliases
                    .iter()
                    .any(|(offset, ..)| *offset == item.offset);
                return if alias {
                    TypeVerdict::Unknown
                } else {
                    TypeVerdict::Elsewhere
                };
            }
        }
        TypeVerdict::Unknown
    }

    /// A single-segment type name, resolved through the scopes at `at`.
    fn bare(&self, file: &RustFile<'_>, at: usize, ident: &str) -> TypeVerdict {
        match file.parsed.resolve(ident, at, TYPES, &BTreeSet::new()) {
            Resolved::Item(offset) => {
                if file.path == self.file && offset == self.offset {
                    TypeVerdict::Ours
                } else if file
                    .parsed
                    .aliases
                    .iter()
                    .any(|(alias, ..)| *alias == offset)
                {
                    TypeVerdict::Unknown
                } else {
                    TypeVerdict::Elsewhere
                }
            }
            Resolved::Leaf(offset) => {
                if self.reach.leaves.contains(&(file.path.to_owned(), offset)) {
                    return TypeVerdict::Ours;
                }
                let Some(leaf) = file.parsed.leaves.iter().find(|leaf| leaf.offset == offset)
                else {
                    return TypeVerdict::Unknown;
                };
                let prefix = expand(&file.parsed, &leaf.inside, &leaf.prefix);
                let module = resolve(&file.module(&leaf.inside), &prefix, self.library);
                self.in_module(file, &prefix, module.as_ref(), &leaf.ident)
            }
            Resolved::Block(index) => match file.parsed.binder(index).map(|binder| &binder.kind) {
                Some(BinderKind::Use { prefix, ident, .. }) => {
                    let inside = module_at(&file.parsed, at);
                    let prefix = expand(&file.parsed, inside, prefix);
                    let module = resolve(&file.module(inside), &prefix, self.library);
                    self.in_module(file, &prefix, module.as_ref(), ident)
                }
                // A block-level item: a type alias there is not told apart from a struct.
                _ => TypeVerdict::Unknown,
            },
            Resolved::Glob => {
                let globbed = self
                    .reach
                    .globbed
                    .contains(&(file.path.to_owned(), module_at(&file.parsed, at).to_vec()));
                if ident == self.name && globbed {
                    TypeVerdict::Ours
                } else if self.known(ident) {
                    TypeVerdict::Unknown
                } else {
                    TypeVerdict::Elsewhere
                }
            }
            Resolved::Outside | Resolved::Local(_) => {
                if self.known(ident) {
                    TypeVerdict::Unknown
                } else {
                    TypeVerdict::Elsewhere
                }
            }
        }
    }
}

/// Judges occurrences against the owning type, when one was found.
struct Judge<'a> {
    owner: Option<Owner<'a>>,
}

impl Judge<'_> {
    fn judge(&self, file: &RustFile<'_>, at: usize, end: usize) -> Verdict {
        let locals = &file.parsed.locals;
        if locals.opaque(at) || locals.invoked(at) {
            return Verdict::Unknown;
        }
        let code = &file.code;
        let head = code[..at].trim_end();
        if head.ends_with('.') && !head.ends_with("..") {
            let tail = code[end..].trim_start();
            return if tail.starts_with('(') || tail.starts_with("::<") {
                Verdict::Call
            } else {
                // A field: `x.name` never reads a method.
                Verdict::Other
            };
        }
        let verdict = match path_before(code, at) {
            // A bare name: a method is in no scope, so this is a local, an item, a field label or
            // a declaration of something else.
            Some(prefix) if prefix.is_empty() => return Verdict::Other,
            Some(prefix) if prefix == ["Self"] => self.self_type(file, at),
            Some(prefix) => self.type_at(file, at, &prefix),
            None => self.angle(file, at),
        };
        match verdict {
            TypeVerdict::Ours => Verdict::Site,
            TypeVerdict::Elsewhere => Verdict::Other,
            TypeVerdict::Unknown => Verdict::Unknown,
        }
    }

    fn type_at(&self, file: &RustFile<'_>, at: usize, path: &[String]) -> TypeVerdict {
        self.owner
            .as_ref()
            .map_or(TypeVerdict::Unknown, |owner| owner.type_at(file, at, path))
    }

    /// `Self::name`: the self type of the innermost `impl` around it. In a trait's default body
    /// `Self` is whatever implements the trait, which no parse can tell.
    fn self_type(&self, file: &RustFile<'_>, at: usize) -> TypeVerdict {
        let block = file
            .parsed
            .impls
            .iter()
            .filter(|block| block.range.0 <= at && at < block.range.1)
            .min_by_key(|block| block.range.1 - block.range.0);
        match block.and_then(|block| block.self_path.as_ref().map(|path| (block, path))) {
            Some((block, path)) => self.type_at(file, block.self_at, path),
            None => TypeVerdict::Unknown,
        }
    }

    /// `<Type>::name` or `<Type as Trait>::name`. The second names the trait's item.
    fn angle(&self, file: &RustFile<'_>, at: usize) -> TypeVerdict {
        let code = &file.code;
        let Some(head) = code[..at].trim_end().strip_suffix("::") else {
            return TypeVerdict::Unknown;
        };
        let head = head.trim_end();
        if !head.ends_with('>') {
            return TypeVerdict::Unknown;
        }
        let mut depth = 0_usize;
        let mut open = None;
        for (index, byte) in head.bytes().enumerate().rev() {
            match byte {
                b'>' => depth += 1,
                b'<' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        open = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(open) = open else {
            return TypeVerdict::Unknown;
        };
        let before = head[..open].trim_end();
        if let Some(path) = before.strip_suffix("::") {
            // `Maker::<u8>::name`: a turbofish on the type, whose path is written before it.
            let path = path.trim_end();
            let start = path
                .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
                .map_or(0, |index| index + 1);
            let ident = &path[start..];
            let Some(mut segments) = path_before(code, start).filter(|_| !ident.is_empty()) else {
                return TypeVerdict::Unknown;
            };
            segments.push(ident.to_owned());
            if segments == ["Self"] {
                return self.self_type(file, at);
            }
            return self.type_at(file, at, &segments);
        }
        if before.ends_with(|character: char| character.is_alphanumeric() || character == '_') {
            // `Type<T>::name`: generic arguments, not a qualified self type.
            return TypeVerdict::Unknown;
        }
        let inner = &head[open + 1..head.len() - 1];
        if inner.split_whitespace().any(|word| word == "as") {
            return TypeVerdict::Elsewhere;
        }
        // `<Maker<u8>>::name`: the type's generic arguments do not change which type it is.
        let inner = inner.split('<').next().unwrap_or_default();
        let segments = inner
            .split("::")
            .map(str::trim)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let plain = segments.iter().all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|character| character.is_alphanumeric() || character == '_')
        });
        if !plain {
            return TypeVerdict::Unknown;
        }
        if segments == ["Self"] {
            return self.self_type(file, at);
        }
        self.type_at(file, at, &segments)
    }
}
