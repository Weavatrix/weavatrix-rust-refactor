//! What one Rust file declares at its top level, and the types it names resolved through it.
//!
//! Two methods whose bodies read `self.size` agree only when `size` has the same type in both.
//! The text does not say that: `type Unit = u32;` in one module and `type Unit = u64;` in another
//! spell different types the same way. So every type a shared helper would name is resolved
//! through the aliases, imports and local items of the module it is written in, and compared by
//! what it resolves to. A name that resolves to nothing here (a glob import, a macro-made item)
//! stays unresolved, and the caller must not treat it as agreeing with anything.
//!
//! Every `cfg` a resolution passes through is kept with it: a helper that names a
//! `#[cfg(test)] use` exists only in test builds, and placing it unconditionally breaks the
//! normal one.

use crate::operations::edits::module_path;
use crate::operations::helper_qualifiers::Enclosing;
use std::collections::{BTreeMap, BTreeSet};
use syn::spanned::Spanned;

/// Primitive and prelude types that need no import.
const BUILTIN: [&str; 18] = [
    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32",
    "f64", "bool", "char", "str", "String",
];

/// Resolved types known to be `Copy`, so reading one out of `&self` copies it.
const COPY: [&str; 21] = [
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f32",
    "f64",
    "bool",
    "char",
    "()",
    "std::time::Duration",
    "core::time::Duration",
    "std::time::Instant",
    "std::time::SystemTime",
];

/// How a method takes `self`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Receiver {
    /// `&self`
    Shared,
    /// `&mut self`
    Mut,
    /// `self`, `mut self`, `self: Box<Self>` or no receiver.
    Other,
}

/// Where a method sits: how it borrows `self` and the `cfg` conditions it is compiled under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MethodContext {
    pub receiver: Receiver,
    /// The `cfg` attributes on its impl block and on the method itself, sorted.
    pub cfgs: Vec<String>,
    /// The generic parameters of its impl block and of the method: `T`, `'a`, `N`.
    pub generics: Vec<String>,
    /// Whether the method is `const fn` or `unsafe fn`, or enables a target feature.
    pub enclosing: Enclosing,
}

/// A type resolved to the item it names, with the `cfg` attributes passed on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Resolved {
    pub key: String,
    pub cfgs: Vec<String>,
}

/// A struct's named fields with their written types.
pub(super) type Fields = Vec<(String, syn::Type)>;

/// What one module declares under a struct name.
pub(super) enum StructLookup<'a> {
    /// No struct of that name here.
    Missing,
    /// More than one, as `cfg` variants: which one a method sees cannot be told.
    Ambiguous,
    Fields(&'a [(String, syn::Type)]),
}

#[derive(Debug, Clone)]
struct Binding<T> {
    value: T,
    cfgs: Vec<String>,
}

/// One parsed Rust file.
pub(super) struct RustModule {
    /// `crate::a::b`, when the file's path names a module.
    path: Option<String>,
    aliases: BTreeMap<String, Binding<syn::Type>>,
    /// Types and modules defined here, with their `cfg` attributes.
    locals: BTreeMap<String, Vec<String>>,
    modules: BTreeSet<String>,
    /// What each `use` binds; `None` when two imports bind the same name.
    imports: BTreeMap<String, Option<Binding<Vec<String>>>>,
    /// Structs by name with their named fields; `None` when the name is declared twice.
    structs: BTreeMap<String, Option<Fields>>,
    /// Methods of top-level impl blocks by (self type, method name).
    methods: BTreeMap<(String, String), Vec<MethodContext>>,
    /// Methods found only in impl blocks inside inline modules.
    nested: BTreeSet<(String, String)>,
    /// The file's own `#![cfg(...)]` attributes.
    inner_cfgs: Vec<String>,
    /// `mod name;` declarations, with the `cfg` attributes on each.
    children: BTreeMap<String, Vec<String>>,
    /// `mod name;` declarations visible only inside this module: private, `pub(super)`,
    /// `pub(in ...)`.
    closed_children: BTreeSet<String>,
    /// Generic parameter names of each struct.
    struct_generics: BTreeMap<String, Vec<String>>,
    /// The 1-based line ranges of the top-level `use` items.
    use_lines: Vec<(usize, usize)>,
    /// A glob import or a `use x as _;`, which binds nothing a reader could count uses of.
    opaque_imports: bool,
}

