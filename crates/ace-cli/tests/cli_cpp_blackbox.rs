//! `ace` end to end on the C++ fixture.

mod support;

use support::Scratch;

fn cpp(name: &str) -> Scratch {
    Scratch::with_fixture(name, "cpp-project")
}

#[test]
fn ace_inspect_l0_l1_nest_cpp_members_under_namespaced_owners() {
    let scratch = cpp("cpp-inspect");

    let l0 = scratch.ace(&["inspect", "widget.h", "--level", "L0", "--quiet"]);
    assert_eq!(l0.code, Some(0), "{}", l0.stderr);
    // L0 members carry an `L<line> ` prefix, so the member lists include it.
    let widget = l0
        .lines()
        .into_iter()
        .find(|line| line.contains("class ui::Widget -> { "))
        .unwrap_or_else(|| panic!("no ui::Widget line in:\n{}", l0.stdout));
    assert!(widget.contains("draw"), "{widget}");
    assert!(widget.ends_with("m_callback }"), "{widget}");
    for line in [
        "struct Widget::Bounds -> { L34 x, L34 y, L34 w, L34 h }",
        "enum Color -> { L14 Red, L14 Green, L14 Blue }",
        "macro MAX_WIDGETS",
    ] {
        assert!(
            l0.stdout.contains(line),
            "missing {line:?} in:\n{}",
            l0.stdout
        );
    }
    assert!(!l0.stdout.contains("owner not defined"), "{}", l0.stdout);
    assert!(!l0.stdout.contains("prototype"), "{}", l0.stdout);

    let l1 = scratch.ace(&["inspect", "widget.h", "--quiet"]);
    for block in [
        "L17 namespace ui\n  L20 class Widget : public Base\n    L22 Widget()",
        "    L34 struct Bounds\n      L34 int x\n      L34 int y",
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
fn ace_inspect_symbol_matches_the_bare_name_of_a_qualified_cpp_definition() {
    let scratch = cpp("cpp-symbol");

    let bare = scratch.ace(&[
        "inspect",
        "widget.cpp",
        "--level",
        "L2",
        "--symbol",
        "draw",
        "--quiet",
    ]);
    assert!(
        support::has_prefixed_range(&bare.stdout, "// function Widget::draw L"),
        "{}",
        bare.stdout
    );
    assert!(
        bare.stdout
            .contains("void Widget::draw(Renderer& r) const {"),
        "{}",
        bare.stdout
    );

    let qualified = scratch.ace(&[
        "inspect",
        "widget.cpp",
        "--level",
        "L2",
        "--symbol",
        "Widget::draw",
        "--quiet",
    ]);
    assert!(
        qualified
            .stdout
            .contains("void Widget::draw(Renderer& r) const {"),
        "{}",
        qualified.stdout
    );
}

#[test]
fn ace_refs_exact_links_cpp_declarations_to_out_of_line_definitions_without_self_usages() {
    let scratch = cpp("cpp-refs");

    let result = scratch.ace(&["refs", "draw", "--exact", "--quiet"]);
    let out = &result.stdout;
    // Definitions print one `file:line  signature` line each (no kind word).
    assert!(
        support::has_located(out, "widget.cpp", |rest| {
            rest.starts_with("function Widget::draw") || support::has_word(rest, "Widget::draw(")
        }),
        "{out}"
    );
    assert!(
        support::has_located(out, "widget.h", |rest| {
            rest.starts_with("method draw") || support::has_word(rest, "draw(")
        }),
        "{out}"
    );
    assert!(!out.contains("used in Widget::draw"), "{out}");
    assert!(
        out.contains(
            "Member references (1 in 1 file):
  widget.cpp
    36: "
        ),
        "{out}"
    );
    assert!(
        out.contains("w.draw(*(Renderer*)nullptr); }  [in fileLocal]"),
        "{out}"
    );

    let type_usage = scratch.ace(&["refs", "Widget", "--exact", "--quiet"]);
    assert!(
        type_usage.stdout.contains("ui::Widget w;") && type_usage.stdout.contains("[in fileLocal]"),
        "{}",
        type_usage.stdout
    );
}

#[test]
fn ace_search_exact_does_not_report_cpp_forward_declarations() {
    let scratch = cpp("cpp-forward");

    let result = scratch.ace(&["search", "Widget", "--exact", "--kinds", "class", "--quiet"]);
    let class_lines: Vec<&str> = result
        .stdout
        .lines()
        .filter(|line| {
            support::location_rest(line).is_some_and(|rest| support::has_word(rest, "class Widget"))
        })
        .collect();
    assert_eq!(class_lines.len(), 1, "{}", result.stdout);
    assert!(
        support::has_located(class_lines[0], "widget.h", |_| true),
        "{}",
        class_lines[0]
    );

    let forward = scratch.ace(&["search", "Renderer", "--exact", "--quiet"]);
    assert!(
        !forward.stdout.contains("class Renderer"),
        "{}",
        forward.stdout
    );
}

#[test]
fn ace_accepts_global_flags_before_the_command() {
    let scratch = cpp("cpp-global-flags");
    let root = scratch.root.to_string_lossy().into_owned();

    let result = scratch.ace(&["--quiet", "--root", &root, "stats"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stdout.contains("Files indexed: 2"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_strips_macros_from_ace_json_and_auto_seeded_defines_and_reindexes_when_the_list_changes() {
    let scratch = cpp("cpp-macros");
    scratch.write(
        "player.h",
        &[
            "#define Cpp11(x) x",
            "enum class Mode Cpp11(: int) { Off, On };",
            "class Player { public: long ApiCall Query(int x); };",
            "",
        ]
        .join("\n"),
    );

    // Seeded identity macro works without config.
    let before = scratch.ace(&["inspect", "player.h", "--level", "L0", "--quiet"]);
    assert!(
        before.stdout.contains("enum Mode -> { L2 Off, L2 On }"),
        "{}",
        before.stdout
    );
    assert!(!before.stdout.contains("method Query"), "{}", before.stdout);

    scratch.write(".ace.json", r#"{"ignoreMacros":["ApiCall"]}"#);

    let after = scratch.ace(&["inspect", "player.h", "--level", "L0", "--quiet"]);
    assert!(
        after.stdout.contains("class Player -> { L3 Query }"),
        "{}",
        after.stdout
    );

    let bad = scratch.ace(&["inspect", "player.h", "--quiet"]);
    assert_eq!(bad.code, Some(0));
}

#[test]
fn changing_an_auto_seeded_macro_invalidates_dependent_cached_files() {
    let scratch = cpp("cpp-macro-cache");
    scratch.write("compat.h", "#define Cpp11(x) x\n");
    scratch.write("consumer.h", "enum class Other Cpp11(: int) { A, B };\n");

    let before = scratch.ace(&["search", "Other", "--exact", "--kinds", "enum", "--quiet"]);
    assert_eq!(before.code, Some(0), "{}", before.stderr);
    assert!(
        before.stdout.contains("enum Other") || before.stdout.contains("enum class Other"),
        "{}",
        before.stdout
    );

    // This body is no longer an empty/identity compatibility macro. The macro snapshot must
    // change and force consumer.h to be reparsed without stripping.
    scratch.write("compat.h", "#define Cpp11(x) int x\n");
    let after = scratch.ace(&[
        "search", "Other", "--exact", "--kinds", "enum", "--json", "--quiet",
    ]);
    assert_eq!(after.code, Some(4), "{}", after.stderr);
    assert_eq!(after.json()["error"]["code"], "no_match");
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
