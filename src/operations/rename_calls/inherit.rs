//! A new method name the receiver already answers to through inheritance.
//!
//! A sibling method of the same type carrying the new name is a plain clash (see
//! `rename_checks`). The quieter case is a name the type gets from elsewhere: a subclass or a base
//! class declaring it (JavaScript, TypeScript, Python), or a trait the type implements — a
//! repository trait's default method, a derived or implemented standard trait (Rust). Renaming
//! into such a name compiles and runs, and silently changes which method a call reaches: a
//! subclass's `bumpDown` now overrides the renamed method, and `r.beta_go()`, which ran the
//! trait's default, now runs the renamed inherent method. Each is a conflict. So is a new name a
//! runtime calls implicitly (`toString`, `__str__`).

use super::standard;
use crate::evidence::read_source;
use std::collections::{BTreeMap, BTreeSet};
use weavatrix_rust::{NodeKind, RepositoryState};

/// One conflict: its kind, file, 1-based line and reason.
pub(in crate::operations) type Inherited = (&'static str, String, u32, String);

/// The method being renamed.
pub(in crate::operations) struct Renamed<'a> {
    pub declaring: &'a str,
    /// Byte offset of the declared name.
    pub declared: usize,
    pub old: &'a str,
    pub new: &'a str,
    /// The enclosing class, as the parser reports it (scripts).
    pub owner: Option<&'a str>,
    /// Occurrences of the new name another rename of the batch moves away.
    pub away: &'a BTreeSet<(String, usize)>,
}

/// Every way the renamed method's receiver already answers to the new name.
pub(in crate::operations) fn inherited(
    state: &RepositoryState,
    renamed: &Renamed<'_>,
) -> Vec<Inherited> {
    let mut found = Vec::new();
    if standard::implicit(renamed.declaring, renamed.new) {
        found.push((
            "PROTOCOL_NAME",
            renamed.declaring.to_owned(),
            0,
            format!(
                "`{}` is a method the runtime or a framework calls implicitly; renaming `{}` to \
                 it changes behaviour with no call site to show for it",
                renamed.new, renamed.old
            ),
        ));
    }
    match super::family(renamed.declaring) {
        Some("rust") => found.extend(rust(state, renamed)),
        Some(kind @ ("script" | "python")) => found.extend(script(state, renamed, kind)),
        _ => {}
    }
    found
}

/// The files of one language family, read, with their code-only text.
fn family_files(
    state: &RepositoryState,
    kind: &str,
    mention: &str,
) -> Vec<(String, String, String)> {
    state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File)
        .map(|node| node.label.replace('\\', "/"))
        .filter(|path| super::family(path) == Some(kind))
        .filter_map(|path| {
            let source = read_source(state.root(), &path)?;
            if !source.contains(mention) {
                return None;
            }
            let code = crate::lexical::code_only(&path, &source);
            Some((path, source, code))
        })
        .collect()
}

fn line_of(source: &str, offset: usize) -> u32 {
    u32::try_from(source[..offset.min(source.len())].matches('\n').count() + 1).unwrap_or(u32::MAX)
}

fn identifier(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

/// The whole-word occurrences of `word` in `code`.
fn words<'c>(code: &'c str, word: &'c str) -> impl Iterator<Item = usize> + 'c {
    code.match_indices(word).filter_map(move |(start, _)| {
        let end = start + word.len();
        let before = code[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !identifier(c));
        let after = code[end..].chars().next().is_none_or(|c| !identifier(c));
        (before && after).then_some(start)
    })
}

/// The identifier starting at the beginning of `text`, after whitespace.
fn leading_word(text: &str) -> &str {
    let text = text.trim_start();
    let end = text.find(|c: char| !identifier(c)).unwrap_or(text.len());
    &text[..end]
}

/// The last path segment of a type or class expression, generic arguments dropped:
/// `React.Component` → `Component`, `crate::a::Base<T>` → `Base`.
fn last_segment(text: &str) -> &str {
    let text = text.split('<').next().unwrap_or_default().trim();
    let text = text.trim_start_matches('&').trim_start();
    let text = text.strip_prefix("mut ").unwrap_or(text).trim_start();
    let text = text.strip_prefix("dyn ").unwrap_or(text).trim_start();
    text.rsplit(['.', ':']).next().unwrap_or_default().trim()
}

/// The index one past the brace closing the one opening at `open`.
fn block_end(code: &str, open: usize) -> usize {
    let mut depth = 0_usize;
    for (index, byte) in code.bytes().enumerate().skip(open) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
    }
    code.len()
}