impl RustModule {
    /// Parses `source`, or `None` when `syn` cannot.
    pub(super) fn parse(file: &str, source: &str) -> Option<Self> {
        let parsed = syn::parse_file(source).ok()?;
        let mut module = Self {
            path: module_path(file),
            aliases: BTreeMap::new(),
            locals: BTreeMap::new(),
            modules: BTreeSet::new(),
            imports: BTreeMap::new(),
            structs: BTreeMap::new(),
            methods: BTreeMap::new(),
            nested: BTreeSet::new(),
            inner_cfgs: cfgs(&parsed.attrs),
            children: BTreeMap::new(),
            closed_children: BTreeSet::new(),
            struct_generics: BTreeMap::new(),
            use_lines: Vec::new(),
            opaque_imports: false,
        };
        for item in &parsed.items {
            module.add(item);
        }
        Some(module)
    }

    /// The file's own `#![cfg(...)]` attributes.
    pub(super) fn inner_cfgs(&self) -> &[String] {
        &self.inner_cfgs
    }

    /// The `cfg` attributes on `mod name;` here, or `None` when this file declares no such module.
    pub(super) fn child_cfgs(&self, name: &str) -> Option<&[String]> {
        self.children.get(name).map(Vec::as_slice)
    }

    /// Whether `mod name;` here is `pub` or `pub(crate)`, so the whole crate can reach into it.
    pub(super) fn child_is_open(&self, name: &str) -> bool {
        self.children.contains_key(name) && !self.closed_children.contains(name)
    }

    /// The generic parameter names of struct `name`.
    pub(super) fn struct_generics(&self, name: &str) -> &[String] {
        self.struct_generics.get(name).map_or(&[], Vec::as_slice)
    }

    /// The names the file's top-level `use` items bind.
    pub(super) fn import_names(&self) -> impl Iterator<Item = &str> {
        self.imports.keys().map(String::as_str)
    }

    /// Whether 1-based `line` lies inside a top-level `use` item.
    pub(super) fn in_use_item(&self, line: usize) -> bool {
        self.use_lines
            .iter()
            .any(|(first, last)| (*first..=*last).contains(&line))
    }

    /// Whether a glob import or a `use x as _;` binds names nothing here spells.
    pub(super) fn has_opaque_imports(&self) -> bool {
        self.opaque_imports
    }

    fn add(&mut self, item: &syn::Item) {
        match item {
            syn::Item::Type(alias) => {
                let name = alias.ident.to_string();
                if alias.generics.params.is_empty() {
                    self.aliases.insert(
                        name,
                        Binding {
                            value: (*alias.ty).clone(),
                            cfgs: cfgs(&alias.attrs),
                        },
                    );
                } else {
                    self.locals.insert(name, cfgs(&alias.attrs));
                }
            }
            syn::Item::Struct(item) => {
                self.locals
                    .insert(item.ident.to_string(), cfgs(&item.attrs));
                self.struct_generics
                    .insert(item.ident.to_string(), generic_names(&item.generics));
                let fields = named_fields(item);
                self.structs
                    .entry(item.ident.to_string())
                    .and_modify(|known| *known = None)
                    .or_insert(Some(fields));
            }
            syn::Item::Enum(item) => {
                self.locals
                    .insert(item.ident.to_string(), cfgs(&item.attrs));
            }
            syn::Item::Union(item) => {
                self.locals
                    .insert(item.ident.to_string(), cfgs(&item.attrs));
            }
            syn::Item::Trait(item) => {
                self.locals
                    .insert(item.ident.to_string(), cfgs(&item.attrs));
            }
            syn::Item::Use(item) => {
                let span = item.span();
                self.use_lines.push((span.start().line, span.end().line));
                self.add_use(&item.tree, &[], &cfgs(&item.attrs));
            }
            syn::Item::Impl(item) => self.add_impl(item),
            syn::Item::Mod(item) => {
                self.modules.insert(item.ident.to_string());
                if let Some((_, items)) = &item.content {
                    self.add_nested(items);
                } else {
                    self.add_child(item);
                }
            }
            _ => {}
        }
    }

    /// Records `mod name;`: the `cfg` it is compiled under and whether the crate can reach in.
    fn add_child(&mut self, item: &syn::ItemMod) {
        let name = item.ident.to_string();
        let open = match &item.vis {
            syn::Visibility::Public(_) => true,
            syn::Visibility::Restricted(restricted) => {
                restricted.in_token.is_none() && restricted.path.is_ident("crate")
            }
            syn::Visibility::Inherited => false,
        };
        if !open {
            self.closed_children.insert(name.clone());
        }
        self.children.insert(name, cfgs(&item.attrs));
    }

