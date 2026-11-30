//! `extract_window` and `extract_duplicate` never change what a program computes, nor break its
//! build, and still share what they can prove.
//!
//! Each fixture is a small crate whose tests pin the values its code computes. The planner's
//! plan, if any, is previewed, applied and parsed; the crate must still build in every target
//! (the library without `cfg(test)` included) and pass its tests. A case a correct planner must
//! refuse also checks the reason; a case it can share asks for the plan.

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
    let root = std::env::temp_dir().join(format!("wvxr-keep-{}-{name}", std::process::id()));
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

/// Runs `tool` unscoped, applies any plan, and requires the crate to still build and pass, as
/// it did before. Returns the answer and the touched files as applied.
fn survives(name: &str, files: &[(&str, &str)], tool: &str) -> (Value, String) {
    let root = repository(name, files);
    if let Err(output) = cargo_ok(&root) {
        panic!("the fixture itself is broken: {output}");
    }
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = call(&engine, tool, &json!({}));
    let planned = apply_if_planned(&root, &engine, &answer);
    let mut after = String::new();
    for file in answer.get("plan").map(plan_files).unwrap_or_default() {
        let text = fs::read_to_string(root.join(&file)).unwrap_or_default();
        let _ = writeln!(after, "--- {file}\n{text}");
    }
    if let Err(output) = cargo_ok(&root) {
        panic!("planned={planned}; {output}\n{after}\nanswer: {answer:?}");
    }
    let _ = fs::remove_dir_all(&root);
    (answer, after)
}

fn assert_planned(answer: &Value) {
    assert_eq!(status_of(answer), "PLANNED", "{answer:?}");
}

/// No plan, and some kept row says `reason`.
fn assert_kept_because(answer: &Value, reason: &str) {
    assert!(answer.get("plan").is_none(), "{answer:?}");
    let rows = answer
        .get("kept")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        rows.iter().any(|row| row
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains(reason))),
        "no kept row says {reason:?}: {answer:?}"
    );
}

const WINDOW: &str = "    let base: u32 = x + 1;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n";

// ---------------------------------------------------------------------------------------------
// extract_window: what crosses into the helper
// ---------------------------------------------------------------------------------------------

/// `let Input::Num(limit) = limit else { .. };` shadows the `Input` parameter with a `u32`. The
/// signature's type is stale, so the window has no written type for `limit` and stays.
#[test]
fn window_after_a_let_else_shadow_reads_the_shadow() {
    let body = |tag: u32, ret: u32, tail: &str| {
        format!(
            "    let Input::Num(limit) = limit else {{\n        return {ret};\n    }};\n    let tag: u32 = {tag};\n    let base: u32 = limit + 1;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let last: u32 = more * 4;\n    {tail}\n"
        )
    };
    let source = format!(
        "pub enum Input {{\n    Num(u32),\n    Empty,\n}}\n\npub fn pick_a(limit: Input) -> u32 {{\n{}}}\n\npub fn pick_b(limit: Input) -> u32 {{\n{}}}\n\n#[cfg(test)]\nmod tests {{\n    use super::Input;\n\n    #[test]\n    fn values() {{\n        assert_eq!(super::pick_a(Input::Num(1)), 29);\n        assert_eq!(super::pick_b(Input::Num(1)), 56);\n        assert_eq!(super::pick_b(Input::Empty), 1);\n    }}\n}}\n",
        body(1, 0, "last + tag"),
        body(2, 1, "last * tag"),
    );
    let (answer, _) = survives(
        "w-let-else",
        &[("src/lib.rs", "pub mod pick;\n"), ("src/pick.rs", &source)],
        "extract_window",
    );
    assert_kept_because(&answer, "no written type");
}

const BORROWED: &str = "pub fn view_a(name: String) -> usize {
    let view: &str = name.as_str();
    let len: usize = name.len();
    let wide: usize = len * 2;
    let padded: usize = wide + 3;
    let total: usize = padded + 1;
    view.len() + total
}

pub fn view_b(name: String) -> usize {
    let view: &str = name.trim();
    let len: usize = name.len();
    let wide: usize = len * 2;
    let padded: usize = wide + 3;
    let total: usize = padded + 1;
    view.len() * total
}