// ---------------------------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------------------------

/// One script class: where it is declared, its bases' names and the names its body declares.
struct Class {
    file: String,
    bases: Vec<String>,
    members: BTreeMap<String, (usize, u32)>,
}

fn script(state: &RepositoryState, renamed: &Renamed<'_>, kind: &str) -> Vec<Inherited> {
    let Some(owner) = renamed.owner else {
        return Vec::new();
    };
    let python = kind == "python";
    let mut classes: BTreeMap<String, Vec<Class>> = BTreeMap::new();
    for (path, source, code) in family_files(state, kind, "class") {
        let facts = weavatrix_parse::extract_path(&path, &source).unwrap_or_default();
        for (name, bases) in class_headers(&code, python) {
            let members = facts
                .declarations
                .iter()
                .filter(|declaration| declaration.owner.as_deref() == Some(name.as_str()))
                .map(|declaration| {
                    (
                        declaration.name.clone(),
                        (declaration.span.start, declaration.span.line),
                    )
                })
                .collect();
            classes.entry(name).or_default().push(Class {
                file: path.clone(),
                bases,
                members,
            });
        }
    }
    let (subclasses, bases, external) = hierarchy(&classes, owner);
    let mut found = Vec::new();
    for (relation, names) in [("subclass", &subclasses), ("base class", &bases)] {
        for name in names {
            for class in classes.get(name).into_iter().flatten() {
                let Some((offset, line)) = class.members.get(renamed.new) else {
                    continue;
                };
                if renamed.away.contains(&(class.file.clone(), *offset)) {
                    continue;
                }
                found.push((
                    "NAME_INHERITED",
                    class.file.clone(),
                    *line,
                    format!(
                        "`{name}`, a {relation} of `{owner}`, already has a member `{}`: \
                         renaming `{}` to it changes which method a call on those objects runs",
                        renamed.new, renamed.old
                    ),
                ));
            }
        }
    }
    let standard = if python {
        standard::python(renamed.new)
    } else {
        standard::script(renamed.new)
    };
    if let Some(base) = external.iter().next().filter(|_| standard) {
        found.push((
            "NAME_INHERITED",
            renamed.declaring.to_owned(),
            0,
            format!(
                "`{owner}` extends `{base}`, which is not in the repository and may already have \
                 a method `{}`",
                renamed.new
            ),
        ));
    }
    found
}

/// The subclasses of `owner` (transitively), its repository base classes, and the names of
/// bases the repository does not declare.
fn hierarchy(
    classes: &BTreeMap<String, Vec<Class>>,
    owner: &str,
) -> (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>) {
    let mut subclasses = BTreeSet::new();
    let mut frontier = vec![owner.to_owned()];
    while let Some(current) = frontier.pop() {
        for (name, declared) in classes {
            if declared.iter().any(|class| class.bases.contains(&current))
                && name != owner
                && subclasses.insert(name.clone())
            {
                frontier.push(name.clone());
            }
        }
    }
    let mut bases = BTreeSet::new();
    let mut external = BTreeSet::new();
    let mut frontier = vec![owner.to_owned()];
    while let Some(current) = frontier.pop() {
        for class in classes.get(&current).into_iter().flatten() {
            for base in &class.bases {
                if !classes.contains_key(base) {
                    if base != "object" {
                        external.insert(base.clone());
                    }
                } else if base != owner && bases.insert(base.clone()) {
                    frontier.push(base.clone());
                }
            }
        }
    }
    (subclasses, bases, external)
}

