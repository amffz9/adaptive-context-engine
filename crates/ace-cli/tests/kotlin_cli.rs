//! `ace` end to end on the Kotlin fixture.

mod support;

use std::path::PathBuf;
use std::process::Command;

const FIXTURE: &str = include_str!("../../../tests/fixtures/kotlin-project/com/example/Widget.kt");

struct Root {
    root: PathBuf,
    index: PathBuf,
}

impl Root {
    /// A fresh temp root holding the fixture (LF endings) and its own index directory.
    fn new(name: &str) -> Root {
        let base =
            std::env::temp_dir().join(format!("ace-cli-kotlin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("project");
        let file = root.join("com/example/Widget.kt");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, FIXTURE.replace("\r\n", "\n")).expect("write fixture");
        Root {
            root,
            index: base.join("index"),
        }
    }

    /// Runs `ace --quiet <args>`; returns (exit code, stdout).
    fn ace(&self, args: &[&str]) -> (Option<i32>, String) {
        let output = support::parity::run(
            Command::new(env!("CARGO_BIN_EXE_ace"))
                .args(["--root", self.root.to_string_lossy().as_ref()])
                .args(args)
                .arg("--quiet")
                .current_dir(&self.root)
                .env("ACE_INDEX_DIR", &self.index)
                .env("ACE_NO_DAEMON", "1")
                .env_remove("ACE_ROOT"),
        );
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(base) = self.root.parent() {
            let _ = std::fs::remove_dir_all(base);
        }
    }
}

#[test]
fn inspect_l0_and_l1_nest_kotlin_members() {
    let root = Root::new("inspect");

    let (code, l0) = root.ace(&["inspect", "com/example/Widget.kt", "--level", "L0"]);
    assert_eq!(code, Some(0), "{l0}");
    for line in [
        "L10 class Widget -> { L11 Companion, L15 size, L17 Widget, L19 draw }",
        "L11 class Widget.Companion -> { L12 MAX_SIZE }",
        "L24 interface Drawable -> { L25 defaultSize, L27 draw, L29 reset }",
        "L34 class Singleton -> { L35 ping }",
        "L38 enum Color -> { L39 RED, L39 GREEN, L39 BLUE, L41 isPrimary }",
    ] {
        assert!(l0.contains(line), "missing {line:?} in:\n{l0}");
    }

    let (_, l1) = root.ace(&["inspect", "com/example/Widget.kt"]);
    for block in [
        "L10 class Widget(val name: String) : Drawable\n  L11 companion object\n    L12 const val MAX_SIZE = 100",
        "L24 interface Drawable\n  L25 val defaultSize: Int",
        "L38 enum class Color\n  L39 RED",
    ] {
        assert!(
            l1.starts_with(block) || l1.contains(&format!("\n{block}")),
            "missing {block:?} in:\n{l1}"
        );
    }
    assert!(!l1.contains("owner not defined"), "{l1}");
}

#[test]
fn inspect_l2_renders_a_kotlin_method_body_by_name() {
    let root = Root::new("l2");
    let (_, out) = root.ace(&[
        "inspect",
        "com/example/Widget.kt",
        "--level",
        "L2",
        "--symbol",
        "draw",
    ]);
    assert!(out.contains("fun draw() {"), "{out}");
}

#[test]
fn search_exact_finds_a_kotlin_class() {
    let root = Root::new("search");
    let (_, out) = root.ace(&["search", "Widget", "--exact", "--kinds", "class"]);
    let hit = out.lines().any(|line| {
        line.contains("com/example/Widget.kt:")
            && line
                .split_once("Widget.kt:")
                .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()))
            && line.contains("class Widget")
    });
    assert!(hit, "{out}");
}

#[test]
fn refs_exact_finds_both_interface_and_implementation_of_a_method() {
    let root = Root::new("refs");
    let (_, out) = root.ace(&["refs", "draw", "--exact"]);
    assert_eq!(out.matches("  fun draw()").count(), 2, "{out}");
}

#[test]
fn stats_counts_the_kotlin_fixture_file() {
    let root = Root::new("stats");
    let (code, out) = root.ace(&["stats"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("Files indexed: 1"), "{out}");
    assert!(out.contains(".kt: 1 files"), "{out}");
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
