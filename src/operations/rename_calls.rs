//! Method call sites: which ones a rename proves, and the refusal when some stay unproven.
//!
//! No parse knows the type of a call's receiver, so `x.name(..)` is attributed to the renamed
//! method only when nothing else could answer to that call: the name is not a method of the
//! standard library (a generated list, see [`standard`]) or of a dependency (a Rust repository's
//! `Cargo.lock` is read, see [`dependencies`]), and the repository declares nothing else that a
//! `.name(..)` could reach in the method's language — in Rust another method (a field or a free
//! function never answers to a dot call), in a script any other declaration, with the name never
//! written other than as a member. Those calls are renamed with `LEXICAL_EXACT` provenance. A
//! Rust associated function that takes no `self` cannot be called with a dot at all, so every
//! `.name(..)` is another type's method.
//!
//! In a script, a member whose receiver is provably outside the repository — a global the file
//! never rebinds, a module or binding imported from a package (see [`receivers`]) — is never the
//! method: it is neither renamed nor held against the rename, and a graph edge that resolved it
//! to the method is dropped.
//!
//! When a method's call sites stay unproven, renaming its declaration alone leaves every caller
//! calling a name that no longer exists. That plan is never offered: the rename is `BLOCKED`
//! with the sites listed, rather than previewed as an applicable `PARTIAL` plan. Two kinds of
//! method are refused even with no call site in sight: one side of a trait (the trait and its
//! implementations must be renamed together), and a method the runtime calls implicitly
//! (`__str__`, `toString`, a lifecycle hook).

mod dependencies;
mod inherit;
mod receivers;
mod standard;

pub(super) use inherit::{Renamed, inherited};

use super::rename_paths::{self, MethodWanted, Shape};
use super::rename_symbol::{Rename, Role, add_site, drop_reference};
use crate::lexical::Occurrence;
use blazingly_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{NodeKind, RepositoryState};

/// The method a rename starts from.
pub(super) struct Method<'a> {
    pub id: &'a str,
    pub file: &'a str,
    pub name: &'a str,
}

/// What the method proofs found beyond the planned sites.
#[derive(Default)]
pub(super) struct Proved {
    /// Occurrences that provably name something else.
    pub other: BTreeSet<(String, usize)>,
    /// Why `.name(..)` calls were not attributed to the method by its name; `None` when they
    /// were, or when the method cannot be called with a dot.
    pub unproven: Option<&'static str>,
}

/// The language family of a file: code in one family calls a symbol of another only through a
/// foreign-function or ABI boundary.
pub(super) fn family(path: &str) -> Option<&'static str> {
    let extension = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    Some(match extension.as_str() {
        "rs" => "rust",
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => "script",
        "py" | "pyi" => "python",
        "go" => "go",
        "java" | "kt" | "kts" | "scala" => "jvm",
        "cs" => "dotnet",
        "sol" => "solidity",
        "rb" => "ruby",
        "php" => "php",
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => "c",
        "sql" => "sql",
        _ => return None,
    })
}

/// Adds the method's proven paths and calls to `planned`, drops graph references that provably
/// name something else, and says why calls stayed unproven.
pub(super) fn prove(
    state: &RepositoryState,
    method: &Method<'_>,
    code: &BTreeMap<String, Vec<Occurrence>>,
    sources: &BTreeMap<String, String>,
    planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
) -> Proved {
    let declared = planned.get(method.file).and_then(|sites| {
        sites
            .iter()
            .find(|(_, role)| **role == Role::Declaration)
            .map(|(offset, _)| *offset)
    });
    let Some(declared) = declared else {
        return Proved {
            unproven: Some("UNKNOWN_DECLARATION"),
            ..Proved::default()
        };
    };
    // Each file of the method's language is blanked to its code once, for every check below.
    let texts: BTreeMap<String, String> = code
        .keys()
        .filter(|path| family(path).is_some() && family(path) == family(method.file))
        .filter_map(|path| {
            let source = sources.get(path)?;
            Some((path.clone(), crate::lexical::code_only(path, source)))
        })
        .collect();
    let context = Context {
        state,
        method,
        declared,
        code,
        sources,
        texts,
    };
    match family(method.file) {
        Some("rust") => context.rust(planned),
        Some(kind @ ("script" | "python")) => context.script(kind, planned),
        _ => Proved {
            unproven: Some("UNSUPPORTED_LANGUAGE"),
            ..Proved::default()
        },
    }
}

