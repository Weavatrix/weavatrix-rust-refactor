//! The names a Rust function body binds, and where each binding is visible.
//!
//! A bare `name` inside a body resolves to the nearest binding around it: a `let`, a parameter or
//! a pattern of the same function (closures included, nested `fn` items not), then an item or a
//! `use` declared in an enclosing block, and only then the module. A rename has to know which,
//! because a call bound by a block-level `use crate::b::helper;` is not the module's `helper`, and
//! a `let proven` around a renamed call captures it. Macro bodies are not parsed, so a binding
//! written inside one is not seen; a use inside one still resolves through the scopes around it.

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

/// A byte range, start inclusive, end exclusive.
pub(super) type Range = (usize, usize);

/// What a binding is, which decides how far it reaches and which namespace it fills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BinderKind {
    /// A `let`, parameter, closure parameter or pattern binding: a value.
    Local,
    /// An item declared in a block.
    Item { values: bool, types: bool },
    /// A `use` leaf declared in a block: the path written before it, the imported ident and the
    /// ident's offset (the binder's own offset is the alias's, for `name as other`).
    Use {
        prefix: Vec<String>,
        ident: String,
        at: usize,
    },
}

/// One name bound inside a function body.
#[derive(Debug, Clone)]
pub(super) struct Binder {
    pub ident: String,
    /// The ident's first byte.
    pub offset: usize,
    /// Where the binding is visible.
    pub scope: Range,
    /// The function body a local belongs to: it does not reach into `fn` items nested in it.
    /// `None` for block items and `use` leaves, which do.
    pub body: Option<Range>,
    pub kind: BinderKind,
}

impl Binder {
    /// Whether the binding fills the value namespace (`None`: it cannot be told).
    pub fn values(&self) -> Option<bool> {
        match self.kind {
            BinderKind::Local => Some(true),
            BinderKind::Item { values, .. } => Some(values),
            BinderKind::Use { .. } => None,
        }
    }

    /// Whether the binding fills the type namespace (`None`: it cannot be told).
    pub fn types(&self) -> Option<bool> {
        match self.kind {
            BinderKind::Local => Some(false),
            BinderKind::Item { types, .. } => Some(types),
            BinderKind::Use { .. } => None,
        }
    }
}

/// Everything the walk found in one file.
#[derive(Debug, Default)]
pub(super) struct Locals {
    pub binders: Vec<Binder>,
    /// Function bodies, nested ones included.
    pub bodies: Vec<Range>,
    /// `macro_rules!` definitions: a name inside one resolves where the macro is expanded.
    pub macros: Vec<Range>,
    /// Attributes: a name inside one is an attribute or a `cfg` key, never an item.
    pub attributes: Vec<Range>,
    /// Macro calls whose arguments are not plain expressions: a name inside one may become any
    /// part of the expansion (`call!(obj, name)` can expand to `obj.name()`).
    pub invocations: Vec<Range>,
}

impl Locals {
    /// The innermost function body around `offset`.
    pub fn body_at(&self, offset: usize) -> Option<Range> {
        self.bodies
            .iter()
            .filter(|(start, end)| *start <= offset && offset < *end)
            .min_by_key(|(start, end)| end - start)
            .copied()
    }

    /// Whether `offset` sits in a `macro_rules!` definition or an attribute.
    pub fn opaque(&self, offset: usize) -> bool {
        self.macros
            .iter()
            .chain(&self.attributes)
            .any(|(start, end)| *start <= offset && offset < *end)
    }

    /// Whether `offset` sits in a macro call whose arguments did not parse as expressions.
    pub fn invoked(&self, offset: usize) -> bool {
        self.invocations
            .iter()
            .any(|(start, end)| *start <= offset && offset < *end)
    }

    /// The block-level `use` leaves importing `name` unaliased: the leaf, its path and its
    /// offset.
    pub fn uses_of<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = (&'a Binder, &'a [String], usize)> + 'a {
        self.binders
            .iter()
            .filter_map(move |binder| match &binder.kind {
                BinderKind::Use { prefix, ident, at } if ident == name && binder.ident == name => {
                    Some((binder, prefix.as_slice(), *at))
                }
                _ => None,
            })
    }
}