pub fn grow_a(seed: usize) -> usize {
    let mut buf: String = String::from(\"ab\");
    buf.push('x');
    let view: &String = &buf;
    let lead: usize = 1;
    let len: usize = buf.len();
    let wide: usize = len * 2;
    let padded: usize = wide + 3;
    let total: usize = padded + seed;
    view.len() + total + lead
}

pub fn grow_b(seed: usize) -> usize {
    let mut buf: String = String::from(\"ab\");
    buf.push('x');
    let view: &String = &buf;
    let lead: usize = 2;
    let len: usize = buf.len();
    let wide: usize = len * 2;
    let padded: usize = wide + 3;
    let total: usize = padded + seed;
    view.len() * total * lead
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::view_a(\"ab\".to_owned()), 10);
        assert_eq!(super::view_b(\"ab\".to_owned()), 16);
        assert_eq!(super::grow_a(1), 14);
        assert_eq!(super::grow_b(1), 60);
    }
}
";

/// `view` borrows `name` before the window and is read after it, so `name` must not move into
/// the helper: it goes by `&`. A `mut` binding a method may change while such a borrow is alive
/// cannot go by `&mut` either, so that window stays.
#[test]
fn window_never_moves_a_binding_another_live_borrow_points_into() {
    let (answer, after) = survives(
        "w-live-borrow",
        &[("src/lib.rs", "pub mod view;\n"), ("src/view.rs", BORROWED)],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("total_block(&name)"), "{after}");
    assert!(after.contains("name: &String"), "{after}");
    assert!(!after.contains("&mut buf"), "{after}");
    assert!(format!("{answer:?}").contains("borrow"), "{answer:?}");
}

const PARTIAL: &str = "pub struct Person {
    pub name: String,
    pub age: u32,
}

pub fn take_a(p: Person) -> usize {
    let tag: usize = 1;
    let name: String = p.name;
    let len: usize = name.len();
    let wide: usize = len * 2;
    let total: usize = wide + 3;
    total + p.age as usize + tag
}

pub fn take_b(p: Person) -> usize {
    let tag: usize = 2;
    let name: String = p.name;
    let len: usize = name.len();
    let wide: usize = len * 2;
    let total: usize = wide + 3;
    total * p.age as usize * tag
}

pub fn age_a(p: Person) -> usize {
    let tag: usize = 1;
    let years: u32 = p.age;
    let wide: u32 = years * 2;
    let more: u32 = wide + 3;
    let total: usize = more as usize;
    total + p.name.len() + tag
}

pub fn age_b(p: Person) -> usize {
    let tag: usize = 2;
    let years: u32 = p.age;
    let wide: u32 = years * 2;
    let more: u32 = wide + 3;
    let total: usize = more as usize;
    total * p.name.len() * tag
}

#[cfg(test)]
mod tests {
    use super::Person;

    fn person() -> Person {
        Person { name: \"ab\".to_owned(), age: 3 }
    }

    #[test]
    fn values() {
        assert_eq!(super::take_a(person()), 11);
        assert_eq!(super::take_b(person()), 42);
        assert_eq!(super::age_a(person()), 12);
        assert_eq!(super::age_b(person()), 36);
    }
}
";

/// `let name: String = p.name;` moves a field out, so `p` cannot cross as `&Person` while the
/// function reads `p.age` afterwards: that window stays. A field copied into a `u32` is a read,
/// so the other window shares `p` by `&`.
#[test]
fn window_that_moves_a_field_out_stays_or_keeps_the_move() {
    let (answer, after) = survives(
        "w-partial-move",
        &[("src/lib.rs", "pub mod take;\n"), ("src/take.rs", PARTIAL)],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("total_block(&p)"), "{after}");
    assert!(after.contains("let name: String = p.name;"), "{after}");
    assert!(
        format!("{answer:?}").contains("ownership of `p` is unclear"),
        "{answer:?}"
    );
}

const GUARD: &str = "use std::sync::atomic::{AtomicU32, Ordering};

pub static HELD: AtomicU32 = AtomicU32::new(0);

pub struct Hold;

impl From<u8> for Hold {
    fn from(_: u8) -> Self {
        HELD.fetch_add(1, Ordering::SeqCst);
        Hold
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn guard_a(x: u32) -> u32 {
    let tag: u32 = 1;
    let _held: Hold = 0_u8.into();
    let base: u32 = x + 1;
    let twice: u32 = base * 2;
    let more: u32 = twice + 3;
    HELD.load(Ordering::SeqCst) * 100 + more + tag
}

pub fn guard_b(x: u32) -> u32 {
    let tag: u32 = 2;
    let _held: Hold = 0_u8.into();
    let base: u32 = x + 1;
    let twice: u32 = base * 2;
    let more: u32 = twice + 3;
    HELD.load(Ordering::SeqCst) * 100 + more * tag
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_guard_is_still_held_after_the_window() {
        assert_eq!(super::guard_a(1), 108);
        assert_eq!(super::guard_b(1), 114);
    }
}
";

/// `_held` is a guard the rest of the function relies on: dropping it when a helper returns
/// would release it early. A binding the window creates that may have a `Drop` and is not
/// handed back keeps the window.
#[test]
fn window_never_drops_a_guard_the_rest_of_the_function_holds() {
    let (answer, _) = survives(
        "w-guard",
        &[("src/lib.rs", "pub mod guard;\n"), ("src/guard.rs", GUARD)],
        "extract_window",
    );
    assert_kept_because(&answer, "may have a `Drop`");
}

const OWNED: &str = "use std::sync::atomic::{AtomicU32, Ordering};

pub static LIVE: AtomicU32 = AtomicU32::new(0);

pub struct Token(pub u32);

impl Token {
    pub fn new(v: u32) -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Token(v)
    }

    pub fn value(&self) -> u32 {
        self.0
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn spend_a(token: Token) -> u32 {
    let tag: u32 = 1;
    let base: u32 = token.value() + 1;
    let twice: u32 = base * 2;
    let more: u32 = twice + 3;
    let total: u32 = more * 4;
    LIVE.load(Ordering::SeqCst) * 1000 + total + tag
}

pub fn spend_b(token: Token) -> u32 {
    let tag: u32 = 2;
    let base: u32 = token.value() + 1;
    let twice: u32 = base * 2;
    let more: u32 = twice + 3;
    let total: u32 = more * 4;
    LIVE.load(Ordering::SeqCst) * 1000 + total * tag
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_token_lives_to_the_end_of_the_function() {
        assert_eq!(super::spend_a(super::Token::new(1)), 1029);
        assert_eq!(super::spend_b(super::Token::new(1)), 1056);
    }
}
";

/// `token` is dead after the window, but it may have a `Drop`: moved into the helper, it would
/// drop when the helper returns. The caller keeps it and lends it by `&`.
#[test]
fn window_lends_a_dead_binding_that_may_have_a_drop() {
    let (answer, after) = survives(
        "w-owned",
        &[("src/lib.rs", "pub mod owned;\n"), ("src/owned.rs", OWNED)],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("total_block(&token)"), "{after}");
}

const DURATION: &str = "use std::time::Duration;

pub fn span_a(elapsed: Duration) -> Duration {
    let tag: u32 = 1;
    let extra: Duration = elapsed + elapsed;
    let doubled: Duration = extra * 2;
    let trimmed: Duration = doubled / 4;
    let total: Duration = trimmed + extra;
    total + elapsed * tag
}

pub fn span_b(elapsed: Duration) -> Duration {
    let tag: u32 = 2;
    let extra: Duration = elapsed + elapsed;
    let doubled: Duration = extra * 2;
    let trimmed: Duration = doubled / 4;
    let total: Duration = trimmed + extra;
    total * tag + elapsed
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn values() {
        assert_eq!(super::span_a(Duration::from_secs(1)), Duration::from_secs(4));
        assert_eq!(super::span_b(Duration::from_secs(1)), Duration::from_secs(7));
    }
}
";

/// `Duration` is `Copy`: read by value in the window and after it, it still crosses by value.
#[test]
fn window_reading_a_copy_type_outside_the_primitive_list_is_still_planned() {
    let (answer, after) = survives(
        "w-duration",
        &[("src/lib.rs", "pub mod span;\n"), ("src/span.rs", DURATION)],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("total_block(elapsed)"), "{after}");
}

const TAIL: &str = "pub fn tail_a(x: u32) -> u32 {
    let tag: u32 = 1;
    let base: u32 = x + tag;
    let twice: u32 = base * 2;
    let more: u32 = twice + 3;
    let most: u32 = more + 1;
    most * 4
}

pub fn tail_b(x: u32) -> u32 {
    let tag: u32 = 2;
    let base: u32 = x + tag;
    let twice: u32 = base * 2;
    let more: u32 = twice + 3;
    let most: u32 = more + 1;
    most * 4
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::tail_a(1), 32);
        assert_eq!(super::tail_b(1), 40);
    }
}
";

/// Both functions end in the same tail expression. The window stops before it, so the tail
/// still gives each function its value.
#[test]
fn window_that_ends_in_the_tail_expression_keeps_the_return_value() {
    let (answer, after) = survives(
        "w-tail",
        &[("src/lib.rs", "pub mod tail;\n"), ("src/tail.rs", TAIL)],
        "extract_window",
    );
    assert_planned(&answer);
    assert_eq!(after.matches("    most * 4\n").count(), 2, "{after}");
}

// ---------------------------------------------------------------------------------------------
// extract_window: names that are items, not bindings
// ---------------------------------------------------------------------------------------------

/// `name(x: u32) -> u32` holding a window that reads `K`, ending in `total <op> tag`.
fn reads_k(name: &str, tag: u32, op: &str) -> String {
    format!(
        "pub fn {name}(x: u32) -> u32 {{\n    let tag: u32 = {tag};\n    let base: u32 = x + K;\n    let twice: u32 = base * 2;\n    let more: u32 = twice + 3;\n    let total: u32 = more * 4;\n    total {op} tag\n}}\n"
    )
}

/// `K` is a constant of the module both functions are in: the helper names it too.
#[test]
fn window_reading_a_module_constant_is_shared() {
    let source = format!(
        "const K: u32 = 2;\n\n{}\n{}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn values() {{\n        assert_eq!(super::left(1), 37);\n        assert_eq!(super::right(1), 72);\n    }}\n}}\n",
        reads_k("left", 1, "+"),
        reads_k("right", 2, "*")
    );
    let (answer, after) = survives(
        "w-const-same",
        &[("src/lib.rs", "pub mod k;\n"), ("src/k.rs", &source)],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("    let base: u32 = x + K;\n"), "{after}");
}

/// Both modules import the same `K`, in CRLF files: the helper in the first names it there.
#[test]
fn window_reading_a_constant_both_modules_import_is_shared() {
    let file = |name: &str, tag: u32, op: &str| {
        format!("use crate::limits::K;\n\n{}", reads_k(name, tag, op)).replace('\n', "\r\n")
    };
    let (answer, after) = survives(
        "w-const-imported",
        &[
            (
                "src/lib.rs",
                "pub mod left;\npub mod limits;\npub mod right;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::left::left(1), 45);\n        assert_eq!(crate::right::right(1), 88);\n    }\n}\n",
            ),
            ("src/limits.rs", "pub const K: u32 = 3;\n"),
            ("src/left.rs", &file("left", 1, "+")),
            ("src/right.rs", &file("right", 2, "*")),
        ],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("crate::left::total_block(x)"), "{after}");
}

/// Each module declares its own `K`: the helper could name only one of them.
#[test]
fn window_reading_constants_that_differ_per_module_stays() {
    let (answer, _) = survives(
        "w-const-differs",
        &[
            (
                "src/lib.rs",
                "pub mod left;\npub mod right;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::left::left(1), 37);\n        assert_eq!(crate::right::right(1), 88);\n    }\n}\n",
            ),
            (
                "src/left.rs",
                &format!("const K: u32 = 2;\n\n{}", reads_k("left", 1, "+")),
            ),
            (
                "src/right.rs",
                &format!("const K: u32 = 3;\n\n{}", reads_k("right", 2, "*")),
            ),
        ],
        "extract_window",
    );
    assert_kept_because(&answer, "`K` means crate::left::K");
}

/// `K` is a binding a destructuring parameter or a macro statement made, and the module has no
/// item of that name: taken for an item, the helper would name nothing. It has no written type,
/// and the window stays.
#[test]
fn window_reading_a_binding_without_a_written_type_is_no_item_read() {
    let checks = "\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn values() {\n        assert_eq!(super::left(ARG), 29);\n        assert_eq!(super::right(ARG), 56);\n    }\n}\n";
    let destructured = |name: &str, tag: u32, op: &str| {
        reads_k(name, tag, op).replace("(x: u32)", "((x, K): (u32, u32))")
    };
    let (answer, _) = survives(
        "w-destructured",
        &[
            ("src/lib.rs", "pub mod k;\n"),
            (
                "src/k.rs",
                &format!(
                    "#![allow(non_snake_case)]\n\n{}\n{}{}",
                    destructured("left", 1, "+"),
                    destructured("right", 2, "*"),
                    checks.replace("ARG", "(1, 1)")
                ),
            ),
        ],
        "extract_window",
    );
    assert_kept_because(&answer, "a binding has no written type");
    let bound = |name: &str, tag: u32, op: &str| {
        reads_k(name, tag, op).replace("    let tag: u32", "    bind!(K);\n    let tag: u32")
    };
    let (answer, _) = survives(
        "w-macro-bound",
        &[
            ("src/lib.rs", "pub mod k;\n"),
            (
                "src/k.rs",
                &format!(
                    "#![allow(non_snake_case)]\n\nmacro_rules! bind {{\n    ($name:ident) => {{\n        let $name: u32 = 1;\n    }};\n}}\n\n{}\n{}{}",
                    bound("left", 1, "+"),
                    bound("right", 2, "*"),
                    checks.replace("ARG", "1")
                ),
            ),
        ],
        "extract_window",
    );
    assert_kept_because(&answer, "a binding has no written type");
}

// ---------------------------------------------------------------------------------------------
// extract_window: where the helper goes
// ---------------------------------------------------------------------------------------------

const GATED_IMPL: &str = "pub struct Holder;

#[cfg(test)]
pub struct Probe {
    pub v: u32,
}

#[cfg(test)]
impl Holder {
    pub fn probe_a(p: Probe) -> u32 {
        let tag: u32 = 1;
        let base: u32 = p.v + 1;
        let twice: u32 = base * 2;
        let more: u32 = twice + 3;
        let last: u32 = more * 4;
        last + tag
    }

    pub fn probe_b(p: Probe) -> u32 {
        let tag: u32 = 2;
        let base: u32 = p.v + 1;
        let twice: u32 = base * 2;
        let more: u32 = twice + 3;
        let last: u32 = more * 4;
        last * tag
    }
}

#[cfg(test)]
mod tests {
    use super::{Holder, Probe};

    #[test]
    fn values() {
        assert_eq!(Holder::probe_a(Probe { v: 1 }), 29);
        assert_eq!(Holder::probe_b(Probe { v: 1 }), 56);
    }
}
";

/// Both copies are in a `#[cfg(test)] impl` and name a `cfg(test)`-only type: the helper carries
/// the impl's `cfg`, so the library's normal build never sees it.
#[test]
fn window_in_a_cfg_gated_impl_gets_a_helper_under_that_cfg() {
    let (answer, after) = survives(
        "w-gated-impl",
        &[
            ("src/lib.rs", "pub mod holder;\n"),
            ("src/holder.rs", GATED_IMPL),
        ],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("#[cfg(test)]\nfn last_block"), "{after}");
}

const TRAITS: &str = "pub trait Double {
    fn bump(self) -> u32;
}

impl Double for u32 {
    fn bump(self) -> u32 {
        self * 2
    }
}

pub trait Triple {
    fn bump(self) -> u32;
}

impl Triple for u32 {
    fn bump(self) -> u32 {
        self * 3
    }
}
";

/// `.bump()` is `Double::bump` in left.rs and `Triple::bump` in right.rs: no file can host a
/// helper both copies read the same way.
#[test]
fn window_whose_method_comes_from_another_trait_in_each_file_stays() {
    let window = "    let base: u32 = seed + 1;\n    let bumped: u32 = base.bump();\n    let more: u32 = bumped + 3;\n    let total: u32 = more * 5;\n";
    let left = format!(
        "use crate::traits::Double;\n\npub fn left(seed: u32) -> u32 {{\n    let tag: u32 = 1;\n{window}    total + tag\n}}\n"
    );
    let right = format!(
        "use crate::traits::Triple;\n\npub fn right(seed: u32) -> u32 {{\n    let tag: u32 = 2;\n{window}    total * tag\n}}\n"
    );
    let lib = "pub mod left;\npub mod right;\npub mod traits;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::left::left(1), 36);\n        assert_eq!(crate::right::right(1), 90);\n    }\n}\n";
    let (answer, _) = survives(
        "w-trait",
        &[
            ("src/lib.rs", lib),
            ("src/left.rs", &left),
            ("src/right.rs", &right),
            ("src/traits.rs", TRAITS),
        ],
        "extract_window",
    );
    assert_kept_because(&answer, "another trait");
}

/// Each file declares its own `Bump` trait for `u32`: the method resolves to a different trait
/// in each, so the window stays.
#[test]
fn window_whose_method_comes_from_a_trait_each_file_declares_stays() {
    let window = "    let base: u32 = seed + 1;\n    let bumped: u32 = base.bump();\n    let more: u32 = bumped + 3;\n    let total: u32 = more * 5;\n";
    let side = |factor: u32, tag: u32, tail: &str| {
        format!(
            "trait Bump {{\n    fn bump(self) -> u32;\n}}\n\nimpl Bump for u32 {{\n    fn bump(self) -> u32 {{\n        self * {factor}\n    }}\n}}\n\npub fn run(seed: u32) -> u32 {{\n    let tag: u32 = {tag};\n{window}    {tail}\n}}\n"
        )
    };
    let lib = "pub mod left;\npub mod right;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::left::run(1), 36);\n        assert_eq!(crate::right::run(1), 90);\n    }\n}\n";
    let (answer, _) = survives(
        "w-own-trait",
        &[
            ("src/lib.rs", lib),
            ("src/left.rs", &side(2, 1, "total + tag")),
            ("src/right.rs", &side(3, 2, "total * tag")),
        ],
        "extract_window",
    );
    assert_kept_because(&answer, "another trait");
}

/// `src/main.rs` also compiles src/util.rs through `mod util;`, where `crate::other` does not
/// exist: the file is in two crates and is not placed.
#[test]
fn window_in_a_file_the_binary_also_includes_stays() {
    let other = format!(
        "pub fn other_run(x: u32) -> u32 {{\n    let tag: u32 = 1;\n{WINDOW}    total + tag\n}}\n"
    );
    let util = format!(
        "pub fn run(x: u32) -> u32 {{\n    let tag: u32 = 2;\n{WINDOW}    total * tag\n}}\n"
    );
    let (answer, _) = survives(
        "w-lib-bin",
        &[
            (
                "src/lib.rs",
                "pub mod other;\npub mod util;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::other::other_run(1), 29);\n        assert_eq!(crate::util::run(1), 56);\n    }\n}\n",
            ),
            (
                "src/main.rs",
                "mod util;\n\nfn main() {\n    println!(\"{}\", util::run(1));\n}\n",
            ),
            ("src/other.rs", &other),
            ("src/util.rs", &util),
        ],
        "extract_window",
    );
    assert_kept_because(&answer, "is not known");
}

/// The first copy's file is behind the private module `a::inner`; src/b.rs is reachable from
/// both copies, so the helper goes there.
#[test]
fn window_helper_goes_where_every_copy_can_reach_it() {
    let inner = format!(
        "pub(super) fn calc_a(x: u32) -> u32 {{\n    let tag: u32 = 1;\n{WINDOW}    total + tag\n}}\n"
    );
    let b = format!(
        "pub fn calc_b(x: u32) -> u32 {{\n    let tag: u32 = 2;\n{WINDOW}    total * tag\n}}\n"
    );
    let (answer, after) = survives(
        "w-placement",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::a::run_a(1), 29);\n        assert_eq!(crate::b::calc_b(1), 56);\n    }\n}\n",
            ),
            (
                "src/a/mod.rs",
                "mod inner;\n\npub fn run_a(x: u32) -> u32 {\n    inner::calc_a(x)\n}\n",
            ),
            ("src/a/inner.rs", &inner),
            ("src/b.rs", &b),
        ],
        "extract_window",
    );
    assert_planned(&answer);
    assert!(after.contains("crate::b::total_block(x)"), "{after}");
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
";

