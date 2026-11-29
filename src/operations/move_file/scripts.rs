//! JavaScript and TypeScript: the moved file's own paths, and every other script's paths that
//! named it.

use super::ledger::{At, Ledger, excerpt};
use super::refs::{self, Hit, Naming, Resolver};
use super::sites::{self, Kind, Literal};
use super::{Moved, Site, follow, names_moved_file, needles};
use crate::specifier::resolve;

/// The moved file's own paths, rebased onto its new directory.
pub(super) fn own(ledger: &mut Ledger, source: &str, moved: &Moved<'_>) {
    let at = At {
        file: moved.from,
        source,
    };
    let sites = sites::scan(moved.from, source);
    for literal in &sites.literals {
        own_literal(ledger, at, literal, moved);
    }
    for computed in &sites.computed {
        ledger.note(
            at,
            Some((computed.start, computed.end)),
            computed.kind.as_str(),
            &excerpt(source, computed.start),
            "the path is computed and resolves against the moved file's directory, which \
             changes; it was not rewritten",
        );
    }
    for location in &sites.locations {
        ledger.note(
            at,
            Some((location.start, location.end)),
            "location",
            location.text,
            "this resolves against the moved file's own location, which the move changes; a \
             path built from it was not rebased",
        );
    }
    if let Some(offset) = sites.unlexed_from {
        ledger.note(
            at,
            Some((offset, offset)),
            "unlexed",
            "",
            "the moved file has too many unbalanced quotes to be read past this point; its \
             paths after it were not checked",
        );
    }
}

fn own_literal(ledger: &mut Ledger, at: At<'_>, literal: &Literal, moved: &Moved<'_>) {
    let (path, _) = refs::split_suffix(&literal.value);
    let range = (literal.start, literal.start + path.len());
    if literal.kind == Kind::Text {
        own_text(ledger, at, literal, range, moved);
        return;
    }
    if !literal.fixed {
        if literal.kind == Kind::Url || refs::is_dotted(refs::fixed_prefix(&literal.value)) {
            ledger.note(
                at,
                Some((literal.start, literal.start + literal.value.len())),
                literal.kind.as_str(),
                &literal.value,
                "a computed path in the moved file resolves from its new directory; it was not \
                 rewritten",
            );
        }
        return;
    }
    let Some(relative) = refs::relative(path, refs::bare_is_relative(literal.kind)) else {
        return;
    };
    let Some(resolved) = resolve(moved.from, &relative.path) else {
        ledger.note(
            at,
            Some(range),
            literal.kind.as_str(),
            path,
            "the path climbs out of the repository from the moved file's old directory; it was \
             not rewritten",
        );
        return;
    };
    let rules = Resolver::of_kind(literal.kind);
    match moved.names(moved.from, &relative.path, rules) {
        Naming::No => {
            let updated = refs::rebase(moved.to, &resolved, &relative.path, relative.bare);
            ledger.edit(at, range.0, range.1, updated);
        }
        naming => {
            let site = Site {
                at,
                range,
                kind: literal.kind.as_str(),
                path,
                bare: relative.bare,
                rules,
                reader: moved.to,
            };
            follow(ledger, &site, naming, moved);
        }
    }
}

/// A string in the moved file that is not in a path position, but names something that exists
/// from its old directory the way a module path would (`'./fixtures'`, `'./dep'` for
/// `dep.ts`). `'.'` and `'./'` name no file, so string operations on them are not paths.
fn own_text(
    ledger: &mut Ledger,
    at: At<'_>,
    literal: &Literal,
    range: (usize, usize),
    moved: &Moved<'_>,
) {
    let path = at.source.get(range.0..range.1).unwrap_or_default();
    if !literal.fixed || !refs::is_dotted(path) {
        return;
    }
    let exists = |candidate: &str| moved.root.join(candidate).exists();
    if refs::reaches(&exists, moved.from, path) {
        ledger.note(
            at,
            Some(range),
            literal.kind.as_str(),
            path,
            "a relative path string in the moved file names an existing path from its old \
             directory; if it is resolved against the file's location it needs rebasing, and \
             it was not rewritten",
        );
    }
}