fn range(node: &impl Spanned) -> Range {
    let range = node.span().byte_range();
    (range.start, range.end)
}

/// Records what one module-level item binds inside its function bodies.
pub(super) fn walk_item(item: &syn::Item, locals: &mut Locals) {
    let mut walker = Walker {
        locals,
        blocks: Vec::new(),
        bodies: Vec::new(),
        pattern: None,
        condition: None,
    };
    walker.visit_item(item);
}

/// Records the attributes written on an item the walk does not enter (an inline module).
pub(super) fn note_attributes(attributes: &[syn::Attribute], locals: &mut Locals) {
    locals.attributes.extend(attributes.iter().map(range));
}

struct Walker<'l> {
    locals: &'l mut Locals,
    blocks: Vec<Range>,
    bodies: Vec<Range>,
    /// The scope of the pattern being visited: its idents are bindings visible there.
    pattern: Option<Range>,
    /// The scope an `if let` / `while let` condition binds into.
    condition: Option<Range>,
}

impl Walker<'_> {
    fn bind_pattern(&mut self, pattern: &syn::Pat, scope: Range) {
        let saved = self.pattern.replace(scope);
        self.visit_pat(pattern);
        self.pattern = saved;
    }

    fn function(
        &mut self,
        inputs: &syn::punctuated::Punctuated<syn::FnArg, syn::Token![,]>,
        body: Option<&syn::Block>,
    ) {
        let Some(body) = body else {
            return;
        };
        let scope = range(body);
        self.locals.bodies.push(scope);
        self.bodies.push(scope);
        for input in inputs {
            if let syn::FnArg::Typed(typed) = input {
                self.bind_pattern(&typed.pat, scope);
            }
        }
        self.visit_block(body);
        self.bodies.pop();
    }

    fn block_item(&mut self, item: &syn::Item, scope: Range) {
        let (ident, values, types) = match item {
            syn::Item::Fn(item) => (&item.sig.ident, true, false),
            syn::Item::Const(item) => (&item.ident, true, false),
            syn::Item::Static(item) => (&item.ident, true, false),
            syn::Item::Struct(item) => (
                &item.ident,
                !matches!(item.fields, syn::Fields::Named(_)),
                true,
            ),
            syn::Item::Enum(item) => (&item.ident, false, true),
            syn::Item::Trait(item) => (&item.ident, false, true),
            syn::Item::Type(item) => (&item.ident, false, true),
            syn::Item::Union(item) => (&item.ident, false, true),
            syn::Item::Mod(item) => (&item.ident, false, true),
            syn::Item::Use(item) => {
                let mut prefix = Vec::new();
                self.block_uses(&item.tree, &mut prefix, scope);
                return;
            }
            _ => return,
        };
        self.locals.binders.push(Binder {
            ident: ident.to_string(),
            offset: range(ident).0,
            scope,
            body: None,
            kind: BinderKind::Item { values, types },
        });
    }

    fn block_uses(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>, scope: Range) {
        let mut push = |ident: &syn::Ident, local: &syn::Ident, prefix: &[String]| {
            self.locals.binders.push(Binder {
                ident: if ident == "self" {
                    prefix.last().cloned().unwrap_or_default()
                } else {
                    local.to_string()
                },
                offset: range(local).0,
                scope,
                body: None,
                kind: BinderKind::Use {
                    prefix: prefix.to_vec(),
                    ident: ident.to_string(),
                    at: range(ident).0,
                },
            });
        };
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.block_uses(&path.tree, prefix, scope);
                prefix.pop();
            }
            syn::UseTree::Name(name) => push(&name.ident, &name.ident, prefix),
            syn::UseTree::Rename(rename) => push(&rename.ident, &rename.rename, prefix),
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.block_uses(item, prefix, scope);
                }
            }
            syn::UseTree::Glob(_) => {}
        }
    }
}