/// A CRLF file stays CRLF: the appended helper uses the file's line ending.
#[test]
fn window_plan_keeps_crlf_line_endings() {
    let crlf = SHADOW.replace('\n', "\r\n");
    let root = repository(
        "w-crlf-eol",
        &[
            ("src/lib.rs", "pub mod shadow;\r\n"),
            ("src/shadow.rs", &crlf),
        ],
    );
    let engine = Weavatrix::open(&root).expect("repository opens");
    let answer = call(&engine, "extract_window", &json!({}));
    assert!(apply_if_planned(&root, &engine, &answer), "{answer:?}");
    let after = fs::read_to_string(root.join("src/shadow.rs")).expect("shadow");
    let bare = after
        .match_indices('\n')
        .filter(|(at, _)| *at == 0 || after.as_bytes()[at - 1] != b'\r')
        .count();
    assert_eq!(bare, 0, "{after:?}");
    let _ = fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// extract_duplicate
// ---------------------------------------------------------------------------------------------

/// `module_path!()` expands to each copy's own module: beta's copy must not become alpha's.
#[test]
fn duplicate_whose_body_names_its_own_module_stays() {
    let body = "fn origin() -> &'static str {\n    module_path!()\n}\n";
    let alpha = format!("{body}\npub fn alpha_origin() -> &'static str {{\n    origin()\n}}\n");
    let beta = format!("{body}\npub fn beta_origin() -> &'static str {{\n    origin()\n}}\n");
    let (answer, _) = survives(
        "d-module-path",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_origin(), \"fixture::alpha\");\n        assert_eq!(crate::beta::beta_origin(), \"fixture::beta\");\n    }\n}\n",
            ),
            ("src/alpha.rs", &alpha),
            ("src/beta.rs", &beta),
        ],
        "extract_duplicate",
    );
    assert_kept_because(&answer, "module_path");
}

