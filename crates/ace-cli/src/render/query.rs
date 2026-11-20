//! `ace query` text.

use super::{array, field, js_str, truthy_str};
use ace_core::text::js_to_fixed;
use serde_json::Value;

/// Text for a `query` envelope: an optional `query "<q>" (<mode>)` header, then per result a head
/// line with the primary-reason label and coverage, and under `--explain` a line of matched tokens
/// and reasons.
pub(super) fn render_query(data: &Value) -> String {
    let explain = data.get("explain").and_then(Value::as_bool) == Some(true);
    let mut lines: Vec<String> = Vec::new();
    if explain && truthy_str(data, "mode").is_some() {
        lines.push(format!(
            "query \"{}\" ({})",
            field(data, "query"),
            field(data, "mode")
        ));
    }
    let strings = |value: &Value, key: &str| -> Vec<String> {
        array(value, key).iter().map(js_str).collect()
    };
    for result in array(data, "results") {
        let head = if truthy_str(result, "symbol").is_some() {
            format!(
                "{}:{}  {} {}",
                field(result, "file"),
                field(result, "line"),
                field(result, "kind"),
                field(result, "symbol")
            )
        } else {
            field(result, "file")
        };
        let reason = match truthy_str(result, "primaryReason") {
            Some("signature") => "sig",
            Some("reference") => "ref",
            Some(other) => other,
            None => "",
        };
        let total = result
            .get("totalSemanticTokens")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let coverage = match result.get("matchedSemanticTokens") {
            Some(matched) if total != 0.0 => {
                format!(
                    " {}/{}",
                    js_str(matched),
                    field(result, "totalSemanticTokens")
                )
            }
            _ => String::new(),
        };
        if reason.is_empty() {
            lines.push(head);
        } else {
            lines.push(format!("{head}  [{reason}{coverage}]"));
        }
        // The body line the query words were found on.
        if let Some(text) = truthy_str(result, "matchText") {
            lines.push(format!("    {}: {text}", field(result, "matchLine")));
        }
        if explain {
            let mut parts: Vec<String> = Vec::new();
            let matched = strings(result, "matchedTokens");
            if !matched.is_empty() {
                parts.push(format!("matched: {}", matched.join(", ")));
            }
            let reasons = strings(result, "reasons");
            if !reasons.is_empty() {
                parts.push(format!("reasons: {}", reasons.join(", ")));
            }
            if let Some(rank) = result.get("lexicalRank") {
                parts.push(format!("lexical rank: {}", js_str(rank)));
            }
            if let Some(rank) = result.get("denseRank") {
                parts.push(format!("dense rank: {}", js_str(rank)));
            }
            if let Some(similarity) = result.get("denseSimilarity").and_then(Value::as_f64) {
                parts.push(format!("dense sim: {}", js_to_fixed(similarity, 2)));
            }
            if !parts.is_empty() {
                lines.push(format!("  {}", parts.join("; ")));
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {

    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

    #[test]
    fn query_text_heads_labels_coverage_and_explain_lines() {
        let results = json!([
            {"file": "src/util/paths.ts", "score": 1136, "matchType": "file", "primaryReason": "path",
             "reasons": ["seed-path", "full-coverage", "path-token"], "matchedTokens": ["util", "paths"],
             "matchedSemanticTokens": 2, "totalSemanticTokens": 2},
            {"file": "lib/tuner.ts", "line": 3, "kind": "function", "symbol": "go", "matchType": "symbol",
             "primaryReason": "signature", "reasons": ["signature-token"], "matchedTokens": ["bitrate"],
             "matchedSemanticTokens": 1, "totalSemanticTokens": 1},
            {"file": "lib/x.ts", "matchType": "file", "primaryReason": "candidate", "reasons": ["seed-fts"],
             "matchedTokens": [], "matchedSemanticTokens": 1, "totalSemanticTokens": 0}
        ]);
        let plain = envelope(
            "query",
            "/r",
            json!({"query": "q", "explain": false, "mode": "lexical", "results": results}),
        );
        assert_eq!(
            render_text(&plain),
            "src/util/paths.ts  [path 2/2]\nlib/tuner.ts:3  function go  [sig 1/1]\nlib/x.ts  [candidate]\n"
        );
        let explained = envelope(
            "query",
            "/r",
            json!({"query": "q", "explain": true, "mode": "lexical", "results": results}),
        );
        assert_eq!(
            render_text(&explained),
            "query \"q\" (lexical)\nsrc/util/paths.ts  [path 2/2]\n  matched: util, paths; reasons: seed-path, full-coverage, path-token\nlib/tuner.ts:3  function go  [sig 1/1]\n  matched: bitrate; reasons: signature-token\nlib/x.ts  [candidate]\n  reasons: seed-fts\n"
        );
    }

    #[test]
    fn query_explain_prints_ranks_and_dense_sim_with_to_fixed() {
        // `0.125` checks round half up.
        let results = json!([
            {"file": "src/services/capture.ts", "line": 4, "kind": "method", "symbol": "start",
             "score": 299.9112260633847, "matchType": "symbol", "primaryReason": "dense",
             "reasons": ["dense"], "matchedTokens": [], "matchedSemanticTokens": 0,
             "totalSemanticTokens": 1, "denseRank": 1, "denseSimilarity": 0.29991122606338466},
            {"file": "src/app.ts", "score": 13.1, "matchType": "file", "primaryReason": "import",
             "reasons": ["seed-dense", "seed-import", "import-token"], "matchedTokens": ["capture"],
             "matchedSemanticTokens": 1, "totalSemanticTokens": 1, "lexicalScore": 900,
             "lexicalRank": 2},
            {"file": "a.ts", "line": 1, "kind": "function", "symbol": "f", "matchType": "symbol",
             "primaryReason": "dense", "reasons": ["dense"], "matchedTokens": [],
             "matchedSemanticTokens": 0, "totalSemanticTokens": 1, "denseRank": 3,
             "denseSimilarity": 0.125},
            {"file": "b.ts", "line": 2, "kind": "function", "symbol": "g", "matchType": "symbol",
             "primaryReason": "dense", "reasons": ["dense"], "matchedTokens": [],
             "matchedSemanticTokens": 0, "totalSemanticTokens": 1, "denseRank": 4,
             "denseSimilarity": -0.001}
        ]);
        let data =
            json!({"query": "capture", "explain": true, "mode": "dense", "results": results});
        assert_eq!(
            render_text(&envelope("query", "/r", data)),
            "query \"capture\" (dense)\n\
             src/services/capture.ts:4  method start  [dense 0/1]\n\
             \x20 reasons: dense; dense rank: 1; dense sim: 0.30\n\
             src/app.ts  [import 1/1]\n\
             \x20 matched: capture; reasons: seed-dense, seed-import, import-token; lexical rank: 2\n\
             a.ts:1  function f  [dense 0/1]\n\
             \x20 reasons: dense; dense rank: 3; dense sim: 0.13\n\
             b.ts:2  function g  [dense 0/1]\n\
             \x20 reasons: dense; dense rank: 4; dense sim: -0.00\n"
        );
    }
}