impl<'ast> Visit<'ast> for Walker<'_> {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        self.locals.attributes.push(range(attribute));
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        self.function(&item.sig.inputs, Some(&*item.block));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        self.function(&item.sig.inputs, Some(&item.block));
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        self.function(&item.sig.inputs, item.default.as_ref());
    }

    /// A macro call whose arguments read as expressions (`assert_eq!(a, b)`, `vec![x]`,
    /// `format!("{}", y)`) is walked like code, so a closure or `match` written in one binds
    /// what it binds. Anything else stays opaque.
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let parser = syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
        if let Ok(arguments) = mac.parse_body_with(parser) {
            for argument in &arguments {
                self.visit_expr(argument);
            }
        } else {
            self.locals.invocations.push(range(mac));
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.ident.is_some() {
            self.locals.macros.push(range(item));
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let scope = range(block);
        for statement in &block.stmts {
            if let syn::Stmt::Item(item) = statement {
                self.block_item(item, scope);
            }
        }
        self.blocks.push(scope);
        visit::visit_block(self, block);
        self.blocks.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let end = self.blocks.last().map_or(range(local).1, |block| block.1);
        let scope = (range(local).1, end);
        for attribute in &local.attrs {
            self.visit_attribute(attribute);
        }
        self.bind_pattern(&local.pat, scope);
        if let Some(init) = &local.init {
            self.visit_local_init(init);
        }
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        let scope = range(&*closure.body);
        for input in &closure.inputs {
            self.bind_pattern(input, scope);
        }
        self.visit_expr(&closure.body);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let scope = range(arm);
        self.bind_pattern(&arm.pat, scope);
        self.visit_expr(&arm.body);
    }

    fn visit_expr_for_loop(&mut self, looped: &'ast syn::ExprForLoop) {
        self.bind_pattern(&looped.pat, range(&looped.body));
        self.visit_expr(&looped.expr);
        self.visit_block(&looped.body);
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        let scope = (range(&*branch.cond).0, range(&branch.then_branch).1);
        let saved = self.condition.replace(scope);
        self.visit_expr(&branch.cond);
        self.condition = saved;
        self.visit_block(&branch.then_branch);
        if let Some((_, otherwise)) = &branch.else_branch {
            self.visit_expr(otherwise);
        }
    }

    fn visit_expr_while(&mut self, looped: &'ast syn::ExprWhile) {
        let scope = (range(&*looped.cond).0, range(&looped.body).1);
        let saved = self.condition.replace(scope);
        self.visit_expr(&looped.cond);
        self.condition = saved;
        self.visit_block(&looped.body);
    }

    fn visit_expr_let(&mut self, binding: &'ast syn::ExprLet) {
        let scope = self.condition.unwrap_or_else(|| range(binding));
        self.bind_pattern(&binding.pat, scope);
        self.visit_expr(&binding.expr);
    }

    fn visit_pat_ident(&mut self, pattern: &'ast syn::PatIdent) {
        if let Some(scope) = self.pattern {
            self.locals.binders.push(Binder {
                ident: pattern.ident.to_string(),
                offset: range(&pattern.ident).0,
                scope,
                body: self.bodies.last().copied(),
                kind: BinderKind::Local,
            });
        }
        visit::visit_pat_ident(self, pattern);
    }
}

#[cfg(test)]
mod tests {
    use super::{BinderKind, Locals, walk_item};

    fn locals(source: &str) -> Locals {
        let file = syn::parse_file(source).expect("parses");
        let mut found = Locals::default();
        for item in &file.items {
            walk_item(item, &mut found);
        }
        found
    }

    #[test]
    fn lets_parameters_and_block_items_are_bound_where_they_are_visible() {
        let source = "fn outer(x: u8) -> u8 {\n    fn proven() -> u8 { 5 }\n    let y = x + 1;\n    use crate::b::helper;\n    helper() + y + proven()\n}\n";
        let found = locals(source);
        let x = found
            .binders
            .iter()
            .find(|binder| binder.ident == "x")
            .expect("parameter");
        assert_eq!(x.kind, BinderKind::Local);
        let y = found
            .binders
            .iter()
            .find(|binder| binder.ident == "y")
            .expect("let");
        assert!(y.scope.0 > source.find("let y").expect("let y"));
        assert!(
            found
                .binders
                .iter()
                .any(|binder| binder.ident == "proven" && binder.body.is_none())
        );
        assert_eq!(found.uses_of("helper").count(), 1);
        assert!(found.binders.iter().any(|binder| binder.ident == "helper"
            && matches!(&binder.kind, BinderKind::Use { prefix, .. } if prefix == &["crate", "b"])));
    }
}
