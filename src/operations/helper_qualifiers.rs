//! The qualifiers a helper cut out of functions has to carry.
//!
//! `extract_window` and `share_method_body` move text out of functions into a new free function
//! that each of them calls. The helper must be callable from every one of them, and its body
//! must compile where it now stands:
//!
//! * A `const fn` may only call a `const fn` (E0015), so when any source function is `const` the
//!   helper is `const fn`. Its body is text that already compiles in that `const fn`, over the
//!   same types and names, so it is valid in const context; the other callers may call a
//!   `const fn` anyway.
//! * An `unsafe fn` body may do what needs `unsafe` without a block of its own (a union field
//!   read, a raw pointer dereference, `get_unchecked`), which a safe helper may not (E0133).
//!   When every source function is `unsafe`, the helper is `unsafe fn` and every call to it is
//!   wrapped in `unsafe { .. }`. When one is safe, the same text compiles outside `unsafe` there,
//!   so the helper stays safe.
//! * `async` and `extern "ABI"` change how the function itself is called, not what its body may
//!   do. The moved text holds no `.await`, so a plain helper runs it at the same point.
//! * `#[target_feature(enable = ..)]` lets a body call functions that need the feature, which a
//!   helper without it may not call safely, and inherits nothing to the helper: a function that
//!   carries it is refused ([`TARGET_FEATURE`]).

/// Why a function carrying `#[target_feature]` keeps its text.
pub(super) const TARGET_FEATURE: &str =
    "the function enables a target feature (`#[target_feature]`), which a helper would not have";

/// What one function a helper is cut from lets its body do that a plain `fn` body may not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Enclosing {
    constness: bool,
    unsafety: bool,
    /// `#[target_feature(..)]`, directly or through `cfg_attr`.
    target_feature: bool,
}

impl Enclosing {
    /// The function with this signature and these attributes.
    pub(super) fn of(signature: &syn::Signature, attrs: &[syn::Attribute]) -> Self {
        Self {
            constness: signature.constness.is_some(),
            unsafety: matches!(signature.safety, syn::Safety::Unsafe(_)),
            target_feature: attrs.iter().any(enables_a_feature),
        }
    }
}

/// `#[target_feature(..)]`, or a `#[cfg_attr(.., target_feature(..))]` that may be one.
fn enables_a_feature(attribute: &syn::Attribute) -> bool {
    let path = attribute.path();
    if path.is_ident("target_feature") {
        return true;
    }
    path.is_ident("cfg_attr")
        && matches!(
            &attribute.meta,
            syn::Meta::List(list) if list.tokens.to_string().contains("target_feature")
        )
}

/// The keywords a helper inherits from the functions it is cut from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Qualifiers {
    /// Some source function is `const fn`.
    constness: bool,
    /// Every source function is `unsafe fn`.
    unsafety: bool,
}

impl Qualifiers {
    /// What a helper called from these functions needs, or why it cannot stand in for them.
    pub(super) fn of(sources: impl IntoIterator<Item = Enclosing>) -> Result<Self, &'static str> {
        let mut seen = false;
        let mut constness = false;
        let mut unsafety = true;
        for source in sources {
            if source.target_feature {
                return Err(TARGET_FEATURE);
            }
            seen = true;
            constness |= source.constness;
            unsafety &= source.unsafety;
        }
        Ok(Self {
            constness,
            unsafety: seen && unsafety,
        })
    }

    /// The keywords in front of the helper's `fn`, each followed by a space.
    pub(super) const fn keywords(self) -> &'static str {
        match (self.constness, self.unsafety) {
            (true, true) => "const unsafe ",
            (true, false) => "const ",
            (false, true) => "unsafe ",
            (false, false) => "",
        }
    }

    /// A call of the helper as its callers write it: inside `unsafe { .. }` for an `unsafe fn`.
    pub(super) fn call(self, call: &str) -> String {
        if self.unsafety {
            format!("unsafe {{ {call} }}")
        } else {
            call.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Enclosing, Qualifiers, TARGET_FEATURE};

    fn enclosing(text: &str) -> Enclosing {
        let function = syn::parse_str::<syn::ItemFn>(&format!("{text} {{}}")).expect("function");
        Enclosing::of(&function.sig, &function.attrs)
    }

    fn keywords(texts: &[&str]) -> Result<&'static str, &'static str> {
        Qualifiers::of(texts.iter().map(|text| enclosing(text))).map(Qualifiers::keywords)
    }

    #[test]
    fn any_const_source_makes_the_helper_const_and_only_all_unsafe_makes_it_unsafe() {
        assert_eq!(keywords(&["fn a()", "const fn b()"]), Ok("const "));
        assert_eq!(
            keywords(&["unsafe fn c()", "const unsafe fn d()"]),
            Ok("const unsafe ")
        );
        assert_eq!(keywords(&["unsafe fn c()", "fn a()"]), Ok(""));
        assert_eq!(keywords(&["unsafe fn c()", "unsafe fn e()"]), Ok("unsafe "));
        assert_eq!(
            keywords(&["async fn e()", "extern \"C\" fn f()", "pub(crate) fn g()"]),
            Ok("")
        );
        assert_eq!(keywords(&[]), Ok(""));
    }

    #[test]
    fn a_target_feature_source_is_refused_however_it_is_written() {
        assert_eq!(
            keywords(&["fn a()", "#[target_feature(enable = \"avx2\")] fn b()"]),
            Err(TARGET_FEATURE)
        );
        assert_eq!(
            keywords(&[
                "#[cfg_attr(target_arch = \"x86_64\", target_feature(enable = \"avx2\"))] fn b()"
            ]),
            Err(TARGET_FEATURE)
        );
        assert_eq!(keywords(&["#[inline] #[must_use] fn b()"]), Ok(""));
    }

    #[test]
    fn an_unsafe_helper_is_called_inside_an_unsafe_block() {
        let unsafe_helper = Qualifiers::of([enclosing("unsafe fn c()")]).expect("qualifiers");
        let plain = Qualifiers::of([enclosing("fn a()")]).expect("qualifiers");
        assert_eq!(unsafe_helper.call("h(x)"), "unsafe { h(x) }");
        assert_eq!(plain.call("h(x)"), "h(x)");
    }
}