/// Every `class Name extends Base` (JavaScript, TypeScript) or `class Name(Base, ..):` (Python)
/// of code-only text: each class's name and its bases' last segments.
fn class_headers(code: &str, python: bool) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    for at in words(code, "class") {
        let rest = &code[at + 5..];
        let name = leading_word(rest);
        if name.is_empty() {
            continue;
        }
        let after = rest.trim_start()[name.len()..].trim_start();
        let bases = if python {
            after.strip_prefix('(').map_or_else(Vec::new, |inner| {
                let inner = inner.split(')').next().unwrap_or_default();
                inner
                    .split(',')
                    .map(str::trim)
                    .filter(|base| !base.is_empty() && !base.contains('='))
                    .map(|base| last_segment(base).to_owned())
                    .collect()
            })
        } else {
            let header = after.split('{').next().unwrap_or_default();
            words(header, "extends")
                .next()
                .map(|extends| {
                    let base = header[extends + 7..].trim();
                    let base = base
                        .split(|c: char| c.is_whitespace() || c == '(')
                        .next()
                        .unwrap_or_default();
                    vec![last_segment(base).to_owned()]
                })
                .unwrap_or_default()
        };
        found.push((name.to_owned(), bases));
    }
    found
}

// ---------------------------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------------------------

/// Methods every type gets from a blanket implementation in `core`.
const BLANKET: &[&str] = &[
    "into",
    "try_into",
    "from",
    "try_from",
    "borrow",
    "borrow_mut",
    "type_id",
];

/// The methods a standard trait (or its derive) gives a type, beyond the blanket ones.
fn standard_trait(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "Clone" | "Copy" => &["clone", "clone_from", "to_owned", "clone_into"],
        "Debug" => &["fmt"],
        "Display" => &["fmt", "to_string"],
        "PartialEq" | "Eq" => &["eq", "ne"],
        "PartialOrd" => &["partial_cmp", "lt", "le", "gt", "ge", "eq", "ne"],
        "Ord" => &[
            "cmp",
            "max",
            "min",
            "clamp",
            "partial_cmp",
            "lt",
            "le",
            "gt",
            "ge",
            "eq",
            "ne",
        ],
        "Hash" => &["hash", "hash_slice"],
        "Default" => &["default"],
        "Drop" => &["drop"],
        "AsRef" => &["as_ref"],
        "AsMut" => &["as_mut"],
        "FromStr" => &["from_str"],
        "Error" => &[
            "source",
            "description",
            "cause",
            "provide",
            "fmt",
            "to_string",
        ],
        "Serialize" => &["serialize"],
        "Deserialize" => &["deserialize"],
        "Send" | "Sync" | "Unpin" | "Sized" | "From" | "Into" | "TryFrom" | "TryInto"
        | "Borrow" | "BorrowMut" => &[],
        _ => return None,
    })
}

/// One trait the repository declares: the methods it declares and its supertraits.
struct Trait {
    file: String,
    fns: BTreeMap<String, u32>,
    supertraits: Vec<String>,
}

/// A trait read from one file's text: its methods by line, and its supertraits.
type TraitItem = (BTreeMap<String, u32>, Vec<String>);

