//! `ace search` text.

use super::{array, compact_symbol_line, field, push_more_line, push_outside_in};
use serde_json::Value;

pub(super) fn render_search(data: &Value, stats: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !data
        .get("nameMatched")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        lines.push(format!(
            "No symbol named \"{}\". Partial matches:",
            field(data, "query")
        ));
    }
    for result in array(data, "results") {
        lines.push(compact_symbol_line(result, ""));
    }
    push_more_line(&mut lines, stats);
    // Only present when an exact-name hit hid weaker matches.
    if let Some(trimmed) = stats.get("trimmed").and_then(Value::as_u64) {
        lines.push(format!(
            "({trimmed} weaker matches hidden because the name matched exactly; --all shows them)"
        ));
    }
    push_outside_in(&mut lines, stats);
    lines.join("\n")
}

#[cfg(test)]
mod tests {

    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

    #[test]
    fn search_text_with_and_without_name_matches() {
        let results = json!([
            {"file": "a.ts", "lineStart": 3, "kind": "function", "name": "foo", "signature": "function foo(): void", "exported": true},
            {"file": "b/c.ts", "lineStart": 10, "kind": "method", "name": "bar", "signature": "bar()", "exported": false}
        ]);
        let matched = envelope(
            "search",
            "/r",
            json!({"query": "foo", "nameMatched": true, "results": results}),
        );
        assert_eq!(
            render_text(&matched),
            "a.ts:3  export function foo(): void\nb/c.ts:10  bar()\n"
        );
        let partial = envelope(
            "search",
            "/r",
            json!({"query": "zed", "nameMatched": false, "results": results}),
        );
        assert!(
            render_text(&partial).starts_with("No symbol named \"zed\". Partial matches:\na.ts:3")
        );
    }
}
