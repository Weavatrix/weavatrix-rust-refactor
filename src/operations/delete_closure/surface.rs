//! What a JavaScript or TypeScript deletion takes from its module's surface beyond its name.
//!
//! The name net looks for the deleted name, and two uses never spell it:
//!
//! * a default export is imported under any name — `import twice from './a.mjs'`,
//!   `export { default as twice } from`, `m.default` behind `import * as m`, or `import()` —
//!   so deleting `export default function double` breaks every one of them;
//! * an import or re-export may rename it — `export { double as twice } from './a.mjs'` —
//!   and the plan removes that statement with the deletion, which explains the only `double`
//!   while `twice` is still imported from the barrel.
//!
//! Both are found over the import facts of every indexed module file, parsed once per call.

use crate::specifier::{is_relative, resolve};
use std::path::Path;
use weavatrix_parse::Import;
use weavatrix_rust::{NodeKind, RepositoryState};

/// Extensions whose files import JavaScript modules.
const MODULE_EXTENSIONS: [&str; 10] = [
    "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "vue", "svelte",
];

/// Whether `path` is a file that imports and exports JavaScript modules.
pub(super) fn is_module_file(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            MODULE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

struct Module {
    file: String,
    source: String,
    imports: Vec<Import>,
}

/// Every module file's imports, parsed on first use.
#[derive(Default)]
pub(super) struct Modules {
    parsed: Option<Vec<Module>>,
}

impl Modules {
    fn all(&mut self, state: &RepositoryState) -> &[Module] {
        self.parsed.get_or_insert_with(|| parse_all(state))
    }
}

fn parse_all(state: &RepositoryState) -> Vec<Module> {
    let mut files = state
        .graph()
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::File && is_module_file(&node.label))
        .map(|node| node.label.replace('\\', "/"))
        .collect::<Vec<_>>();
    files.sort();
    files.dedup();
    files
        .into_iter()
        .filter_map(|file| {
            let source = crate::evidence::read_source(state.root(), &file)?;
            let imports = weavatrix_parse::extract_path(&file, &source)?.imports;
            Some(Module {
                file,
                source,
                imports,
            })
        })
        .collect()
}

/// A use the module surface carries: where it is, and what it reaches.
pub(super) struct Use {
    pub(super) file: String,
    pub(super) line: u32,
    pub(super) reason: String,
}

/// An import or re-export of a deleted symbol under another local name.
pub(super) struct Alias {
    pub(super) local: String,
    pub(super) file: String,
    pub(super) line: u32,
}

/// The imports elsewhere that reach `declaring`'s default export.
pub(super) fn default_imports(
    modules: &mut Modules,
    state: &RepositoryState,
    declaring: &str,
) -> Vec<Use> {
    let mut found = Vec::new();
    for module in modules.all(state) {
        if module.file == declaring {
            continue;
        }
        for import in &module.imports {
            if !points_to(&module.file, &import.specifier, declaring) {
                continue;
            }
            if let Some(reason) = default_reach(module, import) {
                found.push(Use {
                    file: module.file.clone(),
                    line: import.span.line,
                    reason,
                });
            }
        }
    }
    found
}

/// The imports elsewhere that bind `name` from `declaring` under another name.
pub(super) fn aliases(
    modules: &mut Modules,
    state: &RepositoryState,
    declaring: &str,
    name: &str,
) -> Vec<Alias> {
    let mut found = Vec::new();
    for module in modules.all(state) {
        if module.file == declaring {
            continue;
        }
        for import in &module.imports {
            if !points_to(&module.file, &import.specifier, declaring) {
                continue;
            }
            for binding in &import.bindings {
                if binding.imported == name && binding.local != name {
                    found.push(Alias {
                        local: binding.local.clone(),
                        file: module.file.clone(),
                        line: import.span.line,
                    });
                }
            }
        }
    }
    found
}

