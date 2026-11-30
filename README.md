# weavatrix-rust-refactor

[![CI](https://github.com/Weavatrix/weavatrix-rust-refactor/actions/workflows/ci.yml/badge.svg)](https://github.com/Weavatrix/weavatrix-rust-refactor/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/weavatrix-rust-refactor.svg)](https://crates.io/crates/weavatrix-rust-refactor)
[![docs.rs](https://docs.rs/weavatrix-rust-refactor/badge.svg)](https://docs.rs/weavatrix-rust-refactor)
[![MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

The protocol-independent refactor operation layer of the [Weavatrix ecosystem](https://weavatrix.com/ecosystem).

Evidence-backed refactor operations for Weavatrix: plan production, transactional
application, and rollback.

This crate is to [`weavatrix-rust`](https://github.com/Weavatrix/weavatrix-rust)
what a writer is to a reader. It consumes the read-only evidence graph, produces
`weavatrix.edit-plan.v1` envelopes, and applies them through
[`weavatrix-worktree`](https://github.com/Weavatrix/weavatrix-worktree)'s
crash-recoverable transaction. It owns no protocol: the MCP host
[`weavatrix-refactor`](https://github.com/Weavatrix/weavatrix-refactor)
composes this catalog with the read-only one.

```text
weavatrix-rust            reusable read-only evidence engine
        |
        +-- weavatrix             read-only MCP host
        |
        +-- weavatrix-rust-refactor   refactor operations  (this crate)
                    |
                    +-- weavatrix-refactor   refactor MCP host
```

Built on the existing refactor kernel rather than a reimplementation of it:
`weavatrix-worktree` for the transaction and its journal, `weavatrix-refactor-plan`
for evidence metadata and canonical fingerprints, `weavatrix-edit` for
Unicode-safe edit-plan validation and application.

## The contract is frozen, not re-derived

The tool names, their JSON schemas and the result states live in
[`contract/refactor-tools.v1.json`](contract/refactor-tools.v1.json). Contract
version 4 adds `extract_duplicate`, `extract_window`, and `share_method_body`, and keeps
the version 3 result states. That file
is compiled into the crate and is the **only** source of the tool catalog, so this
implementation cannot drift from the schemas agents already depend on.

An operation is conformant when it answers with a status from that file — never a
new one, never a renamed one. Tests enforce both directions: every contract tool
has an operation arm, and no operation exists outside the contract.

Changing a name, a schema or a status means changing the contract file, and that
is a contract-version decision rather than an implementation detail.

## Operations

All sixteen are native. Dispatch has no fallback arm, so a tool added to the
contract fails to compile rather than answering "not supported" at run time.

| Operation | Backend | What it proves |
| --- | --- | --- |
| `rename_symbol` | graph + lexical | The declaration, every site the graph proves calls or references it, and the import lines of files the graph proves import the declaring file |
| `rename_related_symbols` | the same, merged | One transaction for several renames, with collision and contested-site detection; chains and swaps apply simultaneously rather than in sequence |
| `change_signature` | graph + token-split lists | A parameter added or removed in any indexed language, including Kotlin read with the Java tokenizer. A typed language copies the previous parameter's type. With a default, existing calls stay. Without one, proven calls are edited when a call-site value is given. A call the graph missed is edited only when the name is declared once and its argument list can be read; otherwise it is listed. The result stays `PARTIAL` |
| `organize_imports` | strict statement readers + lexical occurrences | Named bindings with no code occurrence in their scope outside the import itself; interpolations, macro arguments and doc links are code. Rust is read by `syn`; every rewritten statement is read back. Traits, `as _`, `pub use`, paths in attribute strings, bare Python imports and submodules, `# noqa`, Go blank or dot imports, Kotlin operator conventions, JSX pragma factories, star imports, C++ `#include`, `using enum`, and namespace directives stay and are reported |
| `edit_symbol` | declaration range | A symbol-anchored replacement or insertion. An insertion before lands above the attached attributes, decorators and doc comments; one after lands past a trailing comment on the same line. A replacement covers modifiers, signature and body and keeps the attached trivia except the kind the content brings: leading comments in the content replace the old comments and keep the attributes and decorators, leading attributes or decorators replace the old ones and keep the comments, and each dropped attribute is listed in `removedAttributes` (`ATTRIBUTES_REMOVED`, `PARTIAL`); a `{ ... }` block alone replaces only the body; content that no longer declares the symbol is `BLOCKED`. The end is the matching brace, the indent block, or the signature line (also for a bodyless TypeScript signature); a signature-line end is `PARTIAL` and warns `DECLARATION_END_UNPROVEN`. Content follows the file's line endings. Rust is parsed after the edit and a result that does not parse is `BLOCKED`; other languages get only the lexical gate and stay `PARTIAL` with `SYNTAX_CHECK_LEXICAL_ONLY`. A changed signature, or any change to a type's body, whose name or dropped member names occur elsewhere is `PARTIAL` with `uncertainReferences`, a Rust doc test that names them included (`DOC_TEST`, its own doc comment too when the edit keeps it); so is a name the edit declares twice (`NAME_ALREADY_DECLARED`). Inserted content is indented to the declaration except inside multi-line string literals |
| `remove_duplicates` | exact declaration text + name net | A deletion plan for function and method declarations that match byte for byte, including the name, under the same attributes or decorators (`cfg` twins are not duplicates; a comment or doc above one copy does not matter). A later copy in the same block goes. A copy elsewhere goes only when no edge, binding (`main`, `#[test]`, decorators, Go `init` and `TestX`, pytest `test_*`), export or dynamic load keeps it and every occurrence of its name in any indexed file — macro arguments, callbacks, imports inside a function or a test module, strings — provably means a copy that stays; a module path proves nothing while an alias or another binding could give the module's name another meaning. Methods on other types stay. Whole lines go: attributes, docs, a trailing `,` and the blank-line gap with the body; a copy that shares a line with other code stays. The file is parsed after the deletion; each kept copy says why |
| `extract_duplicate` | exact declaration text | A used exact duplicate function. The earliest used, non-exported Rust copy that the others can reach stays; every other used copy becomes a `use` of it with the copy's own visibility, so calls inside macros, imports and path-qualified calls keep resolving. A copy in another crate (each `tests/*.rs` is one, and a `src/` file `src/main.rs` also declares is in two), under another `cfg`, bound by an attribute, or whose body names an item that differs in its module (an item-level `include!` may declare any name) stays; so does one whose body calls a method while its module brings other traits into scope, or that expands `module_path!`, `file!`, `line!`, an `include*!` macro, or a macro this crate cannot see. An unused copy stays with `remove_duplicates`. A method stays with `share_method_body` |
| `extract_window` | straight-line statements | A repeated Rust statement window of at least four lines that is not a whole declaration and stops before the tail expression. Every free name needs a written type, and a destructuring or `let .. else` shadow drops it. A value read after the window, inside a macro or a format string too, is returned. An outside binding read afterwards, borrowed before the window, or possibly holding a `Drop` is passed by `&` or `&mut`, or the window stays; so does a window that moves a field out of a binding read later, or creates a value with a possible `Drop` it does not return. Generic, `Self` and body-local names, other crates, unreachable modules, type names that differ per module, and method calls under different traits keep the window. The helper goes into the first copy's file every copy can reach, under the `cfg` of the function and its `impl`. Copies are shared per `cfg` |
| `share_method_body` | identical method bodies | A helper for the same body on different types. Both methods stay as wrappers. The helper takes the fields the body reads: a field of a known `Copy` type by value (by `&mut` when a `&mut self` method calls a method on it), any other field by `&`/`&mut` when the body only calls methods on it, and otherwise the family stays. A returned borrow with more than one input lifetime gets a declared `'a`. Field and return types must resolve to the same item through each module's aliases and imports, and must not name `Self`, a struct or impl lifetime, or a generic parameter. The methods must share their `cfg` conditions, module-level ones included, which the helper is placed under; a wrapper that could not reach the helper's module (a private `mod` it is outside of) or would leave a trait import unused is refused. Same-type methods stay with `remove_duplicates` |
| `bulk_replace` | lexical | Literal or regex matches over whole indexed files, so a pattern may span lines; `^` and `$` still anchor at every line. Comments and strings are included only with `include_trivia`. Code inside an interpolation (`${x}`, `f"{x}"`, a Rust format capture) is code; a Rust `{x}` counts as a capture only in the format string of a formatting macro or of `#[error]` / `#[display]`. Rust is lexed by `proc_macro2`, so `b"\""` ends where the compiler says; a stray JS/TS quote (`Don't` in JSX text) does not hide the code after it. The count covers every file. A listing cut at the batch cap, a match that runs from code into a string or comment, a `{x}` in a string handed to an unknown macro, a match in a Rust file that does not lex, an unreadable file, or a match in a file the graph does not index (dot-directories and Latin-1 text included) keeps the plan `PARTIAL` and is reported by name. When the replacement matches the pattern again, a batch ends at a file boundary, and one file over the batch cap is `BLOCKED`. `.git` and `.weavatrix` are never scanned, at any depth. A replacement that names an undefined capture group, `${}` included, is refused |
| `move_file` | specifier arithmetic | The filesystem rename and every relative path that names the file or that it wrote, in one transaction: `import`/`export from`, `import()`, `require()`, `require.resolve()`, `import.meta.resolve()`, `new URL(..., import.meta.url)`, `vi.mock`/`jest.requireActual<T>`-style module paths, JSDoc `import()` types and `/// <reference path>`, document links and stylesheet imports (Sass partials included), keeping `?query`/`#hash` suffixes, extensionless and NodeNext `.js`-for-`.ts` forms, and directory imports of a moved `index` file. A path names the file only when a resolver finds it before anything else on disk (`./Button` beside `Button.jsx` is not `Button.css`; `./lib` is `lib.js` before `lib/index.js`), and each rewrite is checked against the tree after the move. `COMPLETE` only when nothing else could name it: a path resolvers disagree on (`./core.js` with both `core.js` and `core.ts`), a non-relative specifier ending in its name, a computed path, a string literal outside an import position (a bare `path.join(__dirname, 'worker.js')` name included), `__dirname`/`import.meta.url` in the moved file, an importer that is not UTF-8 or too large to read, and the old path written as text anywhere (CI workflows, package scripts, `$PSScriptRoot`/`$(dirname "$0")`-relative paths, UTF-16 scripts, Dockerfiles, docs; reported, never rewritten) keep the plan partial. The destination is validated first (exists: `CONFLICT`; outside the repository or a name Windows refuses: `INVALID_ARGS`; a directory: the file keeps its name inside it; `\` separators normalized; `from` and existing directories of `to` take their case on disk; case-only rename: `NOT_SUPPORTED` with two staging steps). Rust, Python, Go, JVM, .NET and C-family sources are `NOT_SUPPORTED`: their module systems need declaration changes. A missing parent directory is created at apply and removed on rollback when it is empty |
| `move_symbol` | graph | An edit plan that moves a top-level Rust item (with its docs, attributes and a type's `impl` blocks) between modules of one crate, or an ES-module declaration between JS/TS files: it creates a missing destination (and its `mod` line), imports what the moved code uses, retargets importers, makes the item `pub(crate)`/exported when its old place still needs it, and keeps the old Rust path resolving with a re-export (also for callers reached through glob chains). Moved code that needs what only its old module can see (a private sibling, field or method, a `crate::` path to a private item, a static an item macro declares), a name clash (including a glob that supplies the name and would turn ambiguous or be shadowed), a move between `src/lib.rs` and `src/main.rs`, or an unprovable module path is `BLOCKED`/`CONFLICT`; TypeScript into JavaScript and other languages are `NOT_SUPPORTED`. The status stays `EVALUATED`, with `completeness` `PARTIAL` and `uncertainReferences` whenever the repository-wide name scan finds a reference the plan does not account for. Rust module cycles are informational |
| `delete_readiness` | graph | Whether anything still depends on the symbol. A private symbol with no incoming use can be `safe: true`. The verdict stays `REVIEW_REQUIRED` and nothing is written |
| `delete_closure` | graph + name net | A deletion plan for a symbol or endpoint and the callees only it uses. `exclusive` keeps a shared handler and every other route; `connected` also takes direct referrers. Each declaration is cut over its proven extent (attributes, decorators, docs, Rust qualifiers and the separating `;`/`,` included); one whose end is not proven, or whose extent runs into another declaration, is kept or refused. A name the graph cannot explain elsewhere keeps a callee and makes the selection `UNPROVEN`; a default import or a still-used alias, a trait impl method, dunder or constructor, and a plan that would not parse are `BLOCKED` |
| `apply_edit_plan` | `weavatrix-worktree` | Preview, single-use token, atomic write with retained contents. Preview and `APPLIED` repeat the plan's `completeness`, its `uncertainReferences` (capped, with `uncertainReferenceCount`, the planner's full count) and its `warnings`, also when the plan is applied with a token its planner issued; a plan that claims `COMPLETE` while listing uncertain references reads `PARTIAL`. Every written file reports its `syntaxGate`: `PARSED` (Rust by `syn`, JSON by a JSON parser, `.jsonc`, `tsconfig*.json` and other comment-reading configs by a JSON-with-comments parser), `LEXICAL` (literals and brackets, JS/TS strings and operators left without an operand, Python indentation, tabs, block headers and trailing operators; such files are named in a warning) or `NONE`. A file that passed its check before the plan and fails it after blocks the plan; a created JSON file must parse. When a plan's result would mix line endings, its edits' line breaks are written in the file's dominant one, judged with the characters around each edit, and listed in `lineEndings`; an edit that changes only line endings is kept, and a result that still mixes them is named in a warning. A rename or create into a directory that does not exist yet still has its source hashes, existence, the worktree's source rules (read-only, hard-linked) and destination chain checked at preview, which lists `createsDirectories`. A refusal names the entry or file, the edit index and the cause; a rename, delete or create entry missing a field refuses the whole plan as `INVALID_PLAN` |
| `rollback_last_apply` | `weavatrix-worktree` | The newest retained apply, restored. An empty directory created for a rename is removed. A later edit of the same path invalidates the older receipt |

`rename_symbol` and `rename_related_symbols` own their complete two-phase workflow: preview
returns a plan-bound confirmation token, and repeating the same operation with identical rename
arguments, `mode="apply"`, and that token applies the recomputed plan. The agent never has to
echo the edit plan into `apply_edit_plan`; that generic tool remains available for plans produced
by the other operations or by an external planner.

### What "PARTIAL" means here

A rename never claims `COMPLETE`. Every call site comes from a graph edge, so these
operations prove the sites they edit — they cannot prove the *absence* of other
references. A same-named occurrence the graph does not vouch for is reported as an
`UNPROVEN_OCCURRENCE` rather than edited, which is the whole difference between
renaming a symbol and find-replacing a string.

`NOT_SUPPORTED` is no longer the answer for a whole tool. `delete_closure` will
not delete a repository (`BLOCKED`). A file nothing else uses is a filesystem
delete; exclusive mode returns `BLOCKED` when another file still imports it.
A module or package with no source span, and any other symbol with no source
span, is `NOT_A_SYMBOL`. A handler named on the following line of an unclosed
`(` is part of that route, including a uniquely named handler in another file.
A closer line may end with a `//` or `/* */` comment. A route label is renamed
as a path literal. A missing span on a rename is `NOT_A_SYMBOL`.

`organize_imports` removes a binding only when its name has no code occurrence in
its scope outside the import: a use inside `${x}`, an f-string, a Rust format
capture, a macro argument or an intra-doc link keeps it, and a Rust `use` inside
`mod tests` or a function body is judged inside those braces. A path through
`self::`, `super::` or `crate::` in another `use` counts as a use. `use std::io::Write`
stays: a CamelCase Rust import can be a trait used through its methods. `as _`,
`pub use`, a private import a child module can reach through `super::` (child
modules are looked for where rustc looks, crate roots under `tests/`, `examples/`,
`benches/` and `bin/` included), a Rust path spelled in an attribute string
(`#[serde(with = "hex")]`), a bare Python `import`, a Python submodule imported
from its package, an import a `# noqa` keeps, a Python name in a string or used by
a module that imports this one, a Go blank or dot import or a package whose name
its path does not give, a Kotlin operator convention (`getValue` behind `by`), a
JSX pragma factory, a C++ `using enum` or operator, a star import, a C++
`#include`, and a namespace directive stay for the same reason and are listed
under `held`, each with its reason. A held binding is left exactly as it was, so it
is not one of the plan's `uncertainReferences`: a Rust plan `syn` proves is
`COMPLETE` in the answer, its preview and its apply alike. Each file is lexed once
however many names it imports. Each reader is strict: a statement it does not
fully understand is skipped with a reason, every rewritten
statement is read back, and the rewritten file must read back with the same
imports and pass the syntax gate (`syn` for Rust); one rewrite that fails is
dropped without blocking the others. Every scan runs on a step bound. A file
whose extension has no recognised import syntax answers `NO_UNUSED_IMPORTS`; a
Rust file `syn` cannot parse answers `BLOCKED`.

## Safety boundary

Producing a plan is a read. Applying one requires all three gates: the host
exposes the edit capability, `WEAVATRIX_ALLOW_SOURCE_EDITS=1` is set, and the call
presents a single-use token bound to that exact plan and repository. Source
bytes go through weavatrix-worktree. Two control files under `.weavatrix`
record apply order and the cross-process lock. Readers of that repository share
the lock. A writer returns `REPO_BUSY` to other processes on the same repository.
Any other repository runs at the same time. An apply that finds the repository
busy keeps its confirm token. An empty directory created for a rename is removed
on rollback.

## License

MIT.
