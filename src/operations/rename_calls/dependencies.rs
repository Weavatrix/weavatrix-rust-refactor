//! The function names a Rust repository's dependencies declare.
//!
//! A `.name(..)` call on a value of a dependency's type is that dependency's method, so a user
//! method is attributed its calls by name only when no dependency declares a `fn` of that name.
//! The dependencies are the packages of every `Cargo.lock` beside a manifest of the repository,
//! read from where Cargo keeps their sources: `vendor/`, the registry cache and the git
//! checkouts under `CARGO_HOME`, or a `path` dependency's directory outside the repository. Every
//! `fn` name in those sources counts — a private helper too, which only makes the check stricter.
//!
//! A direct dependency whose source cannot be found leaves its names unknown, so nothing is
//! attributed by name. A transitive one is not held against the rename: its types reach user code
//! only through a direct dependency's API, which is read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The `fn` names of every source directory already read, shared by every rename of the process.
static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, Arc<BTreeSet<String>>>>> = OnceLock::new();

/// What the dependencies of a repository declare.
pub(in crate::operations) enum Declared {
    /// Every dependency was read; `true` when one of them declares the name.
    Read(bool),
    /// A direct dependency's source could not be found.
    Unreadable,
}

/// One package of a lockfile.
struct Package {
    name: String,
    version: String,
    source: Option<String>,
}

/// Whether the dependencies of the Rust crates holding `rust_files` declare a `fn name`.
pub(in crate::operations) fn declare(root: &Path, rust_files: &[String], name: &str) -> Declared {
    let manifests = manifest_directories(root, rust_files);
    let home = cargo_home();
    let mut direct = BTreeSet::new();
    let mut paths = BTreeSet::new();
    let mut packages = Vec::new();
    for directory in &manifests {
        if let Ok(manifest) = std::fs::read_to_string(directory.join("Cargo.toml")) {
            let found = manifest_dependencies(&manifest);
            direct.extend(found.names);
            for (name, path) in found.paths {
                direct.remove(&name);
                paths.insert(directory.join(path));
            }
        }
        if let Ok(lock) = std::fs::read_to_string(directory.join("Cargo.lock")) {
            packages.extend(lock_packages(&lock));
        }
    }
    let mut directories = Vec::new();
    let canonical_root = root.canonicalize().ok();
    for path in paths {
        let Ok(canonical) = path.canonicalize() else {
            // A path dependency that is not there: whatever it declares is unknown.
            return Declared::Unreadable;
        };
        if !canonical_root
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root))
        {
            directories.push(path);
        }
    }
    let locked = packages
        .iter()
        .map(|package| package.name.clone())
        .collect::<BTreeSet<_>>();
    for package in &packages {
        let Some(source) = package.source.as_deref() else {
            // A workspace member or a path dependency: read from the repository or its `path`.
            continue;
        };
        match locate(root, home.as_deref(), package, source) {
            Some(directory) => directories.push(directory),
            None if direct.contains(&package.name) => {
                return Declared::Unreadable;
            }
            None => {}
        }
    }
    // A dependency the manifest names but no lockfile pins: any version of it Cargo has cached.
    for dependency in direct.iter().filter(|name| !locked.contains(*name)) {
        let cached = registry_versions(home.as_deref(), dependency);
        if cached.is_empty() {
            return Declared::Unreadable;
        }
        directories.extend(cached);
    }
    read_all(&directories);
    Declared::Read(
        directories
            .iter()
            .any(|directory| names_in(directory).contains(name)),
    )
}

/// Every directory between a Rust file and the repository root that holds a `Cargo.toml`.
fn manifest_directories(root: &Path, rust_files: &[String]) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for file in rust_files {
        let mut directory = Path::new(file).parent();
        while let Some(current) = directory {
            if !seen.insert(current.to_path_buf()) {
                break;
            }
            let full = root.join(current);
            if full.join("Cargo.toml").is_file() {
                found.insert(full);
            }
            directory = current.parent();
        }
    }
    if root.join("Cargo.toml").is_file() {
        found.insert(root.to_path_buf());
    }
    found
}

fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|home| PathBuf::from(home).join(".cargo"))
        })
}

/// What a manifest declares: dependency names, and the name and `path` of each path dependency.
#[derive(Default)]
struct ManifestDependencies {
    names: BTreeSet<String>,
    paths: Vec<(String, String)>,
}