/// An item-level `include!` may declare any name: `LIMIT` comes from a different included file
/// in each module.
#[test]
fn duplicate_whose_name_an_include_declares_stays() {
    let body = "fn cap(x: u32) -> u32 {\n    x.min(LIMIT)\n}\n";
    let alpha = format!(
        "include!(\"alpha_consts.rs\");\n\n{body}\npub fn alpha_cap(x: u32) -> u32 {{\n    cap(x)\n}}\n"
    );
    let beta = format!(
        "include!(\"beta_consts.rs\");\n\n{body}\npub fn beta_cap(x: u32) -> u32 {{\n    cap(x)\n}}\n"
    );
    let (answer, _) = survives(
        "d-include",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_cap(50), 10);\n        assert_eq!(crate::beta::beta_cap(50), 50);\n    }\n}\n",
            ),
            ("src/alpha.rs", &alpha),
            ("src/beta.rs", &beta),
            ("src/alpha_consts.rs", "const LIMIT: u32 = 10;\n"),
            ("src/beta_consts.rs", "const LIMIT: u32 = 99;\n"),
        ],
        "extract_duplicate",
    );
    assert_kept_because(&answer, "item-level macro");
}

/// `x.bump()` is `Double::bump` in alpha and `Triple::bump` (imported `as _`) in beta.
#[test]
fn duplicate_whose_method_comes_from_another_trait_in_each_module_stays() {
    let body = "fn grow(x: u32) -> u32 {\n    x.bump() + 1\n}\n";
    let alpha = format!(
        "use crate::traits::Double;\n\n{body}\npub fn alpha_grow(x: u32) -> u32 {{\n    grow(x)\n}}\n"
    );
    let beta = format!(
        "use crate::traits::Triple as _;\n\n{body}\npub fn beta_grow(x: u32) -> u32 {{\n    grow(x)\n}}\n"
    );
    let (answer, _) = survives(
        "d-trait",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\npub mod traits;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_grow(2), 5);\n        assert_eq!(crate::beta::beta_grow(2), 7);\n    }\n}\n",
            ),
            ("src/alpha.rs", &alpha),
            ("src/beta.rs", &beta),
            ("src/traits.rs", TRAITS),
        ],
        "extract_duplicate",
    );
    assert_kept_because(&answer, "another trait");
}