fn default_reach(module: &Module, import: &Import) -> Option<String> {
    let file = module.file.as_str();
    if let Some(binding) = import
        .bindings
        .iter()
        .find(|binding| binding.imported == "default")
    {
        let verb = if import.reexport {
            "re-exports"
        } else {
            "imports"
        };
        return Some(format!(
            "{file} {verb} the default export as `{}`",
            binding.local
        ));
    }
    if let Some(binding) = import
        .bindings
        .iter()
        .find(|binding| binding.imported == "*")
    {
        return namespace_reaches_default(module, import, &binding.local).then(|| {
            format!(
                "{file} can reach the default export through the namespace `{}`",
                binding.local
            )
        });
    }
    if import.bindings.is_empty() && !import.names.is_empty() {
        return Some(format!(
            "{file} imports `{}` from the module and the binding's source name is unknown",
            import.names.join("`, `")
        ));
    }
    let statement = module
        .source
        .get(import.span.start..import.span.end)
        .unwrap_or_default();
    let dynamic = import.bindings.is_empty()
        && !import.reexport
        && statement
            .trim_start()
            .strip_prefix("import")
            .is_some_and(|rest| rest.trim_start().starts_with('('));
    dynamic.then(|| format!("{file} imports the module dynamically"))
}

/// Whether a namespace binding is used other than as `ns.named`: `ns.default`, `ns[key]`, or
/// the namespace passed on as a value all reach the default export.
fn namespace_reaches_default(module: &Module, import: &Import, local: &str) -> bool {
    let code = crate::lexical::code_only(&module.file, &module.source);
    let identifier =
        |character: char| character.is_alphanumeric() || character == '_' || character == '$';
    let mut from = 0_usize;
    while let Some(found) = code.get(from..).and_then(|rest| rest.find(local)) {
        let start = from + found;
        let end = start + local.len();
        from = start + 1;
        let before = code[..start].chars().next_back();
        if before.is_some_and(|character| identifier(character) || character == '.')
            || code[end..].chars().next().is_some_and(identifier)
            || (import.span.start <= start && start < import.span.end)
        {
            continue;
        }
        let after = code[end..].trim_start();
        if let Some(member) = after.strip_prefix("?.").or_else(|| after.strip_prefix('.')) {
            let word = member
                .trim_start()
                .chars()
                .take_while(|character| identifier(*character))
                .collect::<String>();
            if !word.is_empty() && word != "default" {
                continue;
            }
            return true;
        }
        // The binding site of `const ns = require('./a')`.
        if after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>") {
            continue;
        }
        return true;
    }
    false
}

/// Whether `specifier`, written in `importer`, may name `target`. A relative specifier is
/// resolved, with or without its extension and through a directory's `index`. A path alias or
/// package self-reference cannot be resolved here; one whose last segment names the file may
/// reach it, so it counts.
fn points_to(importer: &str, specifier: &str, target: &str) -> bool {
    let target_stem = without_extension(target);
    if is_relative(specifier) {
        let Some(resolved) = resolve(importer, specifier) else {
            return false;
        };
        let resolved_stem = without_extension(&resolved);
        return resolved == target
            || resolved_stem == target_stem
            || resolved == target_stem
            || target_stem
                .strip_suffix("/index")
                .is_some_and(|directory| directory == resolved || directory == resolved_stem);
    }
    let last = without_extension(specifier.rsplit('/').next().unwrap_or(specifier));
    let mut segments = target_stem.rsplit('/');
    let file = segments.next().unwrap_or(target_stem);
    let named = if file == "index" {
        segments.next()
    } else {
        Some(file)
    };
    named.is_some_and(|named| named == last)
}

fn without_extension(path: &str) -> &str {
    let name_start = path.rfind('/').map_or(0, |index| index + 1);
    match path[name_start..].rfind('.') {
        Some(dot) if dot > 0 => &path[..name_start + dot],
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::{points_to, without_extension};

    #[test]
    fn a_specifier_names_its_file_with_or_without_extension_and_through_an_index() {
        assert!(points_to("src/b.mjs", "./a.mjs", "src/a.mjs"));
        assert!(points_to("src/b.ts", "./a", "src/a.ts"));
        assert!(points_to("src/b.ts", "./a.js", "src/a.ts"));
        assert!(points_to("src/b.ts", "./lib", "src/lib/index.ts"));
        assert!(points_to("src/b.ts", "@/lib/a", "src/lib/a.ts"));
        assert!(!points_to("src/b.ts", "./c", "src/a.ts"));
        assert!(!points_to("src/b.ts", "react", "src/a.ts"));
        assert_eq!(without_extension("src/.env"), "src/.env");
    }
}