/// Another script file's paths that named the moved file, retargeted.
pub(super) fn importer(ledger: &mut Ledger, at: At<'_>, moved: &Moved<'_>) {
    let sites = sites::scan(at.file, at.source);
    for literal in &sites.literals {
        importer_literal(ledger, at, literal, moved);
    }
    if let Some(offset) = sites.unlexed_from
        && let Some(rest) = at.source.get(offset..)
        && needles(moved.from)
            .iter()
            .any(|needle| rest.contains(needle.as_str()))
    {
        ledger.note(
            at,
            Some((offset, offset)),
            "unlexed",
            "",
            "the file has too many unbalanced quotes to be read past this point, and the rest of \
             it mentions the moved file's name; a path there was not checked",
        );
    }
}

fn importer_literal(ledger: &mut Ledger, at: At<'_>, literal: &Literal, moved: &Moved<'_>) {
    let (path, _) = refs::split_suffix(&literal.value);
    let range = (literal.start, literal.start + path.len());
    if !literal.fixed {
        computed(ledger, at, literal, moved);
        return;
    }
    let Some(relative) = refs::relative(path, refs::bare_is_relative(literal.kind)) else {
        if literal.kind == Kind::Text {
            bare_text(ledger, at, path, range, moved);
        } else if literal.kind.module() && names_moved_file(path, moved.from) {
            ledger.note(
                at,
                Some(range),
                literal.kind.as_str(),
                path,
                "this specifier is not a relative path, so it was not rewritten",
            );
        }
        return;
    };
    let rules = Resolver::of_kind(literal.kind);
    let naming = moved.names(at.file, &relative.path, rules);
    if literal.kind == Kind::Text {
        if !matches!(naming, Naming::No | Naming::Yes(Hit::Index)) {
            ledger.note(
                at,
                Some(range),
                literal.kind.as_str(),
                path,
                "a string literal names the moved file outside any import, require, mock or URL \
                 position; it was not rewritten",
            );
        }
        return;
    }
    let site = Site {
        at,
        range,
        kind: literal.kind.as_str(),
        path,
        bare: relative.bare,
        rules,
        reader: at.file,
    };
    follow(ledger, &site, naming, moved);
}

/// A computed path: in a path position, one whose fixed part leads into the moved file's
/// directory; in a string beside the moved file, one that ends in its name
/// (`__dirname + '/worker.js'`, `` `${dir}/worker.js` ``).
fn computed(ledger: &mut Ledger, at: At<'_>, literal: &Literal, moved: &Moved<'_>) {
    let whole = (literal.start, literal.start + literal.value.len());
    let reaches = if literal.kind == Kind::Text {
        let name = moved.from.rsplit('/').next().unwrap_or(moved.from);
        let tail = literal.value.rsplit('}').next().unwrap_or(&literal.value);
        let tail = tail
            .strip_prefix("./")
            .or_else(|| tail.strip_prefix(['/', '\\']))
            .unwrap_or(tail);
        refs::parent(at.file) == refs::parent(moved.from) && tail == name
    } else {
        refs::prefix_reaches(at.file, refs::fixed_prefix(&literal.value), moved.from)
    };
    if reaches {
        ledger.note(
            at,
            Some(whole),
            literal.kind.as_str(),
            &literal.value,
            "a computed path that may name the moved file; it was not rewritten",
        );
    }
}

/// A bare string that names the moved file from this file's directory: `'worker.js'` in
/// `path.join(__dirname, 'worker.js')` beside it, `'src/worker.js'` in a root script.
fn bare_text(
    ledger: &mut Ledger,
    at: At<'_>,
    path: &str,
    range: (usize, usize),
    moved: &Moved<'_>,
) {
    if path.is_empty() || path.starts_with(['/', '#', '?', '@', '~']) || refs::has_scheme(path) {
        return;
    }
    if resolve(at.file, &format!("./{path}")).as_deref() == Some(moved.from) {
        ledger.note(
            at,
            Some(range),
            "string",
            path,
            "a string names the moved file relative to this file's directory, as \
             path.join(__dirname, ...) would read it; it was not rewritten",
        );
    }
}
