//! The bare uses of a binding a rename renames, read from one script file's scopes.
//!
//! A rename that renames a binding in a file — the symbol's own declaration, an import of it, a
//! Python star import that brings it in — has to rename every reference to that binding there,
//! or the file is left reading a name that no longer exists: `[1].map(dbl)` beside an import
//! renamed to `twice` throws at load. JavaScript, TypeScript and Python resolve a bare name
//! lexically, so an occurrence of the name in code is that binding unless a binding of the same
//! name in a scope around it captures it. Each bare occurrence (a member `x.name` is not one) is
//! read for what it is (see [`python`] and [`script`] for each language's forms):
//!
//! * a **read** — a call, an argument (`xs.map(fn)`, `map(fn, xs)`, `key=fn`), a value
//!   (`{ run: fn }`, `{"run": fn}`, `const g = fn`), an `export { fn }` entry, a decorator, a
//!   component's JSX tag — of whichever binding the scopes around it give;
//! * a **binding** of the name, visible over a scope this reading bounds: a parameter, a `let` /
//!   `const` / `var`, a nested `function` or `def`, a destructuring target, a Python assignment,
//!   `for` target or import;
//! * **inert** — an object key, a keyword argument, a class member's own name, an export alias,
//!   a label, a JSX attribute or intrinsic element: no reference to any binding;
//! * a **shorthand property** `{ fn }`, a read and the object's key at once;
//! * or **unknown**: a destructuring assignment's shorthand, a `nonlocal`, a `case` pattern, a
//!   binding whose scope cannot be bounded.
//!
//! A read the renamed binding's scope holds, and no other binding's scope inside it, is the
//! renamed binding: it is renamed, as a site this crate reads from the syntax (`EXTRACTED`). A
//! Python assignment in the binding's own scope gives the same variable a new value, so it is
//! renamed with the reads. A shorthand property of the binding becomes `fn: newName` when its
//! object is a module's public shape (`module.exports = {..}`, `export default {..}`, an exported
//! `const`): importers read the key, so the key keeps its name and only the value follows the
//! rename. Anywhere else the key may still be read by name — a lookup, a framework option, a
//! callee's destructuring — and nothing in the repository proves it is not, so writing `{ newName }`
//! is not proven safe and the use stays open. So does every unknown occurrence, every read a
//! binding of unknown scope may capture, and every read once the name is bound a second time in
//! the binding's own scope (which of the two a read sees then depends on the order they run in).
//! An open use leaves the file reading a name the plan removes, so the rename is refused rather
//! than planned one side only.

mod python;
mod script;
pub(super) mod text;

use super::rename_scripts::Import;
use std::collections::BTreeSet;
use text::Text;

/// Where a binding is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Visible {
    /// The whole file: a module-level binding.
    Module,
    /// A range and everything nested in it: a function, a block, a `lambda`.
    Range(usize, usize),
    /// A Python class body, bracket to end, less the functions, lambdas, comprehensions and
    /// classes inside it, which do not see the class's names.
    ClassBody(usize, usize),
    /// A Python comprehension's brackets, less its first iterable, which the scope around it
    /// evaluates.
    Comprehension(usize, usize),
}

impl Visible {
    /// The range this scope spans; the module spans everything.
    fn span(self) -> (usize, usize) {
        match self {
            Self::Module => (0, usize::MAX),
            Self::Range(start, end)
            | Self::ClassBody(start, end)
            | Self::Comprehension(start, end) => (start, end),
        }
    }

    /// Whether this scope lies inside `outer` without being it.
    fn nested_in(self, outer: Self) -> bool {
        let (start, end) = self.span();
        let (outer_start, outer_end) = outer.span();
        self != outer && outer_start <= start && end <= outer_end
    }
}

/// What one bare occurrence of the name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// No reference to any binding.
    Inert,
    /// A binding of the name visible over `visible`. `write` when, in that scope's own variable,
    /// it only stores a new value (a Python assignment or `for` target), so in the renamed
    /// binding's own scope it is the same variable.
    Binds { visible: Visible, write: bool },
    /// A read of whatever binding the scopes around it give.
    Read,
    /// A shorthand property `{ name }`, in a module's public shape or not.
    Shorthand { public: bool },
    /// A Python `global name`: the function's bindings of the name are the module's.
    Global,
    /// Nothing here says what it is; it may bind the name in the function around it.
    Unknown,
}

