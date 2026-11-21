//! Searches agents actually ran against a real PHP/JS codebase, reduced to fixtures; each case
//! once sent an agent back to grep.

mod support;

use serde_json::{Value, json};
use support::Scratch;

/// Runs `ace <args> --json --quiet` and returns the exit code and the parsed envelope.
fn ace_json(scratch: &Scratch, args: &[&str]) -> (Option<i32>, Value) {
    let mut full = args.to_vec();
    full.extend(["--json", "--quiet"]);
    let result = scratch.ace(&full);
    assert!(
        !result.stdout.is_empty(),
        "no output for {args:?}: {}",
        result.stderr
    );
    (result.code, result.json())
}

fn indexed_files(scratch: &Scratch) -> String {
    let (_, body) = ace_json(scratch, &["ls", "--tree"]);
    serde_json::to_string(&body["data"]).expect("serialise")
}

fn first(body: &Value) -> &Value {
    &body["data"]["results"][0]
}

#[test]
fn generated_and_minified_files_are_not_indexed() {
    let minified_line = format!("var a=1;{}\n", "function f(){return 1};".repeat(250));
    let huge = minified_line.repeat(3);
    let scratch = Scratch::with_files(
        "agent-minified",
        &[
            ("src/app.js", "export function appMain() { return 1; }\n"),
            ("src/vendor.min.js", "function vendorMin(){return 1}\n"),
            ("src/style.min.css", ".vendor-min { color: red; }\n"),
            (
                "src/editor.bundle.js",
                "var Editor=(()=>{function bundled(){}return{bundled}})();\n",
            ),
            ("src/huge.js", &huge),
        ],
    );

    let listing = indexed_files(&scratch);
    assert!(listing.contains("app.js"), "{listing}");
    for skipped in [
        "vendor.min.js",
        "style.min.css",
        "editor.bundle.js",
        "huge.js",
    ] {
        assert!(!listing.contains(skipped), "{skipped} in {listing}");
    }
    let (code, _) = ace_json(&scratch, &["search", "vendorMin"]);
    assert_eq!(code, Some(3));
}

