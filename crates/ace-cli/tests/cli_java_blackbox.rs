//! `ace` end to end on the Java fixture.

mod support;

use support::Scratch;

const FILE: &str = "com/example/Widget.java";

fn java(name: &str) -> Scratch {
    Scratch::with_fixture(name, "java-project")
}

#[test]
fn ace_inspect_l0_l1_nest_java_class_interface_enum_record_members() {
    let scratch = java("java-inspect");

    let l0 = scratch.ace(&["inspect", FILE, "--level", "L0", "--quiet"]);
    assert_eq!(l0.code, Some(0), "{}", l0.stderr);
    // L0 and L1 entries carry an `L<line> ` prefix.
    for line in [
        "L10 class Widget -> { L11 MAX_SIZE, L12 name, L14 Widget, L18 draw, L22 getName, L26 Inner }",
        "L31 interface Drawable -> { L32 DEFAULT_SIZE, L34 draw, L36 reset }",
        "L41 enum Color -> { L42 RED, L42 GREEN, L42 BLUE, L44 fromName }",
    ] {
        assert!(
            l0.stdout.contains(line),
            "missing {line:?} in:\n{}",
            l0.stdout
        );
    }

    let l1 = scratch.ace(&["inspect", FILE, "--quiet"]);
    for block in [
        "L10 public class Widget implements Drawable\n  L11 public static final int MAX_SIZE = 100",
        "L31 interface Drawable\n  L32 int DEFAULT_SIZE = 10",
        "L41 enum Color\n  L42 RED",
    ] {
        assert!(
            l1.stdout.starts_with(block) || l1.stdout.contains(&format!("\n{block}")),
            "missing {block:?} in:\n{}",
            l1.stdout
        );
    }
    assert!(!l1.stdout.contains("owner not defined"), "{}", l1.stdout);
}

#[test]
fn ace_inspect_l2_renders_a_java_method_body_by_bare_or_qualified_name() {
    let scratch = java("java-l2");

    let result = scratch.ace(&[
        "inspect", FILE, "--level", "L2", "--symbol", "draw", "--quiet",
    ]);
    assert!(
        result.stdout.contains("public void draw() {"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_search_exact_finds_a_java_class_and_constructor() {
    let scratch = java("java-search");

    let result = scratch.ace(&["search", "Widget", "--exact", "--kinds", "class", "--quiet"]);
    assert!(
        support::has_located(&result.stdout, FILE, |rest| rest.contains("class Widget")),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_refs_exact_finds_both_interface_and_implementation_of_a_java_method() {
    let scratch = java("java-refs");

    let result = scratch.ace(&["refs", "draw", "--exact", "--quiet"]);
    assert!(
        support::has_located(&result.stdout, FILE, |rest| {
            rest.starts_with("method draw") || support::has_word(rest, "draw(")
        }),
        "{}",
        result.stdout
    );
    // Definitions are one `path:line  signature` line each.
    let definitions = support::refs_definitions(&result.stdout);
    let count = definitions
        .lines()
        .filter(|line| support::is_indented_location_line(line))
        .count();
    assert_eq!(count, 2, "{}", result.stdout);
}

#[test]
fn ace_stats_counts_the_java_fixture_file() {
    let scratch = java("java-stats");

    let result = scratch.ace(&["stats", "--quiet"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stdout.contains("Files indexed: 1"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains(".java: 1 files"),
        "{}",
        result.stdout
    );
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