    fn add_use(&mut self, tree: &syn::UseTree, prefix: &[String], cfgs: &[String]) {
        match tree {
            syn::UseTree::Path(path) => {
                let mut longer = prefix.to_vec();
                longer.push(path.ident.to_string());
                self.add_use(&path.tree, &longer, cfgs);
            }
            syn::UseTree::Name(name) => {
                let ident = name.ident.to_string();
                if ident == "self" {
                    if let Some(last) = prefix.last() {
                        self.bind(last.clone(), prefix.to_vec(), cfgs);
                    }
                } else {
                    let mut full = prefix.to_vec();
                    full.push(ident.clone());
                    self.bind(ident, full, cfgs);
                }
            }
            syn::UseTree::Rename(rename) => {
                let local = rename.rename.to_string();
                if local == "_" {
                    self.opaque_imports = true;
                    return;
                }
                let mut full = prefix.to_vec();
                if rename.ident != "self" {
                    full.push(rename.ident.to_string());
                }
                self.bind(local, full, cfgs);
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.add_use(tree, prefix, cfgs);
                }
            }
            syn::UseTree::Glob(_) => self.opaque_imports = true,
        }
    }

    fn bind(&mut self, name: String, path: Vec<String>, cfgs: &[String]) {
        self.imports
            .entry(name)
            .and_modify(|known| *known = None)
            .or_insert(Some(Binding {
                value: path,
                cfgs: cfgs.to_vec(),
            }));
    }

    fn add_impl(&mut self, item: &syn::ItemImpl) {
        let Some(owner) = last_ident(&item.self_ty) else {
            return;
        };
        let outer = cfgs(&item.attrs);
        let impl_generics = generic_names(&item.generics);
        for member in &item.items {
            let syn::ImplItem::Fn(method) = member else {
                continue;
            };
            let mut all = outer.clone();
            all.extend(cfgs(&method.attrs));
            all.sort();
            all.dedup();
            let mut generics = impl_generics.clone();
            generics.extend(generic_names(&method.sig.generics));
            self.methods
                .entry((owner.clone(), method.sig.ident.to_string()))
                .or_default()
                .push(MethodContext {
                    receiver: receiver_of(&method.sig),
                    cfgs: all,
                    generics,
                    enclosing: Enclosing::of(&method.sig, &method.attrs),
                });
        }
    }

    fn add_nested(&mut self, items: &[syn::Item]) {
        for item in items {
            match item {
                syn::Item::Impl(item) => {
                    let Some(owner) = last_ident(&item.self_ty) else {
                        continue;
                    };
                    for member in &item.items {
                        if let syn::ImplItem::Fn(method) = member {
                            self.nested
                                .insert((owner.clone(), method.sig.ident.to_string()));
                        }
                    }
                }
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        self.add_nested(items);
                    }
                }
                _ => {}
            }
        }
    }

    /// The one top-level impl method `owner::name`, or why there is not exactly one.
    pub(super) fn method(&self, owner: &str, name: &str) -> Result<&MethodContext, &'static str> {
        let key = (owner.to_owned(), name.to_owned());
        match self.methods.get(&key).map(Vec::as_slice) {
            Some([only]) => Ok(only),
            Some([_, _, ..]) => Err("the type declares the method more than once (cfg variants)"),
            _ if self.nested.contains(&key) => Err(
                "the method sits in an inline module, where a file-level helper is out of scope",
            ),
            _ => Err("the method's impl block is not at the top level of its file"),
        }
    }

    /// What this module declares under the struct name `name`.
    pub(super) fn struct_fields(&self, name: &str) -> StructLookup<'_> {
        match self.structs.get(name) {
            None => StructLookup::Missing,
            Some(None) => StructLookup::Ambiguous,
            Some(Some(fields)) => StructLookup::Fields(fields),
        }
    }

    /// The type `ty` names when written in this module, or `None` when that cannot be told.
    pub(super) fn resolve(&self, ty: &syn::Type) -> Option<Resolved> {
        self.resolve_within(ty, 0)
    }

    fn resolve_within(&self, ty: &syn::Type, depth: usize) -> Option<Resolved> {
        if depth > 8 {
            return None;
        }
        match ty {
            syn::Type::Path(path) if path.qself.is_none() => self.resolve_path(&path.path, depth),
            syn::Type::Reference(reference) => {
                // A named lifetime other than 'static would have to be declared on the helper.
                if reference
                    .lifetime
                    .as_ref()
                    .is_some_and(|lifetime| lifetime.ident != "static")
                {
                    return None;
                }
                let inner = self.resolve_within(&reference.elem, depth + 1)?;
                let marker = if reference.mutability.is_some() {
                    "&mut "
                } else {
                    "&"
                };
                Some(Resolved {
                    key: format!("{marker}{}", inner.key),
                    cfgs: inner.cfgs,
                })
            }
            syn::Type::Slice(slice) => {
                let inner = self.resolve_within(&slice.elem, depth + 1)?;
                Some(Resolved {
                    key: format!("[{}]", inner.key),
                    cfgs: inner.cfgs,
                })
            }
            syn::Type::Paren(paren) => self.resolve_within(&paren.elem, depth + 1),
            syn::Type::Tuple(tuple) if tuple.elems.is_empty() => Some(plain("()".to_owned())),
            _ => None,
        }
    }

    fn resolve_path(&self, path: &syn::Path, depth: usize) -> Option<Resolved> {
        if path
            .segments
            .iter()
            .any(|segment| !matches!(segment.arguments, syn::PathArguments::None))
        {
            return None;
        }
        let segments = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        if path.leading_colon.is_some() {
            return Some(plain(segments.join("::")));
        }
        let (first, rest) = segments.split_first()?;
        if first == "Self" {
            // `Self::Out` names an associated type of whichever impl it is written in.
            return None;
        }
        if rest.is_empty() {
            return self.resolve_name(first, depth);
        }
        if let Some(import) = self.imports.get(first) {
            let binding = import.as_ref()?;
            let base = self.absolute(&binding.value)?;
            return Some(Resolved {
                key: format!("{base}::{}", rest.join("::")),
                cfgs: binding.cfgs.clone(),
            });
        }
        self.absolute(&segments).map(plain)
    }

    fn resolve_name(&self, name: &str, depth: usize) -> Option<Resolved> {
        if let Some(alias) = self.aliases.get(name) {
            let mut resolved = self.resolve_within(&alias.value, depth + 1)?;
            resolved.cfgs.extend(alias.cfgs.iter().cloned());
            return Some(resolved);
        }
        if let Some(cfgs) = self.locals.get(name) {
            return Some(Resolved {
                key: format!("{}::{name}", self.path.as_deref()?),
                cfgs: cfgs.clone(),
            });
        }
        if let Some(import) = self.imports.get(name) {
            let binding = import.as_ref()?;
            return Some(Resolved {
                key: self.absolute(&binding.value)?,
                cfgs: binding.cfgs.clone(),
            });
        }
        BUILTIN.contains(&name).then(|| plain(name.to_owned()))
    }

    /// A path as the crate sees it from anywhere: `super::x::Y` from `crate::a::b` is
    /// `crate::a::x::Y`. An unknown first segment is an external crate and stays as written.
    fn absolute(&self, segments: &[String]) -> Option<String> {
        let first = segments.first()?;
        match first.as_str() {
            "crate" | "std" | "core" | "alloc" => Some(segments.join("::")),
            "self" | "super" => {
                let mut base = self
                    .path
                    .as_deref()?
                    .split("::")
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                let mut rest = segments;
                while let Some((head, tail)) = rest.split_first() {
                    match head.as_str() {
                        "self" => {}
                        "super" if base.len() > 1 => {
                            base.pop();
                        }
                        "super" => return None,
                        _ => break,
                    }
                    rest = tail;
                }
                base.extend(rest.iter().cloned());
                Some(base.join("::"))
            }
            _ if self.modules.contains(first) => Some(format!(
                "{}::{}",
                self.path.as_deref()?,
                segments.join("::")
            )),
            _ => Some(segments.join("::")),
        }
    }
}

