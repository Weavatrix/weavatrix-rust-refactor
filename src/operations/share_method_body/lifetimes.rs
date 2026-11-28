//! What a free helper can write of a method's types, and the lifetime its returned borrow needs.
//!
//! A method's types live inside its impl: `Self::Out`, the struct's `'a` and the impl's `T` all
//! mean something there and nothing in a free function (E0433, E0261, E0412). And a method that
//! returns a borrow takes its lifetime from `&self` by elision; a helper that takes two borrowed
//! fields instead has two input lifetimes, and elision no longer applies (E0106).

/// Why a free helper cannot write `ty`, or `None` when it can. `generics` are the parameters of
/// the item the type was written in.
pub(super) fn unnameable(ty: &syn::Type, generics: &[String]) -> Option<&'static str> {
    match ty {
        syn::Type::Reference(reference) => {
            let named = reference
                .lifetime
                .as_ref()
                .is_some_and(|lifetime| lifetime.ident != "static" && lifetime.ident != "_");
            if named {
                return Some(
                    "a type names a lifetime of its struct or impl, which a free helper cannot \
                     declare",
                );
            }
            unnameable(&reference.elem, generics)
        }
        syn::Type::Slice(slice) => unnameable(&slice.elem, generics),
        syn::Type::Paren(paren) => unnameable(&paren.elem, generics),
        syn::Type::Path(path) => {
            let first = path
                .path
                .segments
                .first()
                .map(|segment| segment.ident.to_string());
            match first.as_deref() {
                Some("Self") => {
                    Some("a type is written through Self, which a free helper cannot name")
                }
                Some(name) if generics.iter().any(|generic| generic == name) => {
                    Some("a type names a generic parameter, which a free helper does not declare")
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// How many references in `ty` leave their lifetime to elision: `&T` and `&'_ T`.
pub(super) fn elided(ty: &syn::Type) -> usize {
    match ty {
        syn::Type::Reference(reference) => {
            let own = reference
                .lifetime
                .as_ref()
                .is_none_or(|lifetime| lifetime.ident == "_");
            usize::from(own) + elided(&reference.elem)
        }
        syn::Type::Slice(slice) => elided(&slice.elem),
        syn::Type::Paren(paren) => elided(&paren.elem),
        _ => 0,
    }
}

/// How many lifetimes `ty` holds, written or elided. Elision gives a returned borrow the input
/// lifetime only when the inputs hold exactly one.
pub(super) fn lifetime_positions(ty: &syn::Type) -> usize {
    match ty {
        syn::Type::Reference(reference) => 1 + lifetime_positions(&reference.elem),
        syn::Type::Slice(slice) => lifetime_positions(&slice.elem),
        syn::Type::Paren(paren) => lifetime_positions(&paren.elem),
        _ => 0,
    }
}

/// `ty` with every elided lifetime written as `lifetime`.
pub(super) fn with_lifetime(ty: &syn::Type, lifetime: &syn::Lifetime) -> syn::Type {
    let mut written = ty.clone();
    write_lifetime(&mut written, lifetime);
    written
}

fn write_lifetime(ty: &mut syn::Type, lifetime: &syn::Lifetime) {
    match ty {
        syn::Type::Reference(reference) => {
            if reference
                .lifetime
                .as_ref()
                .is_none_or(|written| written.ident == "_")
            {
                reference.lifetime = Some(lifetime.clone());
            }
            write_lifetime(&mut reference.elem, lifetime);
        }
        syn::Type::Slice(slice) => write_lifetime(&mut slice.elem, lifetime),
        syn::Type::Paren(paren) => write_lifetime(&mut paren.elem, lifetime),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{elided, lifetime_positions, unnameable, with_lifetime};
    use crate::operations::rust_type::render_type;

    fn ty(text: &str) -> syn::Type {
        syn::parse_str(text).expect("type")
    }

    #[test]
    fn types_tied_to_an_impl_are_unnameable() {
        let generics = ["T".to_owned(), "'a".to_owned()];
        assert!(unnameable(&ty("&'a str"), &generics).is_some());
        assert!(unnameable(&ty("Self::Out"), &generics).is_some());
        assert!(unnameable(&ty("T"), &generics).is_some());
        assert!(unnameable(&ty("&[T]"), &generics).is_some());
        assert!(unnameable(&ty("&'static str"), &generics).is_none());
        assert!(unnameable(&ty("&str"), &generics).is_none());
        assert!(unnameable(&ty("crate::a::Unit"), &generics).is_none());
    }

    #[test]
    fn elided_lifetimes_are_counted_and_written() {
        assert_eq!(elided(&ty("&str")), 1);
        assert_eq!(elided(&ty("&'static str")), 0);
        assert_eq!(elided(&ty("&&'_ [u8]")), 2);
        assert_eq!(lifetime_positions(&ty("&'static str")), 1);
        assert_eq!(lifetime_positions(&ty("u32")), 0);
        let lifetime: syn::Lifetime = syn::parse_str("'a").expect("lifetime");
        assert_eq!(
            render_type(&with_lifetime(&ty("&[&'static str]"), &lifetime)).as_deref(),
            Some("&'a [&'static str]")
        );
    }
}