#[test]
fn a_hand_written_file_with_one_long_line_is_still_indexed() {
    let body = (0..40)
        .map(|i| format!("export function helper{i}() {{ return {i}; }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!("export const TABLE = \"{}\";\n{body}\n", "x".repeat(5000));
    let scratch = Scratch::with_files("agent-long-line", &[("src/data.js", &text)]);

    let (code, result) = ace_json(&scratch, &["search", "helper7", "--exact"]);
    assert_eq!(code, Some(0));
    assert_eq!(first(&result)["name"], "helper7");
}

#[test]
fn signatures_of_large_values_are_capped_but_the_body_stays_inspectable() {
    let inner = (0..50)
        .map(|i| format!("  function part{i}() {{ return {i}; }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let text =
        format!("var Big = (function () {{\n{inner}\n  return {{ part0: part0 }};\n}})();\n");
    let scratch = Scratch::with_files("agent-big-value", &[("src/big.js", &text)]);

    let (_, search) = ace_json(&scratch, &["search", "Big", "--exact"]);
    let signature = first(&search)["signature"].as_str().expect("signature");
    let length = signature.chars().count();
    assert!(length <= 202, "signature is {length} chars");
    assert!(
        signature.starts_with("var Big = (function () {"),
        "{signature}"
    );
    assert!(signature.ends_with('…'), "{signature}");

    let inspect = scratch.ace(&[
        "inspect",
        "src/big.js",
        "--level",
        "L2",
        "--symbol",
        "Big",
        "--quiet",
    ]);
    assert_eq!(inspect.code, Some(0), "{}", inspect.stderr);
    assert!(
        inspect.stdout.contains("function part49()"),
        "{}",
        inspect.stdout
    );
}

#[test]
fn long_parameter_lists_keep_their_full_signature() {
    let params = (0..20)
        .map(|i| format!("string $parameterNumber{i} = ''"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "<?php\nclass Component {{\n    public static function Card({params}): string {{ return ''; }}\n}}\n"
    );
    let scratch = Scratch::with_files("agent-long-params", &[("src/Component.php", &text)]);

    let (_, body) = ace_json(&scratch, &["search", "Card", "--exact"]);
    let signature = first(&body)["signature"].as_str().expect("signature");
    assert!(
        signature.ends_with("$parameterNumber19 = ''): string"),
        "{signature}"
    );
}

#[test]
fn a_search_with_no_name_match_says_so_before_the_partial_matches() {
    let text = [
        "<?php",
        "",
        "/** Paginate a query. */",
        "function pm_paginate($query, $bindings, $tiebreaker_column) { return []; }",
        "",
        "/** Mark the query row as tracked. */",
        "function markRow($queryRow, $trackId) { return 1; }",
        "",
    ]
    .join("\n");
    let scratch = Scratch::with_files("agent-partial", &[("src/pm.php", &text)]);

    // "$tQ" splits into "$t" and "q"; neither is a whole word in pm_paginate.
    let none = scratch.ace(&["search", "$tQ", "--quiet"]);
    assert_eq!(none.code, Some(3), "{}", none.stdout);

    let partial = scratch.ace(&["search", "query tracked", "--quiet"]);
    assert_eq!(partial.code, Some(0), "{}", partial.stderr);
    assert!(
        partial
            .stdout
            .starts_with("No symbol named \"query tracked\". Partial matches:\n"),
        "{}",
        partial.stdout
    );
    assert!(
        partial.stdout.contains("function markRow"),
        "{}",
        partial.stdout
    );
    let (_, body) = ace_json(&scratch, &["search", "query tracked"]);
    assert_eq!(body["data"]["nameMatched"], false);
    assert_eq!(first(&body)["nameMatch"], false);
}

#[test]
fn a_search_that_matches_a_name_has_no_partial_match_header() {
    let scratch = Scratch::with_files(
        "agent-name-match",
        &[(
            "src/rows.js",
            "export function rowStatus(row) { return row.status; }\n",
        )],
    );

    let found = scratch.ace(&["search", "rowStatus", "--quiet"]);
    assert_eq!(found.code, Some(0), "{}", found.stderr);
    assert!(
        !found.stdout.contains("No symbol named"),
        "{}",
        found.stdout
    );
    let (_, body) = ace_json(&scratch, &["search", "rowStat"]);
    assert_eq!(body["data"]["nameMatched"], true);
    assert_eq!(first(&body)["nameMatch"], true);
}

#[test]
fn short_query_words_match_whole_words_longer_ones_may_prefix() {
    let text = [
        "<?php",
        "function runQuery($query) { return 1; }",
        "",
        "/** Split a script into statements. */",
        "function splitBatches($sql) { return []; }",
        "",
    ]
    .join("\n");
    let scratch = Scratch::with_files("agent-short-words", &[("src/db.php", &text)]);

    // Before, "q" matched inside "$query" and "run" in the signature: a hit.
    let (short_word, _) = ace_json(&scratch, &["search", "q run"]);
    assert_eq!(short_word, Some(3), "q is not a word anywhere");
    let (_, prefix) = ace_json(&scratch, &["search", "split statement"]);
    assert_eq!(first(&prefix)["name"], "splitBatches");
}

#[test]
fn php_traits_and_their_members_are_indexed() {
    let trait_file = [
        "<?php",
        "namespace COC\\DB;",
        "",
        "trait DBMethods",
        "{",
        "    protected static function db_fetchAll($query, $bindings = []) { return []; }",
        "    public $connection;",
        "}",
        "",
    ]
    .join("\n");
    let scratch = Scratch::with_files(
        "agent-traits",
        &[
            ("src/DB/DBMethods.php", &trait_file),
            (
                "src/Report.php",
                "<?php\nfunction fetchReport() { return []; }\n",
            ),
        ],
    );

    let (_, trait_hit) = ace_json(&scratch, &["search", "DBMethods", "--exact"]);
    assert_eq!(first(&trait_hit)["kind"], "trait");
    let (_, method) = ace_json(&scratch, &["search", "db_fetchAll"]);
    assert_eq!(first(&method)["name"], "db_fetchAll");
    assert_eq!(first(&method)["file"], "src/DB/DBMethods.php");
    let (_, property) = ace_json(&scratch, &["search", "connection", "--kinds", "property"]);
    assert_eq!(first(&property)["name"], "$connection");
}

#[test]
fn chained_prototype_assignments_index_every_link() {
    let text = [
        "Document.prototype.$tQ = HTMLElement.prototype.$tQ = HTMLElement.prototype.templateQuery = function (selector) {",
        "  return this.querySelector(selector);",
        "};",
        "",
        "Element.prototype.$empty = function () {",
        "  this.replaceChildren();",
        "};",
        "",
    ]
    .join("\n");
    let scratch = Scratch::with_files("agent-chained", &[("src/dom.js", &text)]);

    let (_, chained) = ace_json(&scratch, &["search", "$tQ", "--exact"]);
    let results = chained["data"]["results"].as_array().expect("results");
    let owners: Vec<Value> = results
        .iter()
        .map(|result| {
            if result["signature"]
                .as_str()
                .expect("signature")
                .chars()
                .count()
                < 120
            {
                result["lineStart"].clone()
            } else {
                Value::Bool(false)
            }
        })
        .collect();
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(owners, [json!(1), json!(1)]);
    let signature = results[0]["signature"].as_str().expect("signature");
    assert!(signature.ends_with("= function (selector)"), "{signature}");
    let (_, alias) = ace_json(&scratch, &["search", "templateQuery", "--exact"]);
    assert_eq!(first(&alias)["kind"], "method");

    let outline = scratch.ace(&["inspect", "src/dom.js", "--level", "L0", "--quiet"]);
    assert!(
        outline.stdout.contains("$empty"),
        "a plain prototype assignment still works: {}",
        outline.stdout
    );
}

const COMPONENT_PHP: &str = "<?php\nnamespace COC\\UI;\n\nclass Component\n{\n    public static function Select(string $name, array $options): string { return ''; }\n    public static function Field(string $name): string { return ''; }\n}\n";
const PICKER_PHP: &str =
    "<?php\nclass Picker\n{\n    public static function Select(): string { return ''; }\n}\n";
const SEARCH_JS: &str = "/** Marks the selected row and keeps the selection in the component state. */\nexport function markSelected(id) { return id; }\n";

fn component_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("src/Component.php", COMPONENT_PHP),
        ("src/Picker.php", PICKER_PHP),
        ("src/search.js", SEARCH_JS),
    ]
}

#[test]
fn qualified_names_rank_the_owners_member_first() {
    let scratch = Scratch::with_files("agent-qualified", &component_files());

    for query in [
        "Component::Select",
        "Component.Select",
        "Component->Select",
        "COC\\UI\\Component::Select",
    ] {
        let (_, body) = ace_json(&scratch, &["search", query]);
        let top = first(&body);
        let label = format!(
            "{}:{}",
            top["file"].as_str().expect("file"),
            top["name"].as_str().expect("name")
        );
        assert_eq!(label, "src/Component.php:Select", "{query}");
        assert_eq!(body["data"]["nameMatched"], true, "{query}");
    }
}

#[test]
fn a_leading_declaration_keyword_filters_by_kind() {
    let asset = "<?php\nnamespace App\\Models;\n\nclass Asset\n{\n    public static function search(): array { return []; }\n}\n";
    let mut files = component_files();
    files.extend([
        ("src/Asset.php", asset),
        (
            "src/assets.js",
            "/** List each asset class. */\nexport function assetList() { return []; }\n",
        ),
        (
            "src/DBMethods.php",
            "<?php\ntrait DBMethods\n{\n    protected static function db_fetchAll($query) { return []; }\n}\n",
        ),
    ]);
    let scratch = Scratch::with_files("agent-keyword", &files);

    let (_, as_class) = ace_json(&scratch, &["search", "class Asset"]);
    assert_eq!(first(&as_class)["name"], "Asset");
    let results = as_class["data"]["results"].as_array().expect("results");
    assert!(
        results.iter().all(|result| result["kind"] == "class"),
        "{results:?}"
    );

    let (_, as_function) = ace_json(&scratch, &["search", "function db_fetchAll"]);
    assert_eq!(first(&as_function)["name"], "db_fetchAll");

    let (_, namespaced) = ace_json(&scratch, &["search", "App\\Models\\Asset"]);
    assert_eq!(first(&namespaced)["name"], "Asset");
    assert_eq!(first(&namespaced)["kind"], "class");
}

#[test]
fn keyword_and_qualified_forms_fall_back_to_plain_search_when_nothing_matches() {
    let scratch = Scratch::with_files(
        "agent-fallback",
        &[(
            "src/dialog.js",
            "export function openDialog() { return 1; }\n",
        )],
    );

    let (_, body) = ace_json(&scratch, &["search", "function openDialo"]);
    assert_eq!(first(&body)["name"], "openDialog");
}

#[test]
fn definitions_inside_if_guards_are_indexed_their_locals_are_not() {
    let dom = [
        "if (!HTMLElement.prototype.templateQuery) {",
        "    Document.prototype.$tQ =",
        "        HTMLElement.prototype.$tQ =",
        "            HTMLElement.prototype.templateQuery = function (selector: string) {",
        "                return this.querySelector(selector);",
        "            };",
        "} else {",
        "    function fallbackQuery() {}",
        "}",
        "if (ready) { const guardedLocal = 2; }",
        "",
    ]
    .join("\n");
    let scratch = Scratch::with_files(
        "agent-guards",
        &[
            ("src/dom.ts", &dom),
            (
                "src/helpers.php",
                "<?php\nif (!function_exists('hsc')) {\n    function hsc($value) { return $value; }\n}\n",
            ),
        ],
    );

    for name in ["$tQ", "templateQuery", "fallbackQuery", "hsc"] {
        let (code, body) = ace_json(&scratch, &["search", name, "--exact"]);
        assert_eq!(code, Some(0), "{name}");
        assert_eq!(first(&body)["name"], name);
    }
    let (code, _) = ace_json(&scratch, &["search", "guardedLocal", "--exact"]);
    assert_eq!(code, Some(4));
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
