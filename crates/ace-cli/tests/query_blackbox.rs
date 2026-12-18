//! `ace query` end to end on small projects.

mod support;

use support::Scratch;

const AUTH_FLOW: &str =
    "/** refresh token flow for API sessions */\nexport function refreshTokenFlow() {}\n";

/// True for the score tag of a query line: `[<lowercase word> <n>/<n>]`.
fn is_score_tag(tag: &str) -> bool {
    let Some(inner) = tag
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    let Some((word, ratio)) = inner.split_once(' ') else {
        return false;
    };
    let Some((matched, total)) = ratio.split_once('/') else {
        return false;
    };
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    !word.is_empty()
        && word.chars().all(|c| c.is_ascii_lowercase())
        && digits(matched)
        && digits(total)
}

/// The text after `prefix` and at least one whitespace character, if `line` has that shape.
fn after_whitespace<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(prefix)?;
    let trimmed = rest.trim_start();
    (trimmed.len() < rest.len()).then_some(trimmed)
}

/// True when `line` is `<head><whitespace><score tag>`.
fn is_line_with_tag(line: &str, head: &str) -> bool {
    after_whitespace(line, head).is_some_and(is_score_tag)
}

/// True when `line` is `<head><whitespace>[`, the start of a file line.
fn is_file_line(line: &str, head: &str) -> bool {
    after_whitespace(line, head).is_some_and(|rest| rest.starts_with('['))
}

#[test]
fn ace_query_finds_likely_symbols_from_natural_language() {
    let scratch = Scratch::with_files(
        "query-nl",
        &[
            (
                "auth.ts",
                "/** refresh token flow for API sessions */\nexport function refreshTokenFlow() {\n  return 'ok';\n}\n",
            ),
            ("view.ts", "export function renderHome() {}\n"),
        ],
    );

    let result = scratch.ace(&["query", "refresh token flow"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stdout.lines().any(|line| {
            after_whitespace(line, "auth.ts:2")
                .is_some_and(|rest| rest.starts_with("function refreshTokenFlow"))
        }),
        "{}",
        result.stdout
    );
    assert!(
        !result.stdout.contains("refreshTokenFlow()"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_query_exact_json_can_target_an_exact_symbol() {
    let scratch = Scratch::with_files(
        "query-exact",
        &[("auth.ts", "export function refreshTokenFlow() {}\n")],
    );

    let result = scratch.ace(&["query", "refreshTokenFlow", "--exact", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let payload = result.json();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["command"], "query");
    assert_eq!(payload["data"]["results"][0]["symbol"], "refreshTokenFlow");
}

/// `auth.ts:2<whitespace>function refreshTokenFlow<whitespace><score tag>`.
fn is_symbol_line(line: &str) -> bool {
    after_whitespace(line, "auth.ts:2")
        .and_then(|rest| after_whitespace(rest, "function refreshTokenFlow"))
        .is_some_and(is_score_tag)
}

#[test]
fn ace_query_ignores_stopword_only_matches_and_keeps_output_terse() {
    let scratch = Scratch::with_files(
        "query-stopword",
        &[
            ("auth.ts", AUTH_FLOW),
            ("and.ts", "export function andOperator() {}\n"),
        ],
    );

    let result = scratch.ace(&["query", "refresh token flow and"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let lines = result.stdout.trim().split('\n').collect::<Vec<_>>();
    assert!(is_symbol_line(lines[0]), "{}", result.stdout);
    assert_eq!(lines.len(), 1, "{}", result.stdout);
}

#[test]
fn ace_query_defaults_to_five_results_but_respects_an_explicit_max() {
    let scratch = Scratch::new("query-max");
    for index in 0..7 {
        scratch.write(
            &format!("alpha-{index}.ts"),
            &format!("export function alphaThing{index}() {{}}\n"),
        );
    }

    let default = scratch.ace(&["query", "alpha"]);
    assert_eq!(default.code, Some(0), "{}", default.stderr);
    assert_eq!(default.stdout.trim().split('\n').count(), 5);

    let expanded = scratch.ace(&["query", "alpha", "--max", "6"]);
    assert_eq!(expanded.code, Some(0), "{}", expanded.stderr);
    assert_eq!(expanded.stdout.trim().split('\n').count(), 6);
}

#[test]
fn ace_query_supports_symbols_only_files_only_kinds_and_explain() {
    let scratch = Scratch::with_files(
        "query-modes",
        &[(
            "auth.ts",
            "export const TOKEN_CACHE = 1;\n/** refresh token flow */\nexport function refreshTokenFlow() {}\n",
        )],
    );

    let symbols_only = scratch.ace(&["query", "refresh token flow", "--symbols-only"]);
    assert_eq!(symbols_only.code, Some(0), "{}", symbols_only.stderr);
    assert!(symbols_only.stdout.contains("function refreshTokenFlow"));
    assert!(
        !symbols_only
            .stdout
            .lines()
            .any(|line| is_file_line(line, "auth.ts")),
        "{}",
        symbols_only.stdout
    );

    let files_only = scratch.ace(&["query", "refresh token flow", "--files-only"]);
    assert_eq!(files_only.code, Some(0), "{}", files_only.stderr);
    assert!(
        files_only
            .stdout
            .lines()
            .any(|line| is_line_with_tag(line, "auth.ts")),
        "{}",
        files_only.stdout
    );
    assert!(!files_only.stdout.contains("function refreshTokenFlow"));

    let constants_only = scratch.ace(&["query", "token", "--symbols-only", "--kinds", "constant"]);
    assert_eq!(constants_only.code, Some(0), "{}", constants_only.stderr);
    assert!(constants_only.stdout.contains("constant TOKEN_CACHE"));
    assert!(!constants_only.stdout.contains("function refreshTokenFlow"));

    let explain = scratch.ace(&["query", "refresh token flow", "--explain"]);
    assert_eq!(explain.code, Some(0), "{}", explain.stderr);
    assert!(
        explain.stdout.contains("matched: refresh, token, flow"),
        "{}",
        explain.stdout
    );
    assert!(explain.stdout.contains("reasons: "), "{}", explain.stdout);
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