/// Everything one method proof reads.
struct Context<'a> {
    state: &'a RepositoryState,
    method: &'a Method<'a>,
    declared: usize,
    code: &'a BTreeMap<String, Vec<Occurrence>>,
    sources: &'a BTreeMap<String, String>,
    /// The code-only text of every file of the method's language holding its name.
    texts: BTreeMap<String, String>,
}

impl Context<'_> {
    fn rust(&self, planned: &mut BTreeMap<String, BTreeMap<usize, Role>>) -> Proved {
        let method = self.method;
        let Some(source) = self.sources.get(method.file) else {
            return Proved {
                unproven: Some("UNKNOWN_DECLARATION"),
                ..Proved::default()
            };
        };
        let (shape, owner) = rename_paths::owner_of_method(source, self.declared, method.name);
        let mut proved = Proved::default();
        if let Shape::Inherent { .. } = shape {
            let mut all = self.sources.clone();
            if let Some(owner) = owner.as_deref() {
                for (path, text) in rust_files_mentioning(self.state, owner) {
                    all.entry(path).or_insert(text);
                }
            }
            let wanted = MethodWanted {
                declaring: method.file,
                declared: self.declared,
                name: method.name,
                occurrences: self.code,
                codes: &self.texts,
            };
            let found = rename_paths::method_sites(self.state, &wanted, &all);
            for (path, offset) in found.sites {
                add_site(planned, path, offset, Role::Path);
            }
            proved.other = found.other;
        }
        let calls = self.calls("rust");
        proved.unproven = match shape {
            Shape::Inherent { receiver: false } => {
                // Only a method taking `self` can be called with a dot.
                proved.other.extend(calls);
                None
            }
            Shape::Inherent { receiver: true } => {
                // With no `.name(..)` call anywhere there is nothing to attribute, and the
                // dependencies need not be read.
                let why = if calls.is_empty() {
                    None
                } else {
                    self.rust_unique()
                };
                if why.is_none() {
                    for (path, offset) in calls {
                        add_site(planned, path, offset, Role::MethodCall);
                    }
                }
                why
            }
            Shape::Trait => Some("TRAIT_METHOD"),
            Shape::Unknown => Some("UNKNOWN_DECLARATION"),
        };
        for (path, offset) in &proved.other {
            drop_reference(planned, path, *offset);
        }
        proved
    }

    fn script(
        &self,
        kind: &'static str,
        planned: &mut BTreeMap<String, BTreeMap<usize, Role>>,
    ) -> Proved {
        let name = self.method.name;
        let outside = self.outside(kind);
        for (path, offset) in &outside {
            drop_reference(planned, path, *offset);
        }
        let standard = if kind == "python" {
            standard::python(name)
        } else {
            standard::script(name)
        };
        let why = if standard::implicit(self.method.file, name) {
            Some("IMPLICIT_PROTOCOL")
        } else if standard {
            Some("STANDARD_NAME")
        } else if self.declared_elsewhere(kind) {
            Some("DECLARED_ELSEWHERE")
        } else {
            self.script_uses(kind, &outside)
        };
        if why.is_none() {
            // Every other occurrence is a member (`script_uses` proved it), read or called: the
            // method, since nothing else carries the name. `this.handler.bind(this)` included.
            for (path, _, occurrences) in self.family_files(kind) {
                for occurrence in occurrences {
                    let key = (path.to_owned(), occurrence.start);
                    let declaration = path == self.method.file && occurrence.start == self.declared;
                    if !declaration && !outside.contains(&key) {
                        add_site(planned, key.0, key.1, Role::MethodCall);
                    }
                }
            }
        }
        Proved {
            other: outside,
            unproven: why,
        }
    }

    /// The members of the method's name whose receiver is provably outside the repository.
    fn outside(&self, kind: &str) -> BTreeSet<(String, usize)> {
        let repository = receivers::Repository::read(self.state);
        let mut found = BTreeSet::new();
        for (path, text, occurrences) in self.family_files(kind) {
            let Some(source) = self.sources.get(path) else {
                continue;
            };
            let file = receivers::ScriptFile::new(path, source, text);
            for occurrence in occurrences {
                if file.outside(&repository, occurrence.start) {
                    found.insert((path.to_owned(), occurrence.start));
                }
            }
        }
        found
    }

    /// The occurrences in the files of `kind`, with each file's code-only text.
    fn family_files(&self, kind: &str) -> Vec<(&str, &str, &[Occurrence])> {
        self.code
            .iter()
            .filter(|(path, _)| family(path) == Some(kind))
            .filter_map(|(path, found)| {
                let text = self.texts.get(path)?;
                Some((path.as_str(), text.as_str(), found.as_slice()))
            })
            .collect()
    }

    /// Every `.name(..)` call (`.name::<T>(..)` in Rust, `.name?.(..)` in a script) in the files
    /// of `kind`.
    fn calls(&self, kind: &str) -> Vec<(String, usize)> {
        let mut found = Vec::new();
        for (path, text, occurrences) in self.family_files(kind) {
            for occurrence in occurrences {
                if path == self.method.file && occurrence.start == self.declared {
                    continue;
                }
                let head = text[..occurrence.start].trim_end();
                let tail = text[occurrence.end..].trim_start();
                let member = head.ends_with('.') && !head.ends_with("..");
                let called = tail.starts_with('(')
                    || (kind == "rust" && tail.starts_with("::<"))
                    || (kind == "script" && tail.starts_with("?.("));
                if member && called {
                    found.push((path.to_owned(), occurrence.start));
                }
            }
        }
        found
    }

    /// Another symbol of the same name in the method's language, as the graph knows it.
    fn declared_elsewhere(&self, kind: &str) -> bool {
        self.state.graph().nodes().iter().any(|node| {
            node.id.as_str() != self.method.id
                && !matches!(
                    node.kind,
                    NodeKind::File | NodeKind::Repository | NodeKind::Module
                )
                && super::name_net::bare_name(&node.label) == self.method.name
                && node
                    .span
                    .as_ref()
                    .is_some_and(|span| family(&span.file.replace('\\', "/")) == Some(kind))
        })
    }

    /// Why a Rust `.name(..)` call might not be this method: the name is a standard one, another
    /// method carries it, or a dependency declares a `fn` of that name.
    ///
    /// Only a method answers to `x.name(..)` in Rust: the compiler refuses to call a field that
    /// way (`(x.name)(..)` is how a callable field is called), and a free function or a local is
    /// never reached through a receiver. So a field, a free `fn` or a binding of the same name
    /// does not make the call ambiguous; another `fn name` in an `impl` or a trait does, in the
    /// repository or in any dependency.
    fn rust_unique(&self) -> Option<&'static str> {
        if standard::rust(self.method.name) {
            return Some("STANDARD_NAME");
        }
        let graph = self.state.graph();
        let rust_node = |kind: NodeKind| {
            graph
                .nodes()
                .iter()
                .filter(move |node| {
                    node.id.as_str() != self.method.id
                        && node.kind == kind
                        && super::name_net::bare_name(&node.label) == self.method.name
                })
                .filter_map(|node| node.span.as_ref())
                .filter(|span| family(&span.file) == Some("rust"))
                .map(|span| (span.file.replace('\\', "/"), span.start.line))
        };
        if rust_node(NodeKind::Method).next().is_some() {
            return Some("DECLARED_ELSEWHERE");
        }
        let free = rust_node(NodeKind::Function).collect::<BTreeSet<_>>();
        for (path, text, occurrences) in self.family_files("rust") {
            let derives = derives_methods(text);
            for occurrence in occurrences {
                if path == self.method.file && occurrence.start == self.declared {
                    continue;
                }
                let declares = word_before(text[..occurrence.start].trim_end()) == "fn";
                if declares && !free.contains(&(path.to_owned(), occurrence.line)) {
                    // A `fn` the graph does not know as a free function: perhaps another type's
                    // method, in an `impl` nested in a body or generated by a macro.
                    return Some("DECLARED_ELSEWHERE");
                }
                let tail = text[occurrence.end..].trim_start();
                if derives && tail.starts_with(':') && !tail.starts_with("::") {
                    // A field beside a derive that may generate a method named after it: a
                    // getter (`#[derive(Getters)]`) or a builder setter (`#[derive(Builder)]`).
                    return Some("DERIVED_ACCESSOR");
                }
            }
        }
        let rust_files = graph
            .nodes()
            .iter()
            .filter(|node| node.kind == NodeKind::File)
            .map(|node| node.label.replace('\\', "/"))
            .filter(|path| family(path) == Some("rust"))
            .collect::<Vec<_>>();
        match dependencies::declare(self.state.root(), &rust_files, self.method.name) {
            dependencies::Declared::Read(false) => None,
            dependencies::Declared::Read(true) => Some("DEPENDENCY_NAME"),
            dependencies::Declared::Unreadable => Some("DEPENDENCY_UNREADABLE"),
        }
    }

    /// Why a script `.name(..)` call might not be this method: another declaration of the name,
    /// a use of it other than as a member, or a member assigned, which defines a property.
    /// Members read from outside the repository (`outside`) say nothing either way.
    fn script_uses(&self, kind: &str, outside: &BTreeSet<(String, usize)>) -> Option<&'static str> {
        for (path, text, occurrences) in self.family_files(kind) {
            let Some(source) = self.sources.get(path) else {
                continue;
            };
            if let Some(facts) = weavatrix_parse::extract_path(path, source) {
                let rival = facts.declarations.iter().any(|declaration| {
                    declaration.name == self.method.name
                        && !(path == self.method.file
                            && (declaration.span.start..=declaration.span.end)
                                .contains(&self.declared))
                });
                if rival {
                    return Some("DECLARED_ELSEWHERE");
                }
            }
            for occurrence in occurrences {
                if (path == self.method.file && occurrence.start == self.declared)
                    || outside.contains(&(path.to_owned(), occurrence.start))
                {
                    continue;
                }
                let head = text[..occurrence.start].trim_end();
                if !head.ends_with('.') || head.ends_with("..") {
                    return Some("USED_UNQUALIFIED");
                }
                if assigned(text[occurrence.end..].trim_start()) {
                    return Some("ASSIGNED_MEMBER");
                }
            }
        }
        None
    }
}