/// The same trait imported in both modules, through different paths, still lets the copies
/// share one body.
#[test]
fn duplicate_whose_modules_import_the_same_trait_is_shared() {
    let body = "fn grow(x: u32) -> u32 {\n    x.bump() + 1\n}\n";
    let alpha = format!(
        "use crate::traits::Double;\n\n{body}\npub fn alpha_grow(x: u32) -> u32 {{\n    grow(x)\n}}\n"
    );
    let beta = format!(
        "use super::traits::Double;\nuse std::collections::HashMap;\n\n{body}\npub fn beta_grow(x: u32) -> u32 {{\n    let seen: HashMap<u32, u32> = HashMap::new();\n    grow(x) + seen.len() as u32\n}}\n"
    );
    let (answer, after) = survives(
        "d-same-trait",
        &[
            (
                "src/lib.rs",
                "pub mod alpha;\npub mod beta;\npub mod traits;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_grow(2), 5);\n        assert_eq!(crate::beta::beta_grow(2), 5);\n    }\n}\n",
            ),
            ("src/alpha.rs", &alpha),
            ("src/beta.rs", &beta),
            ("src/traits.rs", TRAITS),
        ],
        "extract_duplicate",
    );
    assert_planned(&answer);
    assert!(after.contains("use crate::alpha::grow;"), "{after}");
}