/// The dependency tables of a manifest, read line by line: `[dependencies]`,
/// `[dev-dependencies]`, `[build-dependencies]`, their `[target.'..'.*]` forms and
/// `[dependencies.name]` headers. A `package = ".."` rename names the package.
fn manifest_dependencies(manifest: &str) -> ManifestDependencies {
    let mut found = ManifestDependencies::default();
    let mut table = false;
    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if let Some(header) = line.strip_prefix('[') {
            let header = header.trim_end_matches(']').trim();
            let tail = header.rsplit('.').next().unwrap_or_default();
            if let Some((section, name)) = header.rsplit_once('.')
                && section.ends_with("dependencies")
                && !name.contains('\'')
            {
                found.names.insert(name.trim_matches('"').to_owned());
                table = false;
                continue;
            }
            table = tail.ends_with("dependencies");
            continue;
        }
        if !table {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().split('.').next().unwrap_or_default();
        let name =
            quoted_field(value, "package").unwrap_or_else(|| key.trim_matches('"').to_owned());
        if let Some(path) = quoted_field(value, "path") {
            found.paths.push((name.clone(), path));
        }
        found.names.insert(name);
    }
    found
}

/// The quoted value of `field = ".."` inside an inline table.
fn quoted_field(text: &str, field: &str) -> Option<String> {
    let mut rest = text;
    while let Some(at) = rest.find(field) {
        let before = rest[..at].chars().next_back();
        let after = rest[at + field.len()..].trim_start();
        rest = &rest[at + field.len()..];
        if before.is_some_and(|character| character.is_alphanumeric() || character == '_') {
            continue;
        }
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start().strip_prefix('"')?;
        return value.split('"').next().map(str::to_owned);
    }
    None
}

fn lock_packages(lock: &str) -> Vec<Package> {
    let mut found = Vec::new();
    for block in lock.split("[[package]]").skip(1) {
        let field = |key: &str| {
            block.lines().find_map(|line| {
                let (name, value) = line.split_once('=')?;
                (name.trim() == key).then(|| value.trim().trim_matches('"').to_owned())
            })
        };
        if let (Some(name), Some(version)) = (field("name"), field("version")) {
            found.push(Package {
                name,
                version,
                source: field("source"),
            });
        }
    }
    found
}

/// Where Cargo keeps the source of a locked package.
fn locate(root: &Path, home: Option<&Path>, package: &Package, source: &str) -> Option<PathBuf> {
    let versioned = format!("{}-{}", package.name, package.version);
    for vendored in [
        root.join("vendor").join(&versioned),
        root.join("vendor").join(&package.name),
    ] {
        if vendored.is_dir() {
            return Some(vendored);
        }
    }
    let home = home?;
    if source.starts_with("git+") {
        let url = source.split(['?', '#']).next().unwrap_or_default();
        let repository = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim_end_matches(".git");
        let revision = source.rsplit('#').next().unwrap_or_default();
        let short = revision.get(..7).unwrap_or(revision);
        return subdirectories(&home.join("git").join("checkouts"))
            .into_iter()
            .filter(|directory| {
                directory
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&format!("{repository}-")))
            })
            .map(|directory| directory.join(short))
            .find(|checkout| checkout.is_dir());
    }
    subdirectories(&home.join("registry").join("src"))
        .into_iter()
        .map(|index| index.join(&versioned))
        .find(|directory| directory.is_dir())
}

/// Every cached version of the registry package `name`.
fn registry_versions(home: Option<&Path>, name: &str) -> Vec<PathBuf> {
    let Some(home) = home else {
        return Vec::new();
    };
    let prefix = format!("{name}-");
    subdirectories(&home.join("registry").join("src"))
        .into_iter()
        .flat_map(|index| subdirectories(&index))
        .filter(|directory| {
            directory
                .file_name()
                .and_then(|file| file.to_str())
                .and_then(|file| file.strip_prefix(&prefix))
                .is_some_and(|version| {
                    version.starts_with(|character: char| character.is_ascii_digit())
                })
        })
        .collect()
}

fn subdirectories(directory: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Reads every directory not read yet, on several threads: a lockfile names a hundred packages
/// and thousands of files, and the first read of each file is slow where a virus scanner
/// inspects it.
fn read_all(directories: &[PathBuf]) {
    let pending = CACHE.get().and_then(|cache| cache.lock().ok()).map_or_else(
        || directories.iter().collect::<Vec<_>>(),
        |cached| {
            directories
                .iter()
                .filter(|directory| !cached.contains_key(*directory))
                .collect()
        },
    );
    if pending.len() < 2 {
        return;
    }
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .clamp(1, 8);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(directory) = pending.get(next.fetch_add(1, Ordering::Relaxed)) {
                    names_in(directory);
                }
            });
        }
    });
}

