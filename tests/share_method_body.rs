//! `share_method_body` on fixtures whose plans used to stop compiling after `PREVIEW_OK`.
//!
//! Each applied plan is checked with `cargo check`: a shared helper that only parses is the
//! failure these cases were found with.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::{NodeKind, RepositoryState, Weavatrix};
use weavatrix_rust_refactor::operations::RefactorSession;

const SHAPES: &str = "//! Identical method bodies on different types.

pub type Unit = u32;

pub struct Rect {
    pub w: u32,
    pub h: u32,
    pub name: String,
}

impl Rect {
    pub fn area(&self) -> u32 {
        self.w * self.h
    }

    pub fn name_len(&self) -> usize {
        self.name.len()
    }
}

pub struct Tile {
    pub size: Unit,
}

impl Tile {
    pub fn doubled(&self) -> Unit {
        self.size * 2
    }
}
";

const GAMMA: &str = "//! A second shape type.

pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub name: String,
}

impl Frame {
    pub fn area(&self) -> u32 {
        self.w * self.h
    }

    pub fn name_len(&self) -> usize {
        self.name.len()
    }
}

pub type Unit = u64;

pub struct Slab {
    pub size: Unit,
}

impl Slab {
    pub fn doubled(&self) -> Unit {
        self.size * 2
    }
}

use std::time::Duration;

pub struct Timer {
    pub wait: Duration,
}

impl Timer {
    pub fn wait(&self) -> Duration {
        self.wait
    }
}
";

const ALPHA: &str = "//! A type that exists only in tests.

#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
pub struct Probe {
    pub wait: Duration,
}

#[cfg(test)]
impl Probe {
    pub fn wait(&self) -> Duration {
        self.wait
    }
}
";

fn repository(name: &str, crlf: bool) -> PathBuf {
    let root = std::env::temp_dir().join(format!("wvxr-share-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let files = [
        ("src/lib.rs", "pub mod fx;\n"),
        (
            "src/fx/mod.rs",
            "pub mod alpha;\npub mod gamma;\npub mod shapes;\n",
        ),
        ("src/fx/shapes.rs", SHAPES),
        ("src/fx/gamma.rs", GAMMA),
        ("src/fx/alpha.rs", ALPHA),
        (
            "Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
    ];
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        let contents = if crlf {
            contents.replace('\n', "\r\n")
        } else {
            contents.to_owned()
        };
        fs::write(full, contents).expect("source");
    }
    root
}

fn status(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn method_id(state: &RepositoryState, file: &str, label: &str) -> String {
    let found = state.graph().nodes().iter().find(|node| {
        node.kind == NodeKind::Method
            && node.label.trim_end_matches("()") == label
            && node.span.as_ref().is_some_and(|span| span.file == file)
    });
    let Some(node) = found else {
        panic!("missing method {label} in {file}");
    };
    node.id.as_str().to_owned()
}

fn share(root: &Path, file: &str, label: &str) -> (Value, RepositoryState) {
    let engine = Weavatrix::open(root).expect("repository opens");
    let state = engine.state().clone();
    let id = method_id(&state, file, label);
    let answer = RefactorSession::read_only()
        .call(&state, "share_method_body", &json!({"symbol": id}))
        .expect("declared tool");
    (answer, state)
}

fn apply(root: &Path, state: &RepositoryState, plan: &Value) {
    let session = RefactorSession::new(true);
    let preview = session
        .call(state, "apply_edit_plan", &json!({"plan": plan.clone()}))
        .expect("preview");
    assert_eq!(status(&preview), "PREVIEW_OK", "{preview:?}");
    let token = preview
        .get("confirmToken")
        .and_then(Value::as_str)
        .expect("token")
        .to_owned();
    let applied = session
        .call(
            state,
            "apply_edit_plan",
            &json!({"plan": plan, "mode": "apply", "confirm_token": token}),
        )
        .expect("apply");
    assert_eq!(status(&applied), "APPLIED", "{applied:?}");
    check_compiles(root);
}

fn check_compiles(root: &Path) {
    let output = std::process::Command::new("cargo")
        .args(["check", "--offline", "--quiet", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo check");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn kept_reasons(answer: &Value) -> String {
    format!("{:?}", answer.get("kept"))
}

#[test]
fn a_field_that_is_not_copy_is_borrowed_rather_than_moved() {
    let root = repository("borrow", false);
    let (answer, state) = share(&root, "src/fx/shapes.rs", "name_len");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    let plan = format!("{:?}", answer.get("plan"));
    assert!(plan.contains("(&self.name)"), "{plan}");
    assert!(plan.contains("name: &String"), "{plan}");
    assert!(!plan.contains("(self.name)"), "{plan}");
    apply(&root, &state, answer.get("plan").expect("plan"));
}

#[test]
fn a_type_alias_that_differs_by_module_is_refused() {
    let root = repository("alias", false);
    let (answer, _) = share(&root, "src/fx/shapes.rs", "doubled");
    assert_eq!(status(&answer), "NO_EDITS", "{answer:?}");
    assert!(kept_reasons(&answer).contains("type"), "{answer:?}");
}

#[test]
fn methods_compiled_under_different_cfg_are_refused() {
    let root = repository("cfg", false);
    let (answer, _) = share(&root, "src/fx/gamma.rs", "wait");
    assert_eq!(status(&answer), "NO_EDITS", "{answer:?}");
    assert!(kept_reasons(&answer).contains("cfg"), "{answer:?}");
}

#[test]
fn the_wrapper_keeps_its_closing_brace_and_the_file_line_endings() {
    let root = repository("format", true);
    let (answer, state) = share(&root, "src/fx/shapes.rs", "area");
    assert_eq!(status(&answer), "PLANNED", "{answer:?}");
    apply(&root, &state, answer.get("plan").expect("plan"));
    for file in ["src/fx/shapes.rs", "src/fx/gamma.rs"] {
        let written = fs::read_to_string(root.join(file)).expect("edited");
        let bare = written.matches('\n').count() - written.matches("\r\n").count();
        assert_eq!(bare, 0, "{file} gained a bare LF: {written:?}");
        assert!(
            written.contains("area_of(self.w, self.h)\r\n    }\r\n"),
            "{file}: the closing brace must stay on its own line: {written:?}"
        );
    }
    let gamma = fs::read_to_string(root.join("src/fx/gamma.rs")).expect("gamma");
    assert!(
        gamma.contains("pub(crate) fn area_of(w: u32, h: u32) -> u32 {\r\n    w * h\r\n}\r\n"),
        "{gamma:?}"
    );
}

#[test]
fn methods_that_borrow_self_differently_do_not_share_a_borrowed_field() {
    let root = std::env::temp_dir().join(format!("wvxr-share-{}-receivers", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let files = [
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        (
            "src/a.rs",
            "pub struct A {\n    pub label: String,\n}\n\nimpl A {\n    pub fn size(&self) -> usize {\n        self.label.len()\n    }\n}\n",
        ),
        (
            "src/b.rs",
            "pub struct B {\n    pub label: String,\n}\n\nimpl B {\n    pub fn size(&mut self) -> usize {\n        self.label.len()\n    }\n}\n",
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
    ];
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    let (answer, _) = share(&root, "src/a.rs", "size");
    assert_eq!(status(&answer), "NO_EDITS", "{answer:?}");
    assert!(kept_reasons(&answer).contains("borrow"), "{answer:?}");
}