/// Every indexed Rust file whose text mentions `name` anywhere, by path: the files whose `use`
/// items may reach a type of that name. A plain substring test, since a stray mention in a
/// comment costs one parse and a missed file costs a re-export.
fn rust_files_mentioning(state: &RepositoryState, name: &str) -> BTreeMap<String, String> {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|path| family(path) == Some("rust"))
        .filter_map(|path| {
            let source = crate::evidence::read_source(state.root(), &path)?;
            source.contains(name).then_some((path, source))
        })
        .collect()
}

/// Derives that generate no method named after a field.
const PLAIN_DERIVES: [&str; 14] = [
    "Debug",
    "Clone",
    "Copy",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "Hash",
    "Default",
    "Serialize",
    "Deserialize",
    "Error",
    "Display",
    "From",
];

/// Whether code-only Rust text derives anything beyond [`PLAIN_DERIVES`]: a derive the backend
/// cannot read may give the type a method for each field.
fn derives_methods(code: &str) -> bool {
    code.match_indices("derive").any(|(at, _)| {
        let Some(inner) = code[at + 6..].trim_start().strip_prefix('(') else {
            return false;
        };
        inner
            .split(')')
            .next()
            .unwrap_or_default()
            .split(',')
            .map(|derive| derive.trim().rsplit("::").next().unwrap_or_default())
            .any(|derive| !derive.is_empty() && !PLAIN_DERIVES.contains(&derive))
    })
}