fn rust(state: &RepositoryState, renamed: &Renamed<'_>) -> Vec<Inherited> {
    let Some(source) = read_source(state.root(), renamed.declaring) else {
        return Vec::new();
    };
    let (shape, owner) =
        crate::operations::rename_paths::owner_of_method(&source, renamed.declared, renamed.old);
    let (crate::operations::rename_paths::Shape::Inherent { .. }, Some(owner)) = (shape, owner)
    else {
        return Vec::new();
    };
    let files = family_files(state, "rust", "trait")
        .into_iter()
        .chain(family_files(state, "rust", &owner))
        .map(|(path, _, code)| (path, code))
        .collect::<BTreeMap<_, _>>();
    let mut traits: BTreeMap<String, Vec<Trait>> = BTreeMap::new();
    let mut implemented = BTreeSet::new();
    for (path, code) in &files {
        for (name, declared) in trait_items(code) {
            traits.entry(name).or_default().push(Trait {
                file: path.clone(),
                fns: declared.0,
                supertraits: declared.1,
            });
        }
        implemented.extend(implemented_for(code, &owner));
        implemented.extend(derived_by(code, &owner));
    }
    // Supertraits come with their traits.
    let mut frontier = implemented.iter().cloned().collect::<Vec<_>>();
    while let Some(current) = frontier.pop() {
        for declared in traits.get(&current).into_iter().flatten() {
            for supertrait in &declared.supertraits {
                if implemented.insert(supertrait.clone()) {
                    frontier.push(supertrait.clone());
                }
            }
        }
    }
    let mut found = Vec::new();
    let mut taken = |trait_name: &str, file: String, line: u32| {
        found.push((
            "NAME_INHERITED",
            file,
            line,
            format!(
                "`{owner}` already answers to `.{}()` through `{trait_name}`; an inherent method \
                 of that name would take over every call that reached the trait's",
                renamed.new
            ),
        ));
    };
    if BLANKET.contains(&renamed.new) {
        taken(
            "a blanket implementation of core",
            renamed.declaring.to_owned(),
            0,
        );
    }
    for trait_name in &implemented {
        if let Some(declared) = traits.get(trait_name) {
            for item in declared {
                if let Some(line) = item.fns.get(renamed.new) {
                    taken(trait_name, item.file.clone(), *line);
                }
            }
            continue;
        }
        let known = standard_trait(trait_name);
        let hit = match known {
            Some(methods) => methods.contains(&renamed.new),
            None => outside_names(state, &files, renamed.new),
        };
        if hit {
            taken(trait_name, renamed.declaring.to_owned(), 0);
        }
    }
    found
}

/// Whether the standard library or a dependency declares a `fn` named `name`: then a trait from
/// outside the repository may carry it.
fn outside_names(state: &RepositoryState, files: &BTreeMap<String, String>, name: &str) -> bool {
    if standard::rust(name) {
        return true;
    }
    let paths = files.keys().cloned().collect::<Vec<_>>();
    !matches!(
        super::dependencies::declare(state.root(), &paths, name),
        super::dependencies::Declared::Read(false)
    )
}

