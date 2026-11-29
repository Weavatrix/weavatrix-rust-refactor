//! Traits code needs without spelling them: for its method calls and for `write!`.
//!
//! `use std::io::Read;` serves `.read_to_string(..)` and `use std::fmt::Write;` serves
//! `write!(out, ..)` although neither name appears in the code that calls them. A move that
//! carries only the names its code spells leaves the destination without the trait (E0599), and
//! a move that leaves the import behind in an old file that no longer calls those methods fails
//! `-D warnings` (unused import). So each import is read for what it is: a trait of this crate is
//! looked up (through its re-exports) and its methods listed, a trait of the standard library is
//! read from the table below, and anything else that may be a trait is reported rather than
//! guessed. A standard method named like an inherent one (`take`, `lines`, `borrow`) proves
//! nothing without types: its trait is carried, and the plan says the import may be unused.

use super::rust::Layout;
use super::rust_items::{Item, Kind, Leaf};
use super::rust_modules::{self, Files};
use super::text::{self, Before};
use std::collections::BTreeSet;

/// What code calls by name.
#[derive(Debug, Default)]
pub(super) struct Calls {
    /// Methods (`.name(`, `.name::<T>(`) and associated items of a type (`Type::name`).
    pub(super) names: BTreeSet<String>,
    /// Macros (`name!`).
    pub(super) macros: BTreeSet<String>,
    /// Whether any method is called at all.
    pub(super) any_method: bool,
    /// Whether an associated function is called through a type (`u32::make()`, `T::new()`),
    /// which a trait in scope may provide as well as a method.
    pub(super) any_associated: bool,
    /// Whether a `write!`/`writeln!` writes into something other than a `Formatter` parameter,
    /// which needs `fmt::Write` or `io::Write` in scope.
    pub(super) trait_writes: bool,
}

impl Calls {
    /// The calls of `code`, strings and comments already blanked.
    pub(super) fn of(code: &str) -> Self {
        let mut calls = Self::default();
        for (offset, word) in text::words(code) {
            let rest = code
                .get(offset + word.len()..)
                .unwrap_or_default()
                .trim_start();
            let invoked = rest.starts_with('(') || rest.starts_with("::");
            match text::before(code, offset) {
                Before::Member if invoked => {
                    calls.any_method = true;
                    // `f.write_str(..)` on a `Formatter` parameter is its inherent method.
                    let inherent = FORMATTER_METHODS.contains(&word)
                        && receiver_before(code, offset)
                            .is_some_and(|receiver| formatter_parameter(code, offset, receiver));
                    if !inherent {
                        calls.names.insert(word.to_owned());
                    }
                }
                Before::Path if segment_before(code, offset).is_some_and(type_like) => {
                    if invoked
                        && word.starts_with(|first: char| first == '_' || first.is_lowercase())
                    {
                        calls.any_associated = true;
                    }
                    calls.names.insert(word.to_owned());
                }
                Before::Other if rest.starts_with('!') && !rest.starts_with("!=") => {
                    calls.macros.insert(word.to_owned());
                    if matches!(word, "write" | "writeln")
                        && !written_into_formatter(code, offset, rest)
                    {
                        calls.trait_writes = true;
                    }
                }
                _ => {}
            }
        }
        calls
    }

    /// Whether the code calls any of `methods`, or writes with `write!`/`writeln!` into
    /// something a `Write` trait serves (one of `macros`).
    fn uses(&self, methods: &[&str], macros: &[&str]) -> bool {
        methods.iter().any(|method| self.names.contains(*method))
            || (self.trait_writes && !macros.is_empty())
    }

    /// Whether a trait the code does not spell could serve it: it calls a method, an
    /// associated function through a type, or a macro that calls one (`write!`).
    pub(super) fn may_need_traits(&self) -> bool {
        self.any_method || self.any_associated || self.trait_writes
    }
}

/// Inherent methods of `fmt::Formatter` that `fmt::Write` also provides.
const FORMATTER_METHODS: [&str; 2] = ["write_str", "write_fmt"];

/// The identifier right before the `.` of the member at `offset` (`f` in `f.write_str`).
fn receiver_before(code: &str, offset: usize) -> Option<&str> {
    let head = code.get(..offset)?.trim_end().strip_suffix('.')?.trim_end();
    text::words(head)
        .last()
        .filter(|(start, word)| start + word.len() == head.len())
        .map(|(_, word)| *word)
}