/// `= x`, `+= x` and the other assignment operators, but not `==`, `===` or `=>`.
fn assigned(tail: &str) -> bool {
    let operator = tail
        .find(|character: char| !"=+-*/%&|^<>?!".contains(character))
        .map_or(tail, |end| &tail[..end]);
    operator.ends_with('=')
        && !matches!(operator, "==" | "===" | "!=" | "!==" | "<=" | ">=")
        && !operator.starts_with("=>")
}

fn word_before(head: &str) -> &str {
    let start = head
        .rfind(|character: char| !(character.is_alphanumeric() || character == '_'))
        .map_or(0, |index| index + 1);
    &head[start..]
}

/// What each reason for an unproven call means, for the refusal.
fn explain(why: &str, name: &str) -> String {
    match why {
        "TRAIT_METHOD" => format!(
            "`{name}` belongs to a trait or a trait implementation: the trait and every \
             implementation would have to be renamed with it"
        ),
        "DECLARED_ELSEWHERE" => format!(
            "another method (in a script, any other declaration) is also named `{name}`, so a \
             `.{name}(..)` call cannot be attributed by its name"
        ),
        "STANDARD_NAME" => format!(
            "`{name}` is also a method of the standard library or a common dependency, so a \
             `.{name}(..)` call may be one of those"
        ),
        "DEPENDENCY_NAME" => format!(
            "a dependency of the repository (read from its Cargo.lock) declares a `fn {name}`, \
             so a `.{name}(..)` call may be that dependency's method"
        ),
        "DEPENDENCY_UNREADABLE" => format!(
            "the source of a direct dependency could not be found, so whether it declares a \
             `fn {name}` that a `.{name}(..)` call may reach is unknown"
        ),
        "DERIVED_ACCESSOR" => format!(
            "a field `{name}` sits beside a derive this backend cannot read (`Getters`, \
             `Builder`, ...), which may generate a `{name}` method a `.{name}(..)` call reaches"
        ),
        "IMPLICIT_PROTOCOL" => format!(
            "`{name}` is a method the runtime or a framework calls implicitly (`str()`, \
             formatting, a template, a lifecycle hook), so code that never writes its name still \
             calls it"
        ),
        "USED_UNQUALIFIED" => format!(
            "`{name}` is also written other than as a member (a local, a key, a destructuring), \
             so its calls cannot be attributed by the name"
        ),
        "ASSIGNED_MEMBER" => format!(
            "a `.{name}` member is assigned somewhere, which defines a property of that name on \
             another object"
        ),
        _ => format!("the declaration of `{name}` could not be read as a method of one type"),
    }
}

