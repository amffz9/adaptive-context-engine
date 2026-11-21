//! The shape of `ace` output (JSON envelopes, exit codes, quiet mode).

mod support;

use support::Scratch;

#[test]
fn ace_search_json_returns_a_structured_envelope() {
    let scratch = Scratch::with_files(
        "out-search",
        &[(
            "auth.ts",
            "export function refreshToken() { return 'x'; }\n",
        )],
    );

    let result = scratch.ace(&["search", "refresh", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let payload = result.json();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["command"], "search");
    assert_eq!(payload["data"]["query"], "refresh");
    let name = payload["data"]["results"][0]["name"]
        .as_str()
        .expect("name");
    assert!(name.contains("refreshToken"), "{name}");
    let command = payload["suggestions"][0]["command"]
        .as_str()
        .expect("command");
    assert!(
        command.contains("ace inspect auth.ts --symbol refreshToken"),
        "{command}"
    );
}

#[test]
fn ace_locate_json_returns_file_matches_with_inspect_suggestions() {
    let scratch = Scratch::with_files(
        "out-locate",
        &[("auth.ts", "export function refreshToken() {}\n")],
    );

    let result = scratch.ace(&["locate", "auth.ts", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let payload = result.json();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["command"], "locate");
    assert_eq!(payload["data"]["query"], "auth.ts");
    let first = &payload["data"]["results"][0];
    assert_eq!(first["file"], "auth.ts");
    let matched_on = first["matchedOn"][0].as_str().expect("matchedOn");
    assert!(
        matches!(matched_on, "exact-path" | "exact-basename"),
        "{matched_on}"
    );
    assert_eq!(first["suggestedCommand"], "ace inspect auth.ts");
    assert_eq!(payload["suggestions"][0]["command"], "ace inspect auth.ts");
}

#[test]
fn ace_query_json_returns_additive_relevance_fields() {
    let scratch = Scratch::with_files(
        "out-query",
        &[(
            "auth.ts",
            "/** refresh token flow for API sessions */\nexport function refreshTokenFlow() {}\n",
        )],
    );

    let result = scratch.ace(&["query", "refresh token flow", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let payload = result.json();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["command"], "query");
    let first = &payload["data"]["results"][0];
    assert_eq!(first["matchType"], "symbol");
    assert_eq!(first["primaryReason"], "name");
    assert_eq!(
        first["matchedTokens"],
        serde_json::json!(["refresh", "token", "flow"])
    );
    assert_eq!(first["matchedSemanticTokens"], 3);
    assert_eq!(first["totalSemanticTokens"], 3);
}

#[test]
fn ace_search_exact_json_reports_no_match_with_exit_code_4() {
    let scratch = Scratch::with_files(
        "out-search-nomatch",
        &[("widget.js", "export function mount() {}\n")],
    );

    let result = scratch.ace(&["search", "unmount", "--exact", "--json"]);
    assert_eq!(result.code, Some(4), "{}", result.stdout);
    let payload = result.json();
    assert_eq!(payload["ok"], false);
    assert_eq!(payload["error"]["code"], "no_match");
}

#[test]
fn ace_locate_exact_json_reports_no_match_with_exit_code_4() {
    let scratch = Scratch::with_files(
        "out-locate-nomatch",
        &[("widget.js", "export function mount() {}\n")],
    );

    let result = scratch.ace(&["locate", "widget", "--exact", "--json"]);
    assert_eq!(result.code, Some(4), "{}", result.stdout);
    let payload = result.json();
    assert_eq!(payload["ok"], false);
    assert_eq!(payload["command"], "locate");
    assert_eq!(payload["error"]["code"], "no_match");
}

#[test]
fn ace_query_rejects_conflicting_result_shape_flags() {
    let scratch = Scratch::with_files(
        "out-conflict",
        &[("widget.js", "export function mount() {}\n")],
    );

    let result = scratch.ace(&["query", "mount", "--symbols-only", "--files-only"]);
    assert_eq!(result.code, Some(2));
    assert!(
        result
            .stdout
            .contains("Use either --symbols-only or --files-only"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_quiet_suppresses_indexing_logs_on_stderr() {
    let scratch = Scratch::with_files(
        "out-quiet",
        &[("widget.js", "export function mount() {}\n")],
    );

    let result = scratch.ace(&["search", "mount", "--quiet"]);
    assert_eq!(result.code, Some(0), "{}", result.stdout);
    assert_eq!(result.stderr, "");
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