/// What a file's scopes say, for one language.
trait Scopes {
    /// What the bare occurrence `at..end` is.
    fn shape(&self, at: usize, end: usize) -> Shape;
    /// Whether `visible` holds `at`.
    fn covers(&self, visible: Visible, at: usize) -> bool;
    /// The innermost function around `at`, or the module: as far as a binding written at `at`
    /// can reach.
    fn function_at(&self, at: usize) -> Visible;
    /// The scope an import statement at `at` binds its names in.
    fn statement_scope(&self, at: usize) -> Visible;
}

/// Why a bare use of the renamed binding cannot be renamed with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Open {
    /// A shorthand property `{ name }` whose object is no public shape: renaming it either
    /// keeps a stale key or changes one something may read.
    Shorthand,
    /// Nothing proves which binding it is, or what it is.
    Unproven,
    /// The name is bound a second time in the renamed binding's own scope.
    Rebound,
}

impl Open {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Shorthand => "SHORTHAND_PROPERTY",
            Self::Unproven => "UNPROVEN_SCOPE",
            Self::Rebound => "REBOUND_IN_SCOPE",
        }
    }
}

/// One file in which a rename renames the binding of `name`.
pub(super) struct BoundFile<'a> {
    pub path: &'a str,
    pub source: &'a str,
    pub name: &'a str,
    /// Offsets the plan already places by another proof (the declaration, an import or
    /// re-export statement's names, an `__all__` entry): not read again here.
    pub placed: &'a BTreeSet<usize>,
    /// Where the renamed binding is written: its declaration's name, its import's name, or the
    /// start of the star import that brings it in. `None` when the file binds it in a way no
    /// scope can be read for (more than one star import that may bring it in).
    pub binder: Option<usize>,
}

/// How far the renamed binding reaches in its file.
enum Reach {
    /// A lexical binding visible over this scope.
    Lexical(Visible),
    /// No lexical binding at all — a class member, reached as `x.name` — so its file's bare
    /// occurrences are not its uses.
    Member,
    /// A lexical binding whose scope cannot be bounded.
    Unbounded,
}

/// What became of each bare occurrence of the name in one bound file.
#[derive(Debug, Default)]
pub(super) struct Uses {
    /// Reads of the renamed binding: renamed with it.
    pub reads: Vec<usize>,
    /// Shorthand properties of it in a public shape: written `name: newName`.
    pub expanded: Vec<usize>,
    /// Proven to be something else: another binding, a read of one, a key, a member's name.
    pub other: Vec<usize>,
    /// Uses of the renamed binding, or occurrences that may be, the plan cannot rename.
    pub open: Vec<(usize, Open)>,
}

fn is_python(path: &str) -> bool {
    super::rename_scripts::is_python(path)
}

/// Whether this module reads the scopes of a file at `path`: JavaScript, TypeScript or Python.
pub(super) fn readable(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" | "py"
            )
        })
}

/// Reads every bare occurrence of the name in a file whose binding of it the rename renames;
/// `None` when the declaration renamed there is a class member, not a lexical binding.
pub(super) fn uses(file: &BoundFile<'_>) -> Option<Uses> {
    let code = crate::lexical::code_only(file.path, file.source);
    let text = Text::new(&code);
    let facts = weavatrix_parse::extract_path(file.path, file.source).unwrap_or_default();
    let statements = super::rename_scripts::imports(file.path, file.source, &facts);
    let found = crate::lexical::occurrences(file.path, file.source, file.name)
        .into_iter()
        .filter(|occurrence| {
            occurrence.context.is_code()
                && !super::rename_checks::qualified(&code, occurrence.start)
                && !file.placed.contains(&occurrence.start)
        })
        .map(|occurrence| (occurrence.start, occurrence.end))
        .collect::<Vec<_>>();
    if is_python(file.path) {
        let scopes = python::Python::new(&text);
        read_file(&scopes, &text, &statements, file, &found)
    } else {
        // A JavaScript or TypeScript file.
        let scopes = script::Script::new(&text, file.path, file.source);
        read_file(&scopes, &text, &statements, file, &found)
    }
}

fn read_file(
    scopes: &impl Scopes,
    text: &Text<'_>,
    statements: &[Import],
    file: &BoundFile<'_>,
    found: &[(usize, usize)],
) -> Option<Uses> {
    let own = match own_scope(scopes, statements, file) {
        Reach::Lexical(own) => own,
        Reach::Member => return None,
        Reach::Unbounded => {
            // Where the renamed binding reaches cannot be bounded, so no use of it is proven.
            return Some(Uses {
                open: found.iter().map(|(at, _)| (*at, Open::Unproven)).collect(),
                ..Uses::default()
            });
        }
    };
    let shapes = found
        .iter()
        .map(|(at, end)| {
            let statement = statements
                .iter()
                .find(|statement| statement.start <= *at && *at < statement.end);
            let shape = match statement {
                Some(statement) => import_shape(scopes, text, statement, *at, *end, file.name),
                None => scopes.shape(*at, *end),
            };
            (*at, shape)
        })
        .collect::<Vec<_>>();
    Some(settle(scopes, &shapes, own))
}

