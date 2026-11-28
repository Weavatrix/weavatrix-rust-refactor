//! Adversarial checks for `extract_window` and `extract_duplicate`, written apart from the
//! implementation's own tests.
//!
//! Each fixture is a small crate whose tests pin the values its code computes. Whatever the
//! planner answers, a plan it emits is applied, and the crate must still build in every target
//! and pass its tests: a refusal is always acceptable, a plan that changes a value or breaks the
//! build is not. A case that a correct planner can extract also requires the plan.

use blazingly_json::{Value, json};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-adv-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    fs::write(root.join("Cargo.toml"), MANIFEST).expect("manifest");
    root
}

fn status_of(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn call(engine: &Weavatrix, tool: &str, arguments: &Value) -> Value {
    RefactorSession::read_only()
        .call(engine.state(), tool, arguments)
        .expect("tool answers")
}

fn plan_files(plan: &Value) -> Vec<String> {
    plan.get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.get("path").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Previews and applies the answer's plan when it has one; every touched file must parse.
fn apply_if_planned(root: &Path, engine: &Weavatrix, answer: &Value) -> bool {
    let Some(plan) = answer.get("plan") else {
        return false;
    };
    let session = RefactorSession::new(true);
    let preview = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan.clone()}),
        )
        .expect("preview");
    assert_eq!(status_of(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            engine.state(),
            "apply_edit_plan",
            &json!({"plan": plan.clone(), "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status_of(&applied), "APPLIED", "{applied:?}");
    for file in plan_files(plan) {
        let text = fs::read_to_string(root.join(&file)).expect("applied file");
        if let Err(error) = syn::parse_file(&text) {
            panic!("{file} no longer parses: {error}\n{text}");
        }
    }
    true
}

/// Builds every target (the library without `cfg(test)` included), then runs every test.
fn cargo_ok(root: &Path) -> Result<(), String> {
    for args in [
        ["build", "--offline", "--quiet", "--all-targets"],
        ["test", "--offline", "--quiet", "--no-fail-fast"],
    ] {
        let output = Command::new("cargo")
            .args(args)
            .arg("--manifest-path")
            .arg(root.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", root.join("target"))
            .output()
            .expect("cargo runs");
        if !output.status.success() {
            return Err(format!(
                "cargo {}:\n{}{}",
                args[0],
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    Ok(())
}

/// The fixture as written must build and pass, or the case proves nothing.
fn baseline(root: &Path) {
    if let Err(output) = cargo_ok(root) {
        panic!("the fixture itself is broken: {output}");
    }
}

/// Runs `tool` unscoped, applies any plan, and requires the crate to still build and pass.
fn survives(name: &str, files: &[(&str, &str)], tool: &str) -> Value {
    let root = repository(name, files);
    baseline(&root);
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = call(&engine, tool, &json!({}));
    let planned = apply_if_planned(&root, &engine, &answer);
    if let Err(output) = cargo_ok(&root) {
        let touched = answer.get("plan").map(plan_files).unwrap_or_default();
        let mut after = String::new();
        for file in &touched {
            let text = fs::read_to_string(root.join(file)).unwrap_or_default();
            let _ = writeln!(after, "--- {file}\n{text}");
        }
        panic!("planned={planned}; {output}\n{after}\nanswer: {answer:?}");
    }
    let _ = fs::remove_dir_all(&root);
    answer
}

fn assert_planned(answer: &Value) {
    assert_eq!(status_of(answer), "PLANNED", "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// extract_window
// ---------------------------------------------------------------------------------------------

/// The shadowing output is read only through a `width$` format argument, and the copies are in
/// two files, so the helper crosses a module boundary.
#[test]
fn window_output_read_only_by_a_width_argument_is_returned() {
    let window = "    let one: usize = x + 1;\n    let two: usize = one * 2;\n    let three: usize = two + 3;\n    let width: usize = three * 4;\n";
    let left = format!(
        "pub fn pad_left(x: usize) -> String {{\n    let width: usize = 2;\n{window}    format!(\"[{{:>width$}}]\", \"a\")\n}}\n"
    );
    let right = format!(
        "pub fn pad_right(x: usize) -> String {{\n    let width: usize = 3;\n{window}    format!(\"<{{:>width$}}>\", \"b\")\n}}\n"
    );
    let lib = "pub mod left;\npub mod right;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn widths() {\n        assert_eq!(crate::left::pad_left(1).len(), 30);\n        assert_eq!(crate::right::pad_right(1).len(), 30);\n    }\n}\n";
    let answer = survives(
        "w-width",
        &[
            ("src/lib.rs", lib),
            ("src/left.rs", &left),
            ("src/right.rs", &right),
        ],
        "extract_window",
    );
    assert_planned(&answer);
}

const CAPTURES: &str = r##"pub fn show_a(x: u32) -> String {
    let lead: u32 = 0;
    let one: u32 = x + 1;
    let two: u32 = one * 2;
    let three: u32 = two + 3;
    let lead: u32 = three * 4;
    let render = || format!(r"{lead:?}");
    render()
}

pub fn show_b(x: u32) -> String {
    let lead: u32 = 7;
    let one: u32 = x + 1;
    let two: u32 = one * 2;
    let three: u32 = two + 3;
    let lead: u32 = three * 4;
    let render = || format!(r#"<{lead}>"#);
    render()
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::show_a(1), "28");
        assert_eq!(super::show_b(1), "<28>");
    }
}
"##;

/// The shadowing output is read only inside a closure, through raw-string format captures.
#[test]
fn window_output_read_only_by_a_raw_string_capture_in_a_closure_is_returned() {
    let answer = survives(
        "w-raw",
        &[("src/lib.rs", "pub mod show;\n"), ("src/show.rs", CAPTURES)],
        "extract_window",
    );
    assert_planned(&answer);
}

const SHADOW: &str = "pub fn shadow_a(x: u32) -> u32 {
    let total: u32 = 0;
    let base: u32 = x + 1;
    let scaled: u32 = base * 2;
    let shifted: u32 = scaled + 3;
    let total: u32 = shifted * 4;
    assert!(total > 0, \"{total}\");
    total
}

pub fn shadow_b(x: u32) -> u32 {
    let total: u32 = 5;
    let base: u32 = x + 1;
    let scaled: u32 = base * 2;
    let shifted: u32 = scaled + 3;
    let total: u32 = shifted * 4;
    dbg!(total + 2)
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::shadow_a(1), 28);
        assert_eq!(super::shadow_b(1), 30);
    }
}
";

/// The original shadowing repro in a CRLF file: the output read in `assert!` and `dbg!` stays.
#[test]
fn window_in_a_crlf_file_keeps_its_shadowing_output() {
    let crlf = SHADOW.replace('\n', "\r\n");
    let answer = survives(
        "w-crlf",
        &[
            ("src/lib.rs", "pub mod shadow;\r\n"),
            ("src/shadow.rs", &crlf),
        ],
        "extract_window",
    );
    assert_planned(&answer);
}

const GENERIC: &str = "pub struct Wrap<T>(pub T);

impl<T: Copy + Into<u64>> Wrap<T> {
    pub fn sum_a(v: Vec<T>) -> u64 {
        let tag: u64 = 1;
        let n: usize = v.len();
        let wide: u64 = n as u64;
        let more: u64 = wide + 3;
        let total: u64 = more * 4;
        total + tag
    }

    pub fn sum_b(v: Vec<T>) -> u64 {
        let tag: u64 = 2;
        let n: usize = v.len();
        let wide: u64 = n as u64;
        let more: u64 = wide + 3;
        let total: u64 = more * 4;
        total * tag
    }
}

pub fn arr_a<const N: usize>(xs: [u32; N]) -> u32 {
    let tag: u32 = 1;
    let first: u32 = xs[0];
    let twice: u32 = first * 2;
    let more: u32 = twice + 3;
    let total: u32 = more * 4;
    total + tag
}

pub fn arr_b<const N: usize>(xs: [u32; N]) -> u32 {
    let tag: u32 = 2;
    let first: u32 = xs[0];
    let twice: u32 = first * 2;
    let more: u32 = twice + 3;
    let total: u32 = more * 4;
    total * tag
}

pub fn life_a<'a>(s: &'a str) -> usize {
    let tag: usize = 1;
    let n: usize = s.len();
    let twice: usize = n * 2;
    let more: usize = twice + 3;
    let total: usize = more * 4;
    total + tag
}

pub fn life_b<'a>(s: &'a str) -> usize {
    let tag: usize = 2;
    let n: usize = s.len();
    let twice: usize = n * 2;
    let more: usize = twice + 3;
    let total: usize = more * 4;
    total * tag
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::Wrap::<u32>::sum_a(vec![1, 2]), 21);
        assert_eq!(super::Wrap::<u32>::sum_b(vec![1, 2]), 40);
        assert_eq!(super::arr_a([5, 6]), 53);
        assert_eq!(super::arr_b([5, 6]), 104);
        assert_eq!(super::life_a(\"ab\"), 29);
        assert_eq!(super::life_b(\"ab\"), 56);
    }
}
";

/// Impl generics, const generics and lifetimes in a parameter type never leak into a helper.
#[test]
fn window_typed_by_impl_const_or_lifetime_generics_stays() {
    let answer = survives(
        "w-generic",
        &[
            ("src/lib.rs", "pub mod generic;\n"),
            ("src/generic.rs", GENERIC),
        ],
        "extract_window",
    );
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

fn scored(lead: u32, tail: &str, main: &str) -> String {
    format!(
        "fn score(a: u32, b: u32) -> u32 {{\n    let lead: u32 = {lead};\n    let joined: u32 = a + b;\n    let squared: u32 = joined * joined;\n    let trimmed: u32 = squared % 97;\n    let mixed: u32 = trimmed ^ 5;\n    {tail}\n}}\n\nfn main() {{\n    {main}\n}}\n"
    )
}

/// `src/main.rs` and `src/bin/tool.rs` are two binary crates next to the library.
#[test]
fn window_never_shares_between_binary_targets() {
    let main = scored(
        1,
        "mixed + lead",
        "println!(\"{}\", score(2, 3) + fixture::shared());",
    );
    let tool = scored(2, "mixed * lead", "println!(\"{}\", score(3, 2));");
    let answer = survives(
        "w-bins",
        &[
            ("src/lib.rs", "pub fn shared() -> u32 {\n    1\n}\n"),
            ("src/main.rs", &main),
            ("src/bin/tool.rs", &tool),
        ],
        "extract_window",
    );
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

// ---------------------------------------------------------------------------------------------
// extract_duplicate
// ---------------------------------------------------------------------------------------------

/// One pair of modules per way a free name can mean different items: an explicit import, a glob
/// import, a format capture, a macro argument, a local function, a `macro_rules!` macro, a type
/// alias and a static. Each entry is the alpha prelude, the beta prelude, the shared body, and
/// the `Debug` text each copy's caller returns.
const NAME_VARIANTS: [(&str, &str, &str, &str, &str); 8] = [
    (
        "use super::la::LIMIT;",
        "use super::lb::LIMIT;",
        "fn pick(x: u32) -> u32 {\n    x.min(LIMIT)\n}",
        "10",
        "50",
    ),
    (
        "use super::la::*;",
        "use super::lb::*;",
        "fn pick(x: u32) -> u32 {\n    x + STEP\n}",
        "4",
        "6",
    ),
    (
        "const LIMIT: u32 = 10;",
        "const LIMIT: u32 = 99;",
        "fn pick(x: u32) -> String {\n    format!(\"{x}/{LIMIT}\")\n}",
        "\"1/10\"",
        "\"1/99\"",
    ),
    (
        "const LIMIT: u32 = 10;",
        "const LIMIT: u32 = 99;",
        "fn pick(x: u32) -> u32 {\n    vec![x, LIMIT][1]\n}",
        "10",
        "99",
    ),
    (
        "fn base() -> u32 {\n    1\n}",
        "fn base() -> u32 {\n    2\n}",
        "fn pick(x: u32) -> u32 {\n    x + base()\n}",
        "2",
        "3",
    ),
    (
        "macro_rules! bonus {\n    () => {\n        1\n    };\n}",
        "macro_rules! bonus {\n    () => {\n        2\n    };\n}",
        "fn pick(x: u32) -> u32 {\n    x + bonus!()\n}",
        "2",
        "3",
    ),
    (
        "type Num = u32;",
        "type Num = u64;",
        "fn pick(x: u32) -> u64 {\n    let n: Num = Num::MAX;\n    u64::from(n) - u64::from(x)\n}",
        "4294967294",
        "18446744073709551614",
    ),
    (
        "static SCALE: u32 = 3;",
        "static SCALE: u32 = 5;",
        "fn pick(x: u32) -> u32 {\n    x * SCALE\n}",
        "3",
        "5",
    ),
];

/// The first variant runs on 50, every other one on 1.
fn variant_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut modules = String::from("pub mod la;\npub mod lb;\n");
    let mut checks = String::from("#[test]\nfn values() {\n");
    for (index, (alpha, beta, body, alpha_value, beta_value)) in NAME_VARIANTS.iter().enumerate() {
        let input = if index == 0 { 50 } else { 1 };
        for (side, prelude, value) in [("a", alpha, alpha_value), ("b", beta, beta_value)] {
            let module = format!("{side}{index}");
            let _ = writeln!(modules, "pub mod {module};");
            files.push((
                format!("src/fx/{module}.rs"),
                format!(
                    "{prelude}\n\n{body}\n\npub fn run_{module}(x: u32) -> String {{\n    format!(\"{{:?}}\", pick(x))\n}}\n"
                ),
            ));
            let _ = writeln!(
                checks,
                "    assert_eq!(crate::fx::{module}::run_{module}({input}), {value:?});"
            );
        }
    }
    checks.push_str("}\n");
    files.push(("src/fx/mod.rs".to_owned(), modules));
    files.push((
        "src/fx/la.rs".to_owned(),
        "pub const LIMIT: u32 = 10;\npub const STEP: u32 = 3;\n".to_owned(),
    ));
    files.push((
        "src/fx/lb.rs".to_owned(),
        "pub const LIMIT: u32 = 99;\npub const STEP: u32 = 5;\n".to_owned(),
    ));
    files.push(("src/checks.rs".to_owned(), checks));
    files.push((
        "src/lib.rs".to_owned(),
        "pub mod fx;\n\n#[cfg(test)]\nmod checks;\n".to_owned(),
    ));
    files
}

/// No free name in a duplicated body may change its meaning when one copy replaces another.
#[test]
fn duplicate_bodies_whose_names_differ_per_module_never_change_behaviour() {
    let owned = variant_files();
    let files = owned
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect::<Vec<_>>();
    let answer = survives("d-names", &files, "extract_duplicate");
    assert!(answer.get("plan").is_none(), "{answer:?}");
}

const FACT: &str = "fn fact(n: u64) -> u64 {\n    if n == 0 { 1 } else { n * fact(n - 1) }\n}\n";

/// A recursive duplicate names itself; that is its own name, not a difference between modules.
/// Its caller also reaches it inside `assert_eq!`, which the import keeps working.
#[test]
fn duplicate_recursive_function_is_still_shared() {
    let alpha = format!("{FACT}\npub fn alpha_fact(n: u64) -> u64 {{\n    fact(n)\n}}\n");
    let beta = format!(
        "{FACT}\npub fn beta_fact(n: u64) -> u64 {{\n    assert_eq!(fact(n), fact(n));\n    fact(n)\n}}\n"
    );
    let answer = survives(
        "d-fact",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_fact(5), 120);\n        assert_eq!(crate::beta::beta_fact(4), 24);\n    }\n}\n",
            ),
            ("src/alpha.rs", &alpha),
            ("src/beta.rs", &beta),
        ],
        "extract_duplicate",
    );
    assert_planned(&answer);
}

/// `unsafe fn`, `async fn` and `const fn` copies are not the same function as a plain one.
#[test]
fn duplicate_qualifiers_are_part_of_the_function() {
    let alpha = "unsafe fn raw_len(s: &str) -> usize {\n    s.len()\n}\n\npub fn alpha_len(s: &str) -> usize {\n    unsafe { raw_len(s) }\n}\n\nasync fn load() -> u32 {\n    5\n}\n\npub fn alpha_load() -> impl std::future::Future<Output = u32> {\n    load()\n}\n\nfn width() -> usize {\n    4\n}\n\npub fn alpha_width() -> usize {\n    width()\n}\n";
    let beta = "fn raw_len(s: &str) -> usize {\n    s.len()\n}\n\npub fn beta_len(s: &str) -> usize {\n    raw_len(s)\n}\n\nfn load() -> u32 {\n    5\n}\n\npub fn beta_load() -> u32 {\n    load()\n}\n\nconst fn width() -> usize {\n    4\n}\n\npub const BETA_WIDTH: usize = width();\n\npub fn beta_width() -> usize {\n    width() + BETA_WIDTH\n}\n";
    survives(
        "d-qualifiers",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_len(\"ab\"), 2);\n        assert_eq!(crate::beta::beta_len(\"ab\"), 2);\n        assert_eq!(crate::beta::beta_load(), 5);\n        assert_eq!(crate::alpha::alpha_width(), 4);\n        assert_eq!(crate::beta::beta_width(), 8);\n        drop(crate::alpha::alpha_load());\n    }\n}\n",
            ),
            ("src/alpha.rs", alpha),
            ("src/beta.rs", beta),
        ],
        "extract_duplicate",
    );
}