/// The traits declared in code-only Rust text: their methods (by line) and supertraits.
fn trait_items(code: &str) -> Vec<(String, TraitItem)> {
    let mut found = Vec::new();
    for at in words(code, "trait") {
        let rest = &code[at + 5..];
        let name = leading_word(rest);
        if name.is_empty() {
            continue;
        }
        let Some(open) = code[at..].find(['{', ';']).map(|found| at + found) else {
            continue;
        };
        if code.as_bytes().get(open) != Some(&b'{') {
            continue;
        }
        let header = &code[at + 5..open];
        let supertraits = header
            .split_once(':')
            .map(|(_, bounds)| {
                bounds
                    .split("where")
                    .next()
                    .unwrap_or_default()
                    .split('+')
                    .map(last_segment)
                    .filter(|bound| !bound.is_empty() && !bound.starts_with('\''))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let end = block_end(code, open);
        let fns = words(&code[open..end], "fn")
            .filter_map(|offset| {
                let name = leading_word(&code[open + offset + 2..]);
                (!name.is_empty()).then(|| (name.to_owned(), line_of(code, open + offset)))
            })
            .collect();
        found.push((name.to_owned(), (fns, supertraits)));
    }
    found
}

/// The traits `impl Trait for Owner` (or a blanket `impl<T: ..> Trait for T`) implements for
/// the type named `owner`.
fn implemented_for(code: &str, owner: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for at in words(code, "impl") {
        let Some(open) = code[at..].find(['{', ';']).map(|found| at + found) else {
            continue;
        };
        let mut header = code[at + 4..open].trim_start();
        let mut generics = Vec::new();
        if header.starts_with('<') {
            let mut depth = 0_usize;
            let mut close = header.len();
            for (index, byte) in header.bytes().enumerate() {
                match byte {
                    b'<' => depth += 1,
                    b'>' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            close = index;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            generics = header[1..close]
                .split(',')
                .map(|parameter| leading_word(parameter).to_owned())
                .collect();
            header = header.get(close + 1..).unwrap_or_default();
        }
        let header = header.split(" where").next().unwrap_or_default();
        let Some(split) = words(header, "for").next() else {
            continue;
        };
        let trait_name = last_segment(header[..split].trim().trim_start_matches('!'));
        let self_type = last_segment(&header[split + 3..]);
        if self_type == owner || generics.iter().any(|parameter| parameter == self_type) {
            found.insert(trait_name.to_owned());
        }
    }
    found
}

/// The derives on the `struct`, `enum` or `union` named `owner`.
fn derived_by(code: &str, owner: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for at in words(code, owner) {
        let head = code[..at].trim_end();
        if !matches!(
            head.rsplit(|c: char| !identifier(c)).next(),
            Some("struct" | "enum" | "union")
        ) {
            continue;
        }
        // The attributes written above the item, up to the previous item or block.
        let item_start = head.rfind([';', '}', '{']).map_or(0, |index| index + 1);
        let attributes = &code[item_start..at];
        for derive in words(attributes, "derive") {
            let inner = attributes[derive + 6..].trim_start();
            let Some(inner) = inner.strip_prefix('(') else {
                continue;
            };
            let inner = inner.split(')').next().unwrap_or_default();
            found.extend(
                inner
                    .split(',')
                    .map(last_segment)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{class_headers, derived_by, implemented_for, last_segment, trait_items};

    #[test]
    fn class_headers_name_their_bases() {
        let js = "export class Child extends Base {\n}\nclass Plain {}\nclass View extends React.Component<P> {}\n";
        assert_eq!(
            class_headers(js, false),
            [
                ("Child".to_owned(), vec!["Base".to_owned()]),
                ("Plain".to_owned(), vec![]),
                ("View".to_owned(), vec!["Component".to_owned()]),
            ]
        );
        let py = "class Child(pkg.Base, Mixin, metaclass=Meta):\n    pass\nclass Root:\n    pass\n";
        assert_eq!(
            class_headers(py, true),
            [
                (
                    "Child".to_owned(),
                    vec!["Base".to_owned(), "Mixin".to_owned()]
                ),
                ("Root".to_owned(), vec![]),
            ]
        );
    }

    #[test]
    fn traits_impls_and_derives_are_read() {
        let code = "pub trait Gate: Base + 'static {\n    fn beta_go(&self) -> u8 {\n        2\n    }\n}\n\n#[derive(Debug, Clone)]\npub struct Risk(pub u8);\n\nimpl Gate for Risk {}\nimpl<T: Copy> Other for T {}\nimpl std::fmt::Display for &Risk {\n}\n";
        let traits = trait_items(code);
        assert_eq!(traits.len(), 1);
        assert_eq!(traits[0].0, "Gate");
        assert_eq!(traits[0].1.0.get("beta_go"), Some(&2));
        assert_eq!(traits[0].1.1, ["Base"]);
        assert_eq!(
            implemented_for(code, "Risk")
                .into_iter()
                .collect::<Vec<_>>(),
            ["Display", "Gate", "Other"]
        );
        assert_eq!(
            derived_by(code, "Risk").into_iter().collect::<Vec<_>>(),
            ["Clone", "Debug"]
        );
        assert_eq!(last_segment("crate::a::Base<T>"), "Base");
    }
}