/// Whether the `write!`/`writeln!` named at `offset`, whose `!` starts `invocation`, writes
/// into a `Formatter` parameter (see [`formatter_parameter`]), whose inherent `write_fmt` needs
/// no trait.
fn written_into_formatter(code: &str, offset: usize, invocation: &str) -> bool {
    let Some(arguments) = invocation
        .strip_prefix('!')
        .map(str::trim_start)
        .and_then(|rest| rest.strip_prefix(['(', '[', '{']))
    else {
        return false;
    };
    let receiver = arguments
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches('&')
        .trim_start_matches("mut ")
        .trim();
    !receiver.is_empty()
        && receiver
            .chars()
            .all(|character| character == '_' || character.is_alphanumeric())
        && formatter_parameter(code, offset, receiver)
}

/// Whether `receiver`, named at `offset`, is a parameter of the `fn` around `offset` declared
/// as a `Formatter` (`f: &mut fmt::Formatter<'_>`) that nothing before `offset` in that body
/// binds again (`let mut f = String::new()`). Decided per call, so a `File` or `String`
/// named `f` elsewhere in the code still needs its `Write` trait.
fn formatter_parameter(code: &str, offset: usize, receiver: &str) -> bool {
    let Some((parameters, body)) = enclosing_fn(code, offset) else {
        return false;
    };
    let declared = text::top_level_commas(parameters)
        .into_iter()
        .any(|parameter| {
            let pattern = text::before_annotation(parameter);
            let annotation = parameter.get(pattern.len() + 1..).unwrap_or_default();
            let pattern = pattern.trim();
            let pattern = pattern
                .strip_prefix("mut ")
                .map_or(pattern, str::trim_start);
            pattern == receiver && annotation.contains("Formatter")
        });
    declared && !text::rust_locals(code.get(body..offset).unwrap_or_default()).contains(receiver)
}

/// The parameter list and the first byte of the body of the innermost `fn` whose body holds
/// `offset`.
fn enclosing_fn(code: &str, offset: usize) -> Option<(&str, usize)> {
    let mut found = None;
    for (at, word) in text::words(code) {
        if at >= offset {
            break;
        }
        let named = code.get(at + word.len()..).is_some_and(|rest| {
            rest.starts_with(char::is_whitespace)
                && rest
                    .trim_start()
                    .starts_with(|first: char| first == '_' || first.is_alphabetic())
        });
        if word != "fn" || !named || text::before(code, at) != Before::Other {
            continue;
        }
        let Some(open) = text::parameter_list(code, at + word.len()) else {
            continue;
        };
        let Some(close) = text::closing(code, open) else {
            continue;
        };
        let tail = code.get(close + 1..).unwrap_or_default();
        let Some(brace) = tail
            .find(['{', ';'])
            .filter(|index| tail.get(*index..).is_some_and(|rest| rest.starts_with('{')))
        else {
            continue;
        };
        let body_open = close + 1 + brace;
        let Some(body_close) = text::closing(code, body_open) else {
            continue;
        };
        if body_open < offset && offset < body_close {
            found = Some((code.get(open + 1..close).unwrap_or_default(), body_open + 1));
        }
    }
    found
}

/// Whether a path segment names a type: capitalised, or a primitive.
fn type_like(segment: &str) -> bool {
    segment.starts_with(|first: char| first.is_ascii_uppercase()) || PRIMITIVES.contains(&segment)
}

const PRIMITIVES: [&str; 17] = [
    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32",
    "f64", "bool", "char", "str",
];

/// The path segment right before `offset` in `Type::member`.
fn segment_before(code: &str, offset: usize) -> Option<&str> {
    let head = code
        .get(..offset)?
        .trim_end()
        .strip_suffix("::")?
        .trim_end();
    text::words(head)
        .last()
        .filter(|(start, word)| start + word.len() == head.len())
        .map(|(_, word)| *word)
}

/// What an imported name is to code with the given calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TraitUse {
    /// Not a trait.
    NotTrait,
    /// A trait whose methods (or `write!`) the code calls.
    Needed,
    /// A standard trait whose methods the code calls only by names an inherent or prelude
    /// method shares (`take`, `lines`, `add`): it may be needed, or the import may be unused.
    Possible,
    /// A trait whose methods the code does not call.
    NotNeeded,
    /// It may be a trait, and what it provides cannot be listed.
    Unknown,
}