/// A macro invoked through a path (`fixture_log::origin!`-style) may expand to `module_path!()`;
/// the copies stay.
#[test]
fn duplicate_that_expands_an_unseen_macro_stays() {
    let body = "fn origin() -> String {\n    crate::here!()\n}\n";
    let alpha = format!("{body}\npub fn alpha_origin() -> String {{\n    origin()\n}}\n");
    let beta = format!("{body}\npub fn beta_origin() -> String {{\n    origin()\n}}\n");
    let (answer, _) = survives(
        "d-path-macro",
        &[
            (
                "src/lib.rs",
                "#[macro_export]\nmacro_rules! here {\n    () => {\n        module_path!().to_owned()\n    };\n}\n\npub mod alpha;\npub mod beta;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::alpha_origin(), \"fixture::alpha\");\n        assert_eq!(crate::beta::beta_origin(), \"fixture::beta\");\n    }\n}\n",
            ),
            ("src/alpha.rs", &alpha),
            ("src/beta.rs", &beta),
        ],
        "extract_duplicate",
    );
    assert_kept_because(&answer, "invoked through a path");
}

const PUB_TWICE: &str =
    "pub fn twice(x: u32) -> u32 {\n    x * 2\n}\n\npub fn run() -> u32 {\n    twice(RUN)\n}\n";

