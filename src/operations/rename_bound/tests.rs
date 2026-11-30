//! What each bare occurrence of a name is, in files whose binding of it a rename renames.
//!
//! Each case lists one letter per code occurrence of the name, in source order: `B` the binding
//! itself (placed by another proof), `R` a read renamed with it, `E` a shorthand property
//! written `name: new`, `O` something else, `S` an open shorthand property, `U` an open use
//! nothing proves, `X` an open use once the name is bound again, `-` a read beyond the binding.

use super::{BoundFile, Open, uses};
use std::collections::BTreeSet;

/// The letters for `source`, whose occurrence number `binder` is the renamed binding.
fn letters(path: &str, source: &str, name: &str, binder: usize) -> String {
    let found = crate::lexical::occurrences(path, source, name)
        .into_iter()
        .filter(|occurrence| occurrence.context.is_code())
        .map(|occurrence| occurrence.start)
        .collect::<Vec<_>>();
    let at = found.get(binder).copied();
    let placed = at.into_iter().collect::<BTreeSet<_>>();
    let file = BoundFile {
        path,
        source,
        name,
        placed: &placed,
        binder: at,
    };
    let Some(read) = uses(&file) else {
        return "member".to_owned();
    };
    let code = crate::lexical::code_only(path, source);
    found
        .iter()
        .filter(|start| !super::super::rename_checks::qualified(&code, **start))
        .map(|start| {
            if placed.contains(start) {
                'B'
            } else if read.reads.contains(start) {
                'R'
            } else if read.expanded.contains(start) {
                'E'
            } else if read.other.contains(start) {
                'O'
            } else if let Some((_, kind)) = read.open.iter().find(|(at, _)| at == start) {
                match kind {
                    Open::Shorthand => 'S',
                    Open::Unproven => 'U',
                    Open::Rebound => 'X',
                }
            } else {
                '-'
            }
        })
        .collect()
}

#[test]
fn javascript_value_uses_of_a_declaration_are_reads() {
    let source = "export function dbl(v) {\n    return v * 2\n}\n\nexport function all(xs) {\n    return xs.map(dbl)\n}\n\nexport const HANDLERS = { run: dbl }\nconst g = dbl\nexport { dbl as twiceAlias }\nconsole.log(`${dbl(1)}`, typeof dbl, [dbl], ...[dbl])\n";
    assert_eq!(letters("core.mjs", source, "dbl", 0), "BRRRRRRRR");
}

#[test]
fn python_value_uses_of_a_declaration_are_reads() {
    let source = "def dbl(v):\n    return v * 2\n\n\ndef all_(xs):\n    return list(map(dbl, xs))\n\n\nHANDLERS = {\"run\": dbl}\nSORTED = sorted([3, 1], key=dbl)\nprint(f\"{dbl(2)}\", [dbl for _ in range(1)])\n";
    assert_eq!(letters("pkg/core.py", source, "dbl", 0), "BRRRRR");
}

#[test]
fn an_import_binds_the_name_for_the_whole_module() {
    let js = "import { dbl, all } from './core.mjs'\nconsole.log('USE', [1].map(dbl), all([2]))\n";
    assert_eq!(letters("use.mjs", js, "dbl", 0), "BR");
    let python =
        "from pkg.core import dbl, all_\n\nprint(\"USE\", list(map(dbl, [1])), all_([2]))\n";
    assert_eq!(letters("pkg/use.py", python, "dbl", 0), "BR");
}

#[test]
fn javascript_parameters_and_locals_shadow_the_binding_where_they_are_visible() {
    let source = "import { dbl } from './core.mjs'\n\nexport function apply(dbl, xs) {\n    return xs.map(dbl)\n}\n\nexport const run = (xs) => {\n    const dbl = (x) => x\n    return xs.map(dbl)\n}\n\nexport const each = xs => xs.map((dbl) => dbl + 1)\nexport const top = [2].map(dbl)\nfunction inner() {\n    if (true) {\n        let dbl = 3\n        dbl += 1\n    }\n    return dbl(4)\n}\ntry { dbl(1) } catch (dbl) { console.log(dbl) }\n";
    assert_eq!(letters("use.mjs", source, "dbl", 0), "BOOOOOOROORROO");
}

#[test]
fn python_locals_shadow_the_binding_in_their_function_only() {
    let source = "from rcpkg.core import loc\n\n\ndef top():\n    return loc(1)\n\n\ndef local():\n    from rcpkg.other import loc\n\n    return loc(1)\n\n\ndef param(loc=loc):\n    return loc\n\n\nclass Box:\n    loc = staticmethod(loc)\n\n    def go(self):\n        return loc(2)\n\n\nVALUES = [loc for loc in range(3)] + [loc(5)]\n";
    assert_eq!(letters("v4_local.py", source, "loc", 0), "BROOOROOUROOR");
}

