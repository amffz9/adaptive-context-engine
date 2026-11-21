//! `ace refs` match semantics and single-file refresh end to end.

mod support;

use serde_json::json;
use support::Scratch;

#[test]
fn ace_refs_declares_name_based_candidate_semantics_in_text_and_json() {
    let scratch = Scratch::with_files(
        "review-refs",
        &[
            (
                "source.ts",
                "export function probeTarget(value: number) { return value; }\n",
            ),
            (
                "consumer.ts",
                &[
                    "import { probeTarget as aliased } from \"./source\";",
                    "const direct = probeTarget(3);",
                    "function unrelated(probeTarget: (n: number) => number) { return probeTarget(4); }",
                    "const object = { probeTarget() { return 5; } };",
                    "object.probeTarget();",
                    "aliased(6);",
                    "",
                ]
                .join("\n"),
            ),
        ],
    );

    let text = scratch.ace(&["refs", "probeTarget", "--exact", "--quiet"]);
    assert_eq!(text.code, Some(0), "{}", text.stderr);
    assert!(
        text.stdout
            .starts_with("Name-based reference candidates (binding identity is not resolved)."),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("Member references (")
            && text.stdout.contains("5: object.probeTarget();"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout
            .contains("return probeTarget(4); }  [in unrelated]"),
        "{}",
        text.stdout
    );

    let result = scratch.ace(&["refs", "probeTarget", "--exact", "--json", "--quiet"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let envelope = result.json();
    assert_eq!(
        envelope["data"]["matchSemantics"],
        json!({
            "kind": "name-based-candidates",
            "bindingResolution": false,
            "caseSensitive": false,
            "qualifiedNameMatching": "full-or-last-segment",
        })
    );
    assert_eq!(envelope["warnings"], json!([]));
    assert!(has_entry(
        &envelope["data"]["members"],
        "name",
        "probeTarget"
    ));
    assert!(has_entry(
        &envelope["data"]["usages"],
        "contextSymbol",
        "unrelated"
    ));

    let alias = scratch.ace(&["refs", "aliased", "--exact", "--json", "--quiet"]);
    assert_eq!(alias.code, Some(0), "{}", alias.stderr);
    let alias = alias.json();
    assert_eq!(
        alias["data"]["matchSemantics"]["kind"],
        "name-based-candidates"
    );
    assert!(has_entry(&alias["data"]["imports"], "name", "aliased"));
}

fn has_entry(list: &serde_json::Value, key: &str, wanted: &str) -> bool {
    list.as_array()
        .expect("array")
        .iter()
        .any(|entry| entry[key] == wanted)
}

#[test]
fn explicit_ordinary_file_inspect_refreshes_only_the_requested_file() {
    let scratch = Scratch::with_files(
        "review-inspect",
        &[
            ("target.ts", "export function alphaTarget() {}\n"),
            ("other.ts", "export function beforeOther() {}\n"),
        ],
    );

    let initial = scratch.ace(&["stats", "--quiet"]);
    assert_eq!(initial.code, Some(0), "{}", initial.stderr);

    let original_mtime = scratch.mtime("target.ts");
    scratch.write("target.ts", "export function omegaTarget() {}\n");
    scratch.set_mtime("target.ts", original_mtime);
    scratch.write("other.ts", "export function afterOther() {}\n");

    let inspected = scratch.ace(&["inspect", "target.ts", "--level", "L0", "--quiet"]);
    assert_eq!(inspected.code, Some(0), "{}", inspected.stderr);
    assert!(
        inspected.stdout.contains("omegaTarget"),
        "{}",
        inspected.stdout
    );
    assert!(
        !inspected.stdout.contains("alphaTarget"),
        "{}",
        inspected.stdout
    );

    // That unrelated cached files stay untouched is a storage property: it is checked by the
    // store tests of the engine, not through the binary.
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