/// The refusal for a method rename that would leave callers on the old name: unproven call
/// sites, one side of a trait, or a method the runtime calls without naming it.
///
/// `batch` holds every rename planned with this one (just this one for `rename_symbol`): a trait
/// method is renamed when every `fn` of its name in the repository's Rust is renamed with it, to
/// the same new name.
pub(super) fn left_calls(
    state: &RepositoryState,
    rename: &Rename,
    batch: &[Rename],
) -> Option<Value> {
    let scope = rename.scope.as_ref()?;
    if !scope.method {
        return None;
    }
    let calls = rename.call_sites;
    let always = match rename.call_proof {
        Some("IMPLICIT_PROTOCOL") => true,
        Some("TRAIT_METHOD") => !whole_trait(state, rename, batch),
        _ => false,
    };
    if !always && calls == 0 {
        return None;
    }
    let because = rename.call_proof.map_or_else(
        || {
            "some of its uses could not be proven to be this method (a path through a type that \
             does not resolve, or a member read without a call)"
                .to_owned()
        },
        |why| explain(why, &rename.old_name),
    );
    let reason = if calls > 0 {
        format!(
            "renaming only the declaration would leave {calls} call site(s) calling the old name \
             `{}`: {because}",
            rename.old_name
        )
    } else if rename.call_proof == Some("TRAIT_METHOD") {
        format!(
            "renaming `{}` on one side of its trait would leave the trait and its \
             implementations disagreeing, which does not compile: {because}",
            rename.old_name
        )
    } else {
        format!(
            "renaming `{}` changes behaviour with no call site to rename: {because}",
            rename.old_name
        )
    };
    Some(json!({
        "status": "BLOCKED",
        "reason": reason,
        "oldName": rename.old_name,
        "newName": rename.new_name,
        "callSites": calls,
        "callProof": rename.call_proof,
        "provenEdits": rename.edits(),
        "uncertainReferences": rename.uncertain,
        "uncertainCount": rename.uncertain_count,
        "next": "nothing was planned. Every uncertainReference of form METHOD_CALL, PATH or \
                 MEMBER may call this method and rename_symbol cannot prove which do; rename the \
                 declaration and the calls that are this method's together by hand, or give the \
                 method a name no other symbol carries first. A trait method is renamed with \
                 rename_related_symbols, the trait's declaration and every implementation in one \
                 batch.",
    }))
}