/// How far the renamed binding reaches.
fn own_scope(scopes: &impl Scopes, statements: &[Import], file: &BoundFile<'_>) -> Reach {
    let Some(binder) = file.binder else {
        return Reach::Unbounded;
    };
    let visible = match statements
        .iter()
        .find(|statement| statement.start <= binder && binder < statement.end)
    {
        Some(statement) => scopes.statement_scope(statement.start),
        None => match scopes.shape(binder, binder + file.name.len()) {
            Shape::Binds { visible, .. } => visible,
            Shape::Inert => return Reach::Member,
            _ => return Reach::Unbounded,
        },
    };
    match visible {
        Visible::ClassBody(..) => Reach::Member,
        Visible::Comprehension(..) => Reach::Unbounded,
        _ => Reach::Lexical(visible),
    }
}

/// What an occurrence inside an import or re-export statement the plan does not place is: the
/// local name of one of its bindings, an entry of a local `export { .. }` list, or another
/// module's name.
fn import_shape(
    scopes: &impl Scopes,
    text: &Text<'_>,
    statement: &Import,
    at: usize,
    end: usize,
    name: &str,
) -> Shape {
    let aliased_from = text.word_before(at) == "as";
    let aliased = text.word_after(end) == "as";
    if statement.reexport {
        let from = text.code[statement.start..statement.end.min(text.code.len())]
            .split(|character: char| !text::word_character(character))
            .any(|word| word == "from");
        return if from || aliased_from {
            Shape::Inert
        } else {
            Shape::Read
        };
    }
    let local = aliased_from
        || (!aliased
            && text.word_before(at) != "from"
            && statement.bindings.iter().any(|(_, local)| local == name));
    if local {
        Shape::Binds {
            visible: scopes.statement_scope(statement.start),
            write: false,
        }
    } else {
        Shape::Inert
    }
}

/// Decides each occurrence against the renamed binding's scope `own` and every other binding.
fn settle(scopes: &impl Scopes, shapes: &[(usize, Shape)], own: Visible) -> Uses {
    let mut uses = Uses::default();
    let globals = shapes
        .iter()
        .filter(|(_, shape)| *shape == Shape::Global)
        .map(|(at, _)| scopes.function_at(*at))
        .collect::<BTreeSet<_>>();
    let mut rivals = Vec::new();
    let mut fogged = Vec::new();
    let mut rebound = false;
    let mut candidates = Vec::new();
    for &(at, shape) in shapes {
        match shape {
            Shape::Inert => uses.other.push(at),
            Shape::Binds { visible, write } => {
                let module = globals.contains(&visible);
                let visible = if module { Visible::Module } else { visible };
                if visible == own {
                    if write || module {
                        candidates.push((at, Shape::Read));
                    } else {
                        rebound = true;
                        uses.open.push((at, Open::Rebound));
                    }
                } else {
                    if visible.nested_in(own) {
                        rivals.push(visible);
                    }
                    uses.other.push(at);
                }
            }
            Shape::Global if own == Visible::Module => candidates.push((at, Shape::Read)),
            Shape::Global | Shape::Unknown => {
                fogged.push(scopes.function_at(at));
                if scopes.covers(own, at) {
                    uses.open.push((at, Open::Unproven));
                }
            }
            Shape::Read | Shape::Shorthand { .. } => candidates.push((at, shape)),
        }
    }
    for (at, shape) in candidates {
        if !scopes.covers(own, at) {
            // Another binding's read, outside the renamed one's reach: left to the net.
            continue;
        }
        if let Some(rival) = rivals.iter().find(|rival| scopes.covers(**rival, at)) {
            if matches!(rival, Visible::ClassBody(..)) {
                // A class body looks its names up as it runs: before the class binds the name,
                // a read there still sees the module's.
                uses.open.push((at, Open::Unproven));
            } else {
                uses.other.push(at);
            }
        } else if rebound {
            uses.open.push((at, Open::Rebound));
        } else if fogged.iter().any(|region| scopes.covers(*region, at)) {
            uses.open.push((at, Open::Unproven));
        } else {
            match shape {
                Shape::Shorthand { public: true } => uses.expanded.push(at),
                Shape::Shorthand { public: false } => uses.open.push((at, Open::Shorthand)),
                _ => uses.reads.push(at),
            }
        }
    }
    uses
}

#[cfg(test)]
mod tests;