/// What `leaf` (an import, `absolute` when it names this crate) is to code with `calls`.
/// `code` is the importing file, strings and comments blanked: a name used in type position
/// there is a type, not a trait.
pub(super) fn trait_use(
    layout: &Layout,
    files: &mut Files<'_>,
    leaf: &Leaf,
    absolute: Option<&[String]>,
    calls: &Calls,
    code: &str,
) -> TraitUse {
    let name = leaf.name.as_str();
    if name == "*" || name == "self" {
        return TraitUse::NotTrait;
    }
    let capitalised = name.starts_with(|first: char| first.is_ascii_uppercase());
    if let Some((item_name, module)) = absolute.and_then(<[String]>::split_last) {
        return match crate_item(layout, files, module, item_name) {
            Some(item) if item.kind == Kind::Trait => {
                if item
                    .trait_members
                    .iter()
                    .any(|member| calls.names.contains(member))
                {
                    TraitUse::Needed
                } else {
                    TraitUse::NotNeeded
                }
            }
            None if capitalised => TraitUse::Unknown,
            Some(_) | None => TraitUse::NotTrait,
        };
    }
    if let Some(known) = known(&leaf.path_with_name()) {
        return if calls.uses(known.own, known.macros) {
            TraitUse::Needed
        } else if known
            .shared
            .iter()
            .any(|method| calls.names.contains(*method))
        {
            TraitUse::Possible
        } else {
            TraitUse::NotNeeded
        };
    }
    if name.ends_with("Ext") || METHOD_TRAITS.contains(&name) {
        return TraitUse::Unknown;
    }
    if capitalised
        && !NOT_TRAITS.contains(&name)
        && !used_as_type(code, leaf.binding().unwrap_or(name))
    {
        TraitUse::Unknown
    } else {
        TraitUse::NotTrait
    }
}

/// The item `name` of this crate's module `module`, following `use` items (re-exports such as
/// `pub use crate::t::Make;` in a prelude module) for a few hops; inline modules included.
fn crate_item(
    layout: &Layout,
    files: &mut Files<'_>,
    module: &[String],
    name: &str,
) -> Option<Item> {
    let (mut module, mut name) = (module.to_vec(), name.to_owned());
    for _ in 0..4 {
        let (file, scope) =
            rust_modules::module_scope(files, &layout.prefix, &layout.root, &module)?;
        let parsed = files.parsed(&file)?;
        if let Some(item) = parsed.items_in(&scope).find(|item| {
            item.name.as_deref() == Some(name.as_str())
                && !matches!(item.kind, Kind::Use | Kind::Impl)
        }) {
            return Some(item.clone());
        }
        let local = |first: &str| {
            parsed
                .items_in(&scope)
                .any(|item| item.name.as_deref() == Some(first) && item.kind != Kind::Use)
        };
        let leaf = parsed
            .uses
            .iter()
            .filter(|found| found.scope == scope)
            .flat_map(|found| found.tree.leaves())
            .find(|leaf| leaf.binding() == Some(name.as_str()))?;
        let target = rust_modules::absolute(&module, &leaf.path_with_name(), &local)?;
        let (last, parent) = target.split_last()?;
        (module, name) = (parent.to_vec(), last.clone());
    }
    None
}

/// A standard-library trait, by its path (`core::`/`alloc::` read as `std::`).
fn known(path: &[String]) -> Option<&'static Known> {
    let (root, rest) = path.split_first()?;
    if !matches!(root.as_str(), "std" | "core" | "alloc") {
        return None;
    }
    let written = rest.join("::");
    KNOWN.iter().find(|known| known.path == written)
}

/// A trait of the standard library imported for its methods.
struct Known {
    /// The path below `std::`.
    path: &'static str,
    /// Methods and associated functions a call of which needs the trait in scope.
    own: &'static [&'static str],
    /// Methods named like an inherent method or a prelude trait's (`Iterator::take`,
    /// `str::lines`, `RefCell::borrow`, `RwLock::write`): without types a call may need the
    /// trait or not, so the import is carried (an unused import is better than a broken build)
    /// and the plan says it may be unused.
    shared: &'static [&'static str],
    /// The macros that call its methods.
    macros: &'static [&'static str],
}

const fn known_trait(
    path: &'static str,
    own: &'static [&'static str],
    shared: &'static [&'static str],
) -> Known {
    Known {
        path,
        own,
        shared,
        macros: &[],
    }
}

