//! Regression tests for a batch of bug fixes:
//!   1. Flag parsing: boolean flags never consume the next token; value flags accept
//!      `--flag value` or `--flag=value`; missing/unknown flags error out.
//!   2. Stale-mtime reindex: files whose content changed but whose mtime was set into the past are
//!      now re-parsed.
//!   3. Level validation accepts lowercase and rejects out-of-range levels.
//!   4. Kinds validation lists valid kinds on error.
//!   5. Search coverage: a lone signature-token hit no longer satisfies a multi-token query.
//!   6. Inspect error codes: not_found vs unsupported.

mod support;

use std::time::{Duration, SystemTime};
use support::Scratch;

const MOUNT: &str = "export function mount() {}\n";

fn widget(name: &str) -> Scratch {
    Scratch::with_files(name, &[("widget.ts", MOUNT)])
}

#[test]
fn ace_ls_tree_dir_scopes_output_to_dir_even_with_the_boolean_flag_first() {
    let scratch = Scratch::with_files(
        "reg-ls-tree",
        &[
            ("src/a.ts", "export function a() {}\n"),
            ("src/nested/b.ts", "export function b() {}\n"),
            ("other/c.ts", "export function c() {}\n"),
        ],
    );

    let result = scratch.ace(&["ls", "--tree", "src"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let out = &result.stdout;
    assert!(out.contains("a.ts"), "{out}");
    assert!(out.contains("nested/"), "{out}");
    assert!(out.contains("b.ts"), "{out}");
    assert!(!out.contains("c.ts"), "{out}");
    assert!(!out.lines().any(|line| line.starts_with("other")), "{out}");
}

#[test]
fn ace_search_exact_name_treats_name_as_the_query_not_a_value_for_exact() {
    let scratch = widget("reg-exact");

    let result = scratch.ace(&["search", "--exact", "mount"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        support::has_located(&result.stdout, "widget.ts", |_| true),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("function mount"),
        "{}",
        result.stdout
    );
}

#[test]
fn value_flags_accept_flag_equals_value_syntax() {
    let scratch = widget("reg-equals");

    let result = scratch.ace(&["inspect", "widget.ts", "--level=L0"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stdout.contains("function mount"),
        "{}",
        result.stdout
    );
}

#[test]
fn a_value_flag_with_no_value_end_of_args_exits_2_with_missing_value_message() {
    let scratch = Scratch::new("reg-missing-end");

    let result = scratch.ace(&["search", "foo", "--kinds"]);
    assert_eq!(result.code, Some(2));
    assert!(
        result.both().contains("Missing value for --kinds"),
        "{}",
        result.both()
    );
}

#[test]
fn a_value_flag_followed_by_another_flag_exits_2_with_missing_value_message() {
    let scratch = Scratch::new("reg-missing-flag");

    let result = scratch.ace(&["search", "foo", "--kinds", "--json"]);
    assert_eq!(result.code, Some(2));
    assert!(
        result.both().contains("Missing value for --kinds"),
        "{}",
        result.both()
    );
}

#[test]
fn unknown_flags_exit_2_with_unknown_flag_message() {
    let scratch = Scratch::new("reg-unknown");

    let result = scratch.ace(&["search", "foo", "--bogus"]);
    assert_eq!(result.code, Some(2));
    assert!(
        result.both().contains("Unknown flag: --bogus"),
        "{}",
        result.both()
    );
}

#[test]
fn unknown_flags_with_json_still_emit_a_valid_json_error_envelope_on_stdout() {
    let scratch = Scratch::new("reg-unknown-json");

    let result = scratch.ace(&["search", "foo", "--bogus", "--json"]);
    assert_eq!(result.code, Some(2));
    let parsed = result.json();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["code"], "usage");
    let message = parsed["error"]["message"].as_str().expect("message");
    assert!(message.contains("Unknown flag: --bogus"), "{message}");
}

#[test]
fn tree_false_behaves_as_if_tree_was_absent() {
    let scratch = Scratch::with_files(
        "reg-tree-false",
        &[("src/a.ts", "export function a() {}\n")],
    );

    let tree_false = scratch.ace(&["ls", "src", "--tree=false"]);
    let flat = scratch.ace(&["ls", "src"]);
    assert_eq!(tree_false.code, Some(0), "{}", tree_false.stderr);
    assert_eq!(tree_false.stdout, flat.stdout);
}

#[test]
fn stale_mtime_reindex_content_change_with_a_backdated_mtime_is_still_picked_up() {
    let scratch = Scratch::with_files(
        "reg-stale-mtime",
        &[("widget.ts", "export function alphaOriginal() {}\n")],
    );

    // First run indexes the file.
    let initial = scratch.ace(&["search", "alphaOriginal"]);
    assert!(
        initial.stdout.contains("function alphaOriginal"),
        "{}",
        initial.stdout
    );

    // Modify content and set mtime into the past so a naive mtime-only check would consider the
    // file unchanged.
    scratch.write("widget.ts", "export function alphaRenamed() {}\n");
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_836_800); // 2020-01-01T00:00:00Z
    scratch.set_mtime("widget.ts", past);

    let renamed = scratch.ace(&["search", "alphaRenamed"]);
    assert_eq!(renamed.code, Some(0), "{}", renamed.stdout);
    assert!(
        renamed.stdout.contains("function alphaRenamed"),
        "{}",
        renamed.stdout
    );
}

#[test]
fn level_l0_lowercase_works_and_returns_l0_output() {
    let scratch = widget("reg-lowercase");

    let result = scratch.ace(&["inspect", "widget.ts", "--level", "l0"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stdout.contains("function mount"),
        "{}",
        result.stdout
    );
}

#[test]
fn level_l9_exits_2_with_a_usage_error_mentioning_l0_l3() {
    let scratch = widget("reg-level-l9");

    let result = scratch.ace(&["inspect", "widget.ts", "--level", "L9"]);
    assert_eq!(result.code, Some(2));
    let output = result.both();
    assert!(output.contains("L0"), "{output}");
    assert!(output.contains("L3"), "{output}");
}

#[test]
fn kinds_funtcion_exits_2_and_lists_valid_kinds() {
    let scratch = widget("reg-kinds");

    let result = scratch.ace(&["search", "mount", "--kinds", "funtcion"]);
    assert_eq!(result.code, Some(2));
    assert!(
        result.both().contains("function, class, method"),
        "{}",
        result.both()
    );
}

#[test]
fn search_coverage_a_lone_signature_token_hit_no_longer_satisfies_a_two_token_query() {
    let scratch = Scratch::with_files(
        "reg-coverage",
        &[(
            "widget.ts",
            "export function alphaOne() {}\nexport function alphaFinal() {}\n",
        )],
    );

    let missing = scratch.ace(&["search", "alphaTwo"]);
    assert_eq!(missing.code, Some(3), "{}", missing.stdout);
    assert!(
        !missing.stdout.contains("alphaOne") && !missing.stdout.contains("alphaFinal"),
        "{}",
        missing.stdout
    );

    let found = scratch.ace(&["search", "alphaOne"]);
    assert_eq!(found.code, Some(0), "{}", found.stdout);
    assert!(
        found.stdout.contains("function alphaOne"),
        "{}",
        found.stdout
    );
}

#[test]
fn ace_inspect_on_a_missing_file_exits_3_with_error_code_not_found() {
    let scratch = Scratch::new("reg-not-found");

    let result = scratch.ace(&["inspect", "does-not-exist.ts", "--json"]);
    assert_eq!(result.code, Some(3), "{}", result.stdout);
    let parsed = result.json();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["code"], "not_found");
}

#[test]
fn ace_inspect_on_an_unsupported_file_extension_exits_3_with_error_code_unsupported() {
    let scratch = Scratch::with_files("reg-unsupported", &[("notes.txt", "just some text\n")]);

    let result = scratch.ace(&["inspect", "notes.txt", "--json"]);
    assert_eq!(result.code, Some(3), "{}", result.stdout);
    let parsed = result.json();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["code"], "unsupported");
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
