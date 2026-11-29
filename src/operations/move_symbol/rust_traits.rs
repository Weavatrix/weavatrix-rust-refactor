//! Traits code needs without spelling them: for its method calls and for `write!`.
//!
//! `use std::io::Read;` serves `.read_to_string(..)` and `use std::fmt::Write;` serves
//! `write!(out, ..)` although neither name appears in the code that calls them. A move that
//! carries only the names its code spells leaves the destination without the trait (E0599), and
//! a move that leaves the import behind in an old file that no longer calls those methods fails
//! `-D warnings` (unused import). So each import is read for what it is: a trait of this crate is
//! looked up and its methods listed, a trait of the standard library is read from the table
//! below, and anything else that may be a trait is reported rather than guessed.

use super::rust::Layout;
use super::rust_items::{Kind, Leaf};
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
            match text::before(code, offset) {
                Before::Member if rest.starts_with('(') || rest.starts_with("::") => {
                    calls.any_method = true;
                    calls.names.insert(word.to_owned());
                }
                Before::Path if segment_before(code, offset).is_some_and(type_like) => {
                    calls.names.insert(word.to_owned());
                }
                Before::Other if rest.starts_with('!') && !rest.starts_with("!=") => {
                    calls.macros.insert(word.to_owned());
                    if matches!(word, "write" | "writeln") && !formatter_receiver(code, rest) {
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

    /// Whether a trait the code does not spell could serve it: it calls a method, or a macro
    /// that calls one (`write!`).
    pub(super) fn may_need_traits(&self) -> bool {
        self.any_method || self.trait_writes
    }
}

/// Whether the `write!`/`writeln!` invocation whose `!` starts `invocation` writes into a
/// parameter the code declares as a `Formatter` (`f: &mut fmt::Formatter<'_>`), whose inherent
/// `write_fmt` needs no trait.
fn formatter_receiver(code: &str, invocation: &str) -> bool {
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
    if receiver.is_empty()
        || !receiver
            .chars()
            .all(|character| character == '_' || character.is_alphanumeric())
    {
        return false;
    }
    text::words(code).into_iter().any(|(offset, word)| {
        let declared = code
            .get(offset + word.len()..)
            .unwrap_or_default()
            .trim_start();
        let Some(annotation) = declared
            .strip_prefix(':')
            .filter(|tail| !tail.starts_with(':'))
        else {
            return false;
        };
        let end = annotation
            .find([',', ')', '=', ';'])
            .unwrap_or(annotation.len());
        word == receiver
            && text::before(code, offset) == Before::Other
            && annotation
                .get(..end)
                .is_some_and(|written| written.contains("Formatter"))
    })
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
        return match rust_modules::item_in(files, &layout.prefix, &layout.root, module, item_name) {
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
    if let Some((methods, macros)) = known(&leaf.path_with_name()) {
        return if calls.uses(methods, macros) {
            TraitUse::Needed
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

/// Whether an import that code does not spell may still serve its method calls: a trait of
/// this crate, an `Ext` extension trait, or one of the traits imported for their methods.
pub(super) fn trait_like(
    layout: &Layout,
    files: &mut Files<'_>,
    leaf: &Leaf,
    absolute: Option<&[String]>,
) -> bool {
    if let Some((name, module)) = absolute.and_then(<[String]>::split_last) {
        return rust_modules::item_in(files, &layout.prefix, &layout.root, module, name)
            .is_some_and(|item| item.kind == Kind::Trait);
    }
    let name = leaf.name.as_str();
    name.ends_with("Ext")
        || METHOD_TRAITS.contains(&name)
        || known(&leaf.path_with_name()).is_some()
}

/// The methods and macros of a standard-library trait, by its path (`core::`/`alloc::` read as
/// `std::`).
fn known(path: &[String]) -> Option<(&'static [&'static str], &'static [&'static str])> {
    let (root, rest) = path.split_first()?;
    if !matches!(root.as_str(), "std" | "core" | "alloc") {
        return None;
    }
    let written = rest.join("::");
    KNOWN
        .iter()
        .find(|(path, _, _)| *path == written)
        .map(|(_, methods, macros)| (*methods, *macros))
}

/// Traits of the standard library imported for their methods: path below `std::`, every method
/// and associated function, and the macros that call them.
const KNOWN: [(&str, &[&str], &[&str]); 26] = [
    (
        "fmt::Write",
        &["write_str", "write_char", "write_fmt"],
        &["write", "writeln"],
    ),
    (
        "io::Write",
        &[
            "write",
            "write_all",
            "write_vectored",
            "write_all_vectored",
            "flush",
            "write_fmt",
            "by_ref",
        ],
        &["write", "writeln"],
    ),
    (
        "io::Read",
        &[
            "read",
            "read_vectored",
            "read_to_end",
            "read_to_string",
            "read_exact",
            "read_buf",
            "read_buf_exact",
            "bytes",
            "chain",
            "take",
            "by_ref",
        ],
        &[],
    ),
    (
        "io::BufRead",
        &[
            "fill_buf",
            "consume",
            "has_data_left",
            "read_until",
            "skip_until",
            "read_line",
            "split",
            "lines",
        ],
        &[],
    ),
    (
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
    ("io::IsTerminal", &["is_terminal"], &[]),
    (
        "error::Error",
        &["source", "description", "cause", "provide"],
        &[],
    ),
    ("str::FromStr", &["from_str"], &[]),
    ("hash::Hash", &["hash", "hash_slice"], &[]),
    (
        "hash::Hasher",
        &[
            "finish",
            "write",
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
            "write_str",
        ],
        &[],
    ),
    ("hash::BuildHasher", &["build_hasher", "hash_one"], &[]),
    ("borrow::Borrow", &["borrow"], &[]),
    ("borrow::BorrowMut", &["borrow_mut"], &[]),
    ("any::Any", &["type_id"], &[]),
    ("iter::FromIterator", &["from_iter"], &[]),
    (
        "iter::Extend",
        &["extend", "extend_one", "extend_reserve"],
        &[],
    ),
    (
        "iter::DoubleEndedIterator",
        &[
            "next_back",
            "advance_back_by",
            "nth_back",
            "try_rfold",
            "rfold",
            "rfind",
        ],
        &[],
    ),
    ("iter::ExactSizeIterator", &["len", "is_empty"], &[]),
    ("ops::Deref", &["deref"], &[]),
    ("ops::DerefMut", &["deref_mut"], &[]),
    ("ops::Index", &["index"], &[]),
    ("ops::IndexMut", &["index_mut"], &[]),
    ("fmt::Debug", &["fmt"], &[]),
    ("fmt::Display", &["fmt"], &[]),
    ("convert::TryFrom", &["try_from"], &[]),
    ("convert::TryInto", &["try_into"], &[]),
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
    fn standard_traits_are_known_under_core_too() {
        assert!(known(&path("std::fmt::Write")).is_some());
        assert!(known(&path("core::fmt::Write")).is_some());
        assert!(known(&path("std::io::Read")).is_some());
        assert!(known(&path("itertools::Itertools")).is_none());
        assert!(known(&path("std::collections::HashMap")).is_none());
    }
}