/// `pub fn twice` in modules no other crate can name — private, or `pub` in a binary — is no
/// export: the copies are shared, and the import keeps the `pub`.
#[test]
fn duplicate_pub_copies_no_other_crate_reaches_are_shared() {
    let alpha = PUB_TWICE.replace("RUN", "2");
    let beta = PUB_TWICE.replace("RUN", "3");
    let checks = "\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::alpha::run() + crate::beta::run(), 10);\n    }\n}\n";
    let library = format!(
        "mod alpha;\nmod beta;\n\npub fn run() -> u32 {{\n    alpha::run() + beta::run()\n}}\n{checks}"
    );
    let binary = format!(
        "pub mod alpha;\npub mod beta;\n\nfn main() {{\n    println!(\"{{}}\", alpha::run() + beta::run());\n}}\n{checks}"
    );
    for (name, root, declarations) in [
        ("d-pub-private", "src/lib.rs", library.clone()),
        (
            "d-pub-private-crlf",
            "src/lib.rs",
            library.replace('\n', "\r\n"),
        ),
        ("d-pub-binary", "src/main.rs", binary),
    ] {
        let (answer, after) = survives(
            name,
            &[
                (root, &declarations),
                ("src/alpha.rs", &alpha),
                ("src/beta.rs", &beta),
            ],
            "extract_duplicate",
        );
        assert_planned(&answer);
        assert!(
            after.contains("pub use crate::alpha::twice;"),
            "{name}: {after}"
        );
    }
}

