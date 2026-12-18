//! `ace refs` ordering end to end.

mod support;

use support::Scratch;

// References tied on path, line and column used to come back in SQL row order: rows matched by
// name first, then rows matched only by source. They are now ordered by content, so any
// implementation (and any index layout) gives the same list.
#[test]
fn references_on_the_same_position_are_ordered_by_kind_name_source_and_context() {
    let scratch = Scratch::with_files(
        "refs-order",
        &[
            // `import zed from "./zed"` yields two import rows at 1:8: local name `zed` (matches
            // by name) and imported name `default` (matches only through its source "./zed").
            ("p/a.ts", "import zed from \"./zed\";\nzed();\n"),
            ("p/zed.ts", "export default function zed() {}\n"),
        ],
    );
    let root = scratch.root.to_string_lossy().into_owned();

    let result = scratch.ace(&["refs", "zed", "--json", "--quiet", "--root", &root]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let envelope = result.json();
    let imports: Vec<(String, u64, u64, String)> = envelope["data"]["imports"]
        .as_array()
        .expect("imports")
        .iter()
        .map(|entry| {
            (
                entry["file"].as_str().expect("file").to_string(),
                entry["line"].as_u64().expect("line"),
                entry["column"].as_u64().expect("column"),
                entry["name"].as_str().expect("name").to_string(),
            )
        })
        .collect();
    assert_eq!(
        imports,
        [
            ("p/a.ts".to_string(), 1, 8, "default".to_string()),
            ("p/a.ts".to_string(), 1, 8, "zed".to_string()),
        ]
    );
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