/// The `fn` names of every Rust file under `directory`, read once per process. Tests, benches,
/// examples and fuzz targets are not the package's API and are not read.
fn names_in(directory: &Path) -> Arc<BTreeSet<String>> {
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(cached) = cache.lock()
        && let Some(names) = cached.get(directory)
    {
        return Arc::clone(names);
    }
    let mut names = BTreeSet::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let kind = entry.file_type();
            if kind.as_ref().is_ok_and(std::fs::FileType::is_dir) {
                let skipped = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        matches!(
                            name,
                            "target" | ".git" | "tests" | "benches" | "examples" | "fuzz"
                        )
                    });
                if !skipped {
                    pending.push(path);
                }
            } else if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                fn_names(&text, &mut names);
            }
        }
    }
    let names = Arc::new(names);
    if let Ok(mut cached) = cache.lock() {
        cached.insert(directory.to_path_buf(), Arc::clone(&names));
    }
    names
}

/// Every identifier written after the keyword `fn`.
fn fn_names(text: &str, names: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut from = 0;
    while let Some(found) = text[from..].find("fn") {
        let at = from + found;
        from = at + 2;
        if at > 0 && word(bytes[at - 1]) {
            continue;
        }
        let rest = &text[at + 2..];
        let trimmed = rest.trim_start();
        if trimmed.len() == rest.len() {
            continue;
        }
        let end = trimmed
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .unwrap_or(trimmed.len());
        let name = trimmed.strip_prefix("r#").map_or(&trimmed[..end], |raw| {
            let end = raw
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
                .unwrap_or(raw.len());
            &raw[..end]
        });
        if !name.is_empty() && !name.starts_with(|character: char| character.is_ascii_digit()) {
            names.insert(name.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Declared, declare, fn_names, lock_packages, manifest_dependencies, quoted_field};
    use crate::test_support::{fixture_repository, remove_fixture_path};
    use std::collections::BTreeSet;

    #[test]
    fn a_locked_dependency_s_functions_are_read_from_its_source() {
        let root = fixture_repository(
            "dependency-names",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nfakedep = \"1\"\n",
                ),
                (
                    "Cargo.lock",
                    "version = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.0.0\"\ndependencies = [\"fakedep\"]\n\n[[package]]\nname = \"fakedep\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
                ),
                ("src/lib.rs", "pub fn mine() {}\n"),
                (
                    "vendor/fakedep-1.0.0/src/lib.rs",
                    "pub struct Gadget;\n\nimpl Gadget {\n    pub fn frobnicate(&self) -> u8 {\n        1\n    }\n}\n",
                ),
                (
                    "vendor/fakedep-1.0.0/tests/it.rs",
                    "fn only_in_a_test() {}\n",
                ),
            ],
        );
        let files = ["src/lib.rs".to_owned()];
        let declared = |name: &str| declare(&root, &files, name);
        assert!(matches!(declared("frobnicate"), Declared::Read(true)));
        assert!(matches!(
            declared("blocking_signals"),
            Declared::Read(false)
        ));
        assert!(matches!(declared("only_in_a_test"), Declared::Read(false)));
        remove_fixture_path(&root);
    }

    #[test]
    fn a_direct_dependency_nobody_can_read_leaves_the_names_unknown() {
        let root = fixture_repository(
            "dependency-missing",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nwvx-no-such-dependency-zz = { path = \"../wvx-no-such-dependency-zz\" }\n",
                ),
                ("src/lib.rs", "pub fn mine() {}\n"),
            ],
        );
        let declared = declare(&root, &["src/lib.rs".to_owned()], "anything_at_all");
        assert!(
            matches!(declared, Declared::Unreadable),
            "a path dependency outside"
        );
        remove_fixture_path(&root);
    }

    #[test]
    fn function_names_are_read_after_the_keyword() {
        let mut names = BTreeSet::new();
        fn_names(
            "pub fn peek(&self) {}\nfn  r#type() {}\nlet fnord = 1; fn\tthird<T>() {}\n",
            &mut names,
        );
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["peek", "third", "type"]
        );
    }

    #[test]
    fn manifests_and_lockfiles_name_their_dependencies() {
        let manifest = "[package]\nname = \"x\"\n\n[dependencies]\nserde = \"1\"\nmine = { path = \"../mine\" }\nalias = { package = \"real-name\", version = \"2\" }\n\n[target.'cfg(unix)'.dev-dependencies]\nlibc = \"0.2\"\n\n[dependencies.tokio]\nversion = \"1\"\n";
        let found = manifest_dependencies(manifest);
        assert_eq!(
            found.names.into_iter().collect::<Vec<_>>(),
            ["libc", "mine", "real-name", "serde", "tokio"]
        );
        assert_eq!(found.paths, [("mine".to_owned(), "../mine".to_owned())]);
        assert_eq!(quoted_field(" { version = \"1\" }", "path"), None);
        let lock = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"me\"\nversion = \"0.1.0\"\n";
        let packages = lock_packages(lock);
        assert_eq!(packages.len(), 2);
        assert!(packages[0].source.is_some() && packages[1].source.is_none());
    }
}