/// Whether every Rust `fn` carrying the trait method's name — the trait's declaration and each
/// implementation — is renamed in `batch`, to the same new name, and every implementation's
/// trait is one of the repository's traits renamed with it. An implementation of a trait from
/// outside the repository (`impl Display for X { fn fmt }`) can never be renamed.
fn whole_trait(state: &RepositoryState, rename: &Rename, batch: &[Rename]) -> bool {
    let Some(sites) = trait_sites(state, &rename.old_name) else {
        return false;
    };
    let renamed = renamed_declarations(rename, batch);
    let declared_traits = sites
        .iter()
        .filter_map(|(_, _, header)| match header {
            Header::Trait(name) => Some(name.as_str()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    sites.iter().all(|(file, offset, header)| {
        renamed.contains(&(file.clone(), *offset))
            && match header {
                Header::Implementation(name) => declared_traits.contains(name.as_str()),
                Header::Trait(_) | Header::Other => true,
            }
    })
}

/// The declarations the renames of `batch` with this rename's old and new names start from.
fn renamed_declarations(rename: &Rename, batch: &[Rename]) -> BTreeSet<(String, usize)> {
    batch
        .iter()
        .filter(|other| other.old_name == rename.old_name && other.new_name == rename.new_name)
        .filter_map(|other| {
            let scope = other.scope.as_ref()?;
            let declared = other
                .planned
                .get(&scope.declaring)?
                .iter()
                .find(|(_, role)| *role == Role::Declaration)?;
            Some((scope.declaring.clone(), declared.0))
        })
        .collect()
}

/// What encloses a `fn`: a trait's declaration, a trait's implementation, or anything else.
enum Header {
    Trait(String),
    Implementation(String),
    Other,
}

/// Every `fn name` in the repository's Rust, by file and offset, with what encloses it; `None`
/// when a Rust file could not be read.
fn trait_sites(state: &RepositoryState, name: &str) -> Option<Vec<(String, usize, Header)>> {
    let (found, unreadable) = crate::lexical::repository_occurrences(state, name);
    if unreadable.iter().any(|file| family(file) == Some("rust")) {
        return None;
    }
    let mut codes: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut sites = Vec::new();
    for found in &found {
        if !found.occurrence.context.is_code() || family(&found.file) != Some("rust") {
            continue;
        }
        let code = codes.entry(found.file.clone()).or_insert_with(|| {
            crate::evidence::read_source(state.root(), &found.file)
                .map(|source| crate::lexical::code_only(&found.file, &source))
        });
        let code = code.as_deref()?;
        if word_before(code[..found.occurrence.start].trim_end()) != "fn" {
            continue;
        }
        sites.push((
            found.file.clone(),
            found.occurrence.start,
            enclosing_header(code, found.occurrence.start),
        ));
    }
    Some(sites)
}

/// The header of the innermost `{` block around `at` in code-only Rust text.
fn enclosing_header(code: &str, at: usize) -> Header {
    let mut depth = 0_usize;
    for (index, byte) in code.as_bytes()[..at].iter().enumerate().rev() {
        match byte {
            b'}' => depth += 1,
            b'{' if depth > 0 => depth -= 1,
            b'{' => {
                let begin = code[..index]
                    .rfind([';', '{', '}'])
                    .map_or(0, |boundary| boundary + 1);
                let header = code[begin..index].split_whitespace().collect::<Vec<_>>();
                let segment = |word: &str| {
                    word.split('<')
                        .next()
                        .unwrap_or_default()
                        .rsplit("::")
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(|character: char| {
                            !(character.is_alphanumeric() || character == '_')
                        })
                        .to_owned()
                };
                if let Some(position) = header.iter().position(|word| *word == "trait") {
                    return header
                        .get(position + 1)
                        .map_or(Header::Other, |name| Header::Trait(segment(name)));
                }
                if header.iter().any(|word| word.starts_with("impl"))
                    && let Some(position) = header.iter().position(|word| *word == "for")
                    && position > 0
                {
                    return Header::Implementation(segment(header[position - 1]));
                }
                return Header::Other;
            }
            _ => {}
        }
    }
    Header::Other
}

#[cfg(test)]
mod tests {
    use super::{Header, assigned, enclosing_header, family};

    #[test]
    fn a_fn_knows_the_trait_or_implementation_around_it() {
        let code = "pub trait Shape {\n    fn area(&self) -> f64;\n}\n\nimpl<T> crate::a::Shape<T> for Circle {\n    fn area(&self) -> f64 {\n        1.0\n    }\n}\n\nimpl Circle {\n    fn grow(&self) {}\n}\n";
        let at = |needle: &str, nth: usize| {
            code.match_indices(needle)
                .nth(nth)
                .map(|(at, _)| at)
                .expect("needle")
        };
        assert!(
            matches!(enclosing_header(code, at("area", 0)), Header::Trait(name) if name == "Shape")
        );
        assert!(
            matches!(enclosing_header(code, at("area", 1)), Header::Implementation(name) if name == "Shape")
        );
        assert!(matches!(
            enclosing_header(code, at("grow", 0)),
            Header::Other
        ));
    }

    #[test]
    fn assignments_are_told_from_comparisons_and_arrows() {
        assert!(assigned("= 3"));
        assert!(assigned("+= 1"));
        assert!(assigned("??= x"));
        assert!(!assigned("== 3"));
        assert!(!assigned("=== 3"));
        assert!(!assigned("=> 1"));
        assert!(!assigned("(1)"));
    }

    #[test]
    fn languages_fall_into_families() {
        assert_eq!(family("a/b.rs"), Some("rust"));
        assert_eq!(family("a/b.tsx"), Some("script"));
        assert_eq!(family("a/b.mjs"), family("a/c.ts"));
        assert_eq!(family("a/b.pyi"), Some("python"));
        assert_eq!(family("a/b.vue"), None);
    }
}