/// Traits of the standard library imported for their methods.
const KNOWN: &[Known] = &[
    Known {
        path: "fmt::Write",
        own: &["write_str", "write_char", "write_fmt"],
        shared: &[],
        macros: &["write", "writeln"],
    },
    Known {
        path: "io::Write",
        own: &[
            "write_all",
            "write_vectored",
            "write_all_vectored",
            "write_fmt",
        ],
        shared: &["write", "flush", "by_ref"],
        macros: &["write", "writeln"],
    },
    known_trait(
        "io::Read",
        &[
            "read_vectored",
            "read_to_end",
            "read_to_string",
            "read_exact",
            "read_buf",
            "read_buf_exact",
        ],
        &["read", "bytes", "chain", "take", "by_ref"],
    ),
    known_trait(
        "io::BufRead",
        &[
            "fill_buf",
            "consume",
            "has_data_left",
            "read_until",
            "skip_until",
        ],
        &["read_line", "split", "lines"],
    ),
    known_trait(
        "io::Seek",
        &[
            "seek",
            "rewind",
            "stream_len",
            "stream_position",
            "seek_relative",
        ],
        &[],
    ),
    known_trait("io::IsTerminal", &["is_terminal"], &[]),
    known_trait(
        "error::Error",
        &["source", "description", "cause", "provide"],
        &[],
    ),
    known_trait("str::FromStr", &["from_str"], &[]),
    known_trait("hash::Hash", &["hash_slice"], &["hash"]),
    known_trait(
        "hash::Hasher",
        &[
            "write_u8",
            "write_u16",
            "write_u32",
            "write_u64",
            "write_u128",
            "write_usize",
            "write_i8",
            "write_i16",
            "write_i32",
            "write_i64",
            "write_i128",
            "write_isize",
            "write_length_prefix",
        ],
        &["finish", "write", "write_str"],
    ),
    known_trait("hash::BuildHasher", &["build_hasher", "hash_one"], &[]),
    known_trait("borrow::Borrow", &[], &["borrow"]),
    known_trait("borrow::BorrowMut", &[], &["borrow_mut"]),
    known_trait("any::Any", &["type_id"], &[]),
    known_trait("iter::FromIterator", &["from_iter"], &[]),
    // In the prelude of every edition: a call never needs the import.
    known_trait("iter::Extend", &[], &[]),
    known_trait("iter::DoubleEndedIterator", &[], &[]),
    known_trait("iter::ExactSizeIterator", &[], &[]),
    known_trait("ops::Deref", &["deref"], &[]),
    known_trait("ops::DerefMut", &["deref_mut"], &[]),
    known_trait("ops::Index", &["index"], &[]),
    known_trait("ops::IndexMut", &["index_mut"], &[]),
    known_trait("ops::Add", &[], &["add"]),
    known_trait("ops::Sub", &[], &["sub"]),
    known_trait("ops::Mul", &[], &["mul"]),
    known_trait("ops::Div", &[], &["div"]),
    known_trait("ops::Rem", &[], &["rem"]),
    known_trait("ops::Neg", &[], &["neg"]),
    known_trait("ops::Not", &[], &["not"]),
    known_trait("ops::BitAnd", &["bitand"], &[]),
    known_trait("ops::BitOr", &["bitor"], &[]),
    known_trait("ops::BitXor", &["bitxor"], &[]),
    known_trait("ops::Shl", &[], &["shl"]),
    known_trait("ops::Shr", &[], &["shr"]),
    known_trait("ops::AddAssign", &["add_assign"], &[]),
    known_trait("ops::SubAssign", &["sub_assign"], &[]),
    known_trait("ops::MulAssign", &["mul_assign"], &[]),
    known_trait("ops::DivAssign", &["div_assign"], &[]),
    known_trait("fmt::Debug", &["fmt"], &[]),
    known_trait("fmt::Display", &["fmt"], &[]),
    known_trait("convert::TryFrom", &["try_from"], &[]),
    known_trait("convert::TryInto", &["try_into"], &[]),
];

/// Whether `code` uses `name` where only a type can stand: behind `&`, `->`, `<`, `(`, `[` or
/// `,`, or with a capitalised associated item (`Kind::Variant`). Since edition 2021 a trait in
/// type position needs `dyn`/`impl`, so such a name is not a trait.
fn used_as_type(code: &str, name: &str) -> bool {
    let statements = text::use_statements(code);
    text::words(code).into_iter().any(|(offset, word)| {
        if word != name
            || text::before(code, offset) != Before::Other
            || statements
                .iter()
                .any(|(start, end)| offset >= *start && offset < *end)
        {
            return false;
        }
        let head = code.get(..offset).unwrap_or_default().trim_end();
        let rest = code.get(offset + word.len()..).unwrap_or_default();
        let variant = rest.trim_start().strip_prefix("::").is_some_and(|tail| {
            tail.trim_start()
                .starts_with(|first: char| first.is_ascii_uppercase())
        });
        variant || head.ends_with(['&', '<', '(', '[', ',']) || head.ends_with("->")
    })
}