/// Whether a resolved type is known to be `Copy`: a primitive, a shared reference, or one of a
/// few `std` value types. Anything else may move, so it is never read out of `self` by value.
pub(super) fn is_copy(key: &str) -> bool {
    (key.starts_with('&') && !key.starts_with("&mut ")) || COPY.contains(&key)
}

fn plain(key: String) -> Resolved {
    Resolved {
        key,
        cfgs: Vec::new(),
    }
}

/// The `cfg` attributes in `attrs`, as `cfg(...)` text.
fn cfgs(attrs: &[syn::Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"))
        .filter_map(|attribute| match &attribute.meta {
            syn::Meta::List(list) => Some(format!("cfg({})", list.tokens)),
            _ => None,
        })
        .collect()
}

/// The names of generic parameters: `T`, `N` and, with their quote, `'a`.
fn generic_names(generics: &syn::Generics) -> Vec<String> {
    generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Type(param) => param.ident.to_string(),
            syn::GenericParam::Lifetime(param) => format!("'{}", param.lifetime.ident),
            syn::GenericParam::Const(param) => param.ident.to_string(),
        })
        .collect()
}

fn last_ident(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

fn receiver_of(signature: &syn::Signature) -> Receiver {
    match signature.inputs.first() {
        Some(syn::FnArg::Receiver(receiver)) => match &receiver.kind {
            syn::ReceiverKind::Reference(_, _, None) => Receiver::Shared,
            syn::ReceiverKind::Reference(_, _, Some(_)) => Receiver::Mut,
            _ => Receiver::Other,
        },
        _ => Receiver::Other,
    }
}

fn named_fields(item: &syn::ItemStruct) -> Fields {
    let syn::Fields::Named(named) = &item.fields else {
        return Vec::new();
    };
    named
        .named
        .iter()
        .filter_map(|field| {
            field
                .ident
                .as_ref()
                .map(|name| (name.to_string(), field.ty.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Receiver, RustModule, is_copy};

    fn key(module: &RustModule, ty: &str) -> Option<String> {
        let ty: syn::Type = syn::parse_str(ty).expect("type");
        module.resolve(&ty).map(|resolved| resolved.key)
    }

    #[test]
    fn aliases_imports_and_local_items_resolve_to_what_they_name() {
        let source = "use std::time::Duration;\nuse super::beta::{Shout as Loud, self};\n\
                      pub type Unit = u32;\npub struct Rect { pub w: Unit }\nmod inner {}\n";
        let module = RustModule::parse("src/fx/alpha.rs", source).expect("parses");
        assert_eq!(key(&module, "Unit").as_deref(), Some("u32"));
        assert_eq!(key(&module, "&Unit").as_deref(), Some("&u32"));
        assert_eq!(
            key(&module, "Duration").as_deref(),
            Some("std::time::Duration")
        );
        assert_eq!(
            key(&module, "Loud").as_deref(),
            Some("crate::fx::beta::Shout")
        );
        assert_eq!(
            key(&module, "beta::Other").as_deref(),
            Some("crate::fx::beta::Other")
        );
        assert_eq!(
            key(&module, "Rect").as_deref(),
            Some("crate::fx::alpha::Rect")
        );
        assert_eq!(
            key(&module, "inner::X").as_deref(),
            Some("crate::fx::alpha::inner::X")
        );
        assert_eq!(
            key(&module, "Unknown"),
            None,
            "a glob or macro item stays unresolved"
        );
        assert_eq!(
            key(&module, "&'a str"),
            None,
            "a named lifetime cannot be carried"
        );
        assert_eq!(key(&module, "Vec<u8>"), None);
    }

    #[test]
    fn a_cfg_gated_import_carries_its_cfg() {
        let source = "#[cfg(test)]\nuse std::time::Duration;\n";
        let module = RustModule::parse("src/a.rs", source).expect("parses");
        let ty: syn::Type = syn::parse_str("Duration").expect("type");
        let resolved = module.resolve(&ty).expect("resolves");
        assert_eq!(resolved.cfgs, vec!["cfg(test)".to_owned()]);
    }

    #[test]
    fn methods_record_their_receiver_and_cfg_context() {
        let source = "pub struct A;\n#[cfg(test)]\nimpl A {\n    pub fn get(&self) {}\n    \
                      pub fn set(&mut self) {}\n}\nmod tests {\n    impl super::A {\n        \
                      fn hidden(&self) {}\n    }\n}\n";
        let module = RustModule::parse("src/a.rs", source).expect("parses");
        let get = module.method("A", "get").expect("get");
        assert_eq!(get.receiver, Receiver::Shared);
        assert_eq!(get.cfgs, vec!["cfg(test)".to_owned()]);
        assert_eq!(
            module.method("A", "set").expect("set").receiver,
            Receiver::Mut
        );
        assert!(module.method("A", "hidden").is_err());
    }

    #[test]
    fn copy_is_claimed_only_for_known_copy_types() {
        assert!(is_copy("u32"));
        assert!(is_copy("&crate::a::Rect"));
        assert!(is_copy("std::time::Duration"));
        assert!(!is_copy("String"));
        assert!(!is_copy("&mut u32"));
        assert!(!is_copy("crate::a::Rect"));
    }
}