#[test]
fn a_python_reassignment_in_the_binding_s_own_scope_is_the_same_variable() {
    let source = "def dbl(v):\n    return v * 2\n\n\ndbl = cache(dbl)\n\n\ndef reset():\n    global dbl\n    dbl = None\n";
    assert_eq!(letters("pkg/core.py", source, "dbl", 0), "BRRRR");
}

#[test]
fn keys_members_labels_and_jsx_attributes_bind_nothing() {
    let source = "import { dbl } from './core.js'\n\nconst o = { dbl: 1, dbl() { return 1 } }\nclass A {\n    dbl = 2\n    static dbl() {}\n    get dbl() { return dbl }\n}\nexport const view = <Widget dbl={dbl} />\nexport const tag = <dbl />\n";
    assert_eq!(letters("view.jsx", source, "dbl", 0), "BOOOOORORO");
}

#[test]
fn a_label_and_the_break_or_continue_naming_it_are_not_reads() {
    let source = "import { dbl } from './core.mjs'\nfunction f(xs) {\n    dbl: for (const x of xs) {\n        for (;;) { continue dbl }\n    }\n    foo()\n    dbl: while (1) { break dbl }\n    return [1].map(dbl)\n}\n";
    assert_eq!(letters("use.mjs", source, "dbl", 0), "BOOOOR");
}

#[test]
fn a_shorthand_property_keeps_its_key_only_in_a_public_shape() {
    let cjs = "function cjsCompute(x) {\n  return x + 1\n}\n\nmodule.exports = { cjsCompute }\n";
    assert_eq!(letters("src/core.cjs", cjs, "cjsCompute", 0), "BE");
    let esm = "function esmCompute(x) {\n  return x + 1\n}\n\nexport default { esmCompute }\nexport const table = { esmCompute }\nconst local = { esmCompute }\n";
    assert_eq!(letters("src/core.mjs", esm, "esmCompute", 0), "BEES");
}

#[test]
fn destructuring_targets_are_bindings_and_assignment_shorthands_are_unknown() {
    let source = "import { dbl } from './core.mjs'\n\nfunction a(o) {\n    const { dbl } = o\n    return dbl(1)\n}\n\nfunction b(o) {\n    const { x: dbl, y = dbl } = o\n    return dbl\n}\n\nfunction c(o) {\n    ({ dbl } = o)\n    return dbl\n}\n\nexport const d = ({ dbl }) => dbl\n";
    assert_eq!(letters("use.mjs", source, "dbl", 0), "BOOOOOUUOO");
}

#[test]
fn a_second_module_level_binding_leaves_every_read_open() {
    let source = "import { dbl } from './core.mjs'\nimport { dbl as other } from './other.mjs'\nvar dbl = 1\nconsole.log(dbl)\n";
    let found = letters("use.mjs", source, "dbl", 0);
    assert!(found.contains('X') || found.contains('U'), "{found}");
    assert!(!found.contains('R'), "{found}");
}

#[test]
fn typescript_annotations_generics_and_parameter_properties() {
    let source = "import { Widget } from './widget'\n\nexport class Holder {\n    constructor(private widget: Widget, items: Array<Widget>) {}\n    make(): Widget {\n        return new Widget()\n    }\n}\nexport const map: Map<string, Widget> = new Map()\nexport function pick<T>(x: T): Widget | T {\n    return x instanceof Widget ? x : new Widget()\n}\n";
    assert_eq!(letters("holder.ts", source, "Widget", 0), "BRRRRRRRR");
}

#[test]
fn crlf_and_nested_python_scopes() {
    let source = "from pkg.core import pick\r\n\r\nclass Box:\r\n    def pick(self):\r\n        return pick(1)\r\n\r\n    handler = pick\r\n\r\n\r\ndef outer():\r\n    def pick(x):\r\n        return x\r\n\r\n    return pick(2)\r\n\r\n\r\nTOP = pick(3)\r\n";
    assert_eq!(letters("pkg/use.py", source, "pick", 0), "BORUOOR");
}

#[test]
fn a_class_member_declaration_is_no_lexical_binding() {
    let source = "class Box:\n    limit = 5\n\n    def go(self):\n        return self.limit\n";
    assert_eq!(letters("pkg/box.py", source, "limit", 0), "member");
    let js = "export class Box {\n    static limit = 5\n}\nconst limit = 3\n";
    assert_eq!(letters("box.mjs", js, "limit", 0), "member");
}