/// `pub use beta::twice;` makes the copy in the private `beta` part of the library's API.
#[test]
fn duplicate_pub_copy_the_library_re_exports_stays() {
    let (answer, _) = survives(
        "d-pub-reexported",
        &[
            (
                "src/lib.rs",
                "mod alpha;\nmod beta;\n\npub use beta::twice;\n\npub fn run() -> u32 {\n    alpha::run() + beta::run()\n}\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::run(), 10);\n        assert_eq!(crate::twice(4), 8);\n    }\n}\n",
            ),
            ("src/alpha.rs", &PUB_TWICE.replace("RUN", "2")),
            ("src/beta.rs", &PUB_TWICE.replace("RUN", "3")),
        ],
        "extract_duplicate",
    );
    assert_kept_because(
        &answer,
        "exported symbol may have callers outside this repository",
    );
}

/// `src/main.rs` also compiles src/util.rs through `mod util;`, where `crate::other` does not
/// exist: the copy in util.rs stays.
#[test]
fn duplicate_in_a_file_the_binary_also_includes_stays() {
    let twice = "fn twice(x: u32) -> u32 {\n    x * 2\n}\n";
    let other = format!("{twice}\npub fn other_run() -> u32 {{\n    twice(2)\n}}\n");
    let util = format!("{twice}\npub fn run() -> u32 {{\n    twice(3)\n}}\n");
    let (answer, _) = survives(
        "d-lib-bin",
        &[
            (
                "src/lib.rs",
                "pub mod other;\npub mod util;\n\n#[cfg(test)]\nmod checks {\n    #[test]\n    fn values() {\n        assert_eq!(crate::other::other_run(), 4);\n        assert_eq!(crate::util::run(), 6);\n    }\n}\n",
            ),
            (
                "src/main.rs",
                "mod util;\n\nfn main() {\n    println!(\"{}\", util::run());\n}\n",
            ),
            ("src/other.rs", &other),
            ("src/util.rs", &util),
        ],
        "extract_duplicate",
    );
    assert_kept_because(&answer, "several crates may include");
}