/// Types of the standard library and common crates that are never imported for their methods.
const NOT_TRAITS: [&str; 34] = [
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "VecDeque",
    "BinaryHeap",
    "Vec",
    "String",
    "Box",
    "Rc",
    "Arc",
    "Weak",
    "Cell",
    "RefCell",
    "OnceCell",
    "Mutex",
    "RwLock",
    "Path",
    "PathBuf",
    "OsStr",
    "OsString",
    "Duration",
    "Instant",
    "SystemTime",
    "Ordering",
    "Cow",
    "PhantomData",
    "File",
    "Command",
    "Value",
    "Regex",
    "Formatter",
    "Range",
    "NonNull",
];

/// Traits of common crates (and the standard library) that are imported for their methods.
const METHOD_TRAITS: [&str; 24] = [
    "Write",
    "Read",
    "BufRead",
    "Seek",
    "FromStr",
    "Hash",
    "Hasher",
    "Borrow",
    "BorrowMut",
    "Any",
    "FromIterator",
    "Extend",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Spanned",
    "ToTokens",
    "Parse",
    "Itertools",
    "Context",
    "Rng",
    "Buf",
    "BufMut",
    "ParallelIterator",
    "IntoParallelIterator",
];

#[cfg(test)]
mod tests {
    use super::{Calls, known};

    fn path(written: &str) -> Vec<String> {
        written.split("::").map(str::to_owned).collect()
    }

    #[test]
    fn calls_are_read_by_position() {
        let calls = Calls::of(
            "let _ = write!(out, \"\"); f.read_to_string(&mut s); u32::from_str(x); fs::read(p); v.iter::<u8>()",
        );
        for name in ["read_to_string", "from_str", "iter"] {
            assert!(calls.names.contains(name), "{name}: {calls:?}");
        }
        assert!(!calls.names.contains("read"), "{calls:?}");
        assert!(calls.macros.contains("write"));
        assert!(calls.may_need_traits());
        let display = Calls::of(
            "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, \"{}\", self.0) }",
        );
        assert!(display.macros.contains("write"));
        assert!(!display.trait_writes, "{display:?}");
    }

    #[test]
    fn a_formatter_receiver_is_decided_per_call() {
        let display = "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(\"a\")?; write!(f, \"{}\", self.0) }";
        let calls = Calls::of(display);
        assert!(!calls.trait_writes, "{calls:?}");
        assert!(!calls.names.contains("write_str"), "{calls:?}");
        // A `String` or `File` called `f` in another function still needs its `Write` trait.
        for other in [
            "fn save() { let mut f = String::new(); let _ = write!(f, \"x\"); }",
            "fn save(f: &mut String) { let _ = writeln!(f, \"x\"); }",
            "fn save(f: &mut String) { let _ = f.write_str(\"x\"); }",
        ] {
            let calls = Calls::of(&format!("{display}\n{other}"));
            assert!(
                calls.trait_writes || calls.names.contains("write_str"),
                "{other}: {calls:?}"
            );
        }
        // A `let` that rebinds the parameter before the call does too.
        let rebound = Calls::of(
            "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { let mut f = String::new(); let _ = write!(f, \"x\"); Ok(()) }",
        );
        assert!(rebound.trait_writes, "{rebound:?}");
    }

    #[test]
    fn associated_calls_through_a_type_may_need_traits() {
        let calls = Calls::of("let x = u32::make(); let y = T::default();");
        assert!(calls.any_associated && calls.may_need_traits(), "{calls:?}");
        assert!(calls.names.contains("make"), "{calls:?}");
        let variants = Calls::of("let k = Kind::Struct; let p = std::fs::read(path);");
        assert!(!variants.may_need_traits(), "{variants:?}");
    }

    #[test]
    fn standard_methods_named_like_inherent_ones_are_shared() {
        let read = known(&path("std::io::Read")).expect("io::Read");
        assert!(read.shared.contains(&"take") && read.own.contains(&"read_to_string"));
        let buffered = known(&path("std::io::BufRead")).expect("io::BufRead");
        assert!(buffered.shared.contains(&"lines") && buffered.shared.contains(&"split"));
        let add = known(&path("std::ops::Add")).expect("ops::Add");
        assert!(add.own.is_empty() && add.shared.contains(&"add"));
    }

    #[test]
    fn standard_traits_are_known_under_core_too() {
        assert!(known(&path("std::fmt::Write")).is_some());
        assert!(known(&path("core::fmt::Write")).is_some());
        assert!(known(&path("std::io::Read")).is_some());
        assert!(known(&path("itertools::Itertools")).is_none());
        assert!(known(&path("std::collections::HashMap")).is_none());
    }
}
