//! `ace stats` text.

use super::{array, field};
use serde_json::Value;

pub(super) fn render_stats(data: &Value) -> String {
    let vectors = data.get("vectors").filter(|value| !value.is_null());
    let embedded = vectors
        .and_then(|v| v.get("embedded"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let has_model = vectors
        .and_then(|v| v.get("model"))
        .is_some_and(|model| !model.is_null());
    let vector_line = match vectors {
        Some(vectors) if has_model && embedded > 0.0 => format!(
            "Vectors: {}/{} symbols ({}, {}, dim {})",
            field(vectors, "embedded"),
            field(vectors, "total"),
            field(vectors, "model"),
            vectors.get("dtype").and_then(Value::as_str).unwrap_or("q8"),
            field(vectors, "dim")
        ),
        _ => "Vectors: none (run \"ace embed\")".to_string(),
    };
    let mut lines = vec![
        format!("Project: {}", field(data, "project")),
        format!("Files indexed: {}", field(data, "indexedFiles")),
        format!("Total symbols: {}", field(data, "totalSymbols")),
        vector_line,
        "Token estimates:".to_string(),
        format!(
            "  Full reads (L3): ~{} tokens",
            field(data, "fullReadTokens")
        ),
        format!(
            "  Signatures (L1): ~{} tokens",
            field(data, "signatureTokens")
        ),
        format!("  Savings at L1:   ~{}%", field(data, "savingsPct")),
        "Languages:".to_string(),
    ];
    for language in array(data, "languages") {
        lines.push(format!(
            "  .{}: {} files",
            field(language, "extension"),
            field(language, "files")
        ));
    }
    lines.push(format!(
        "Other files (no symbols): {} files, ~{} tokens",
        field(data, "rawFiles"),
        field(data, "rawFileTokens")
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {

    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

    #[test]
    fn stats_text_without_vectors() {
        let data = json!({
            "project": "demo", "indexedFiles": 3, "totalSymbols": 12,
            "fullReadTokens": 400, "signatureTokens": 100, "savingsPct": 75.0,
            "languages": [{"extension": "ts", "files": 2}, {"extension": "py", "files": 1}],
            "parsedFiles": 3, "rawFiles": 0, "rawFileTokens": 0,
            "vectors": {"model": null, "dim": null, "embedded": 0, "total": 12}
        });
        assert_eq!(
            render_text(&envelope("stats", "/r", data)),
            "Project: demo\nFiles indexed: 3\nTotal symbols: 12\nVectors: none (run \"ace embed\")\nToken estimates:\n  Full reads (L3): ~400 tokens\n  Signatures (L1): ~100 tokens\n  Savings at L1:   ~75%\nLanguages:\n  .ts: 2 files\n  .py: 1 files\nOther files (no symbols): 0 files, ~0 tokens\n"
        );
    }

    #[test]
    fn stats_text_with_vectors() {
        let data = json!({
            "project": "demo", "indexedFiles": 1, "totalSymbols": 4,
            "fullReadTokens": 10, "signatureTokens": 5, "savingsPct": 50,
            "languages": [],
            "parsedFiles": 0, "rawFiles": 1, "rawFileTokens": 7,
            "vectors": {"model": "m", "dim": 16, "embedded": 3, "total": 4}
        });
        let text = render_text(&envelope("stats", "/r", data));
        assert!(text.contains("Vectors: 3/4 symbols (m, q8, dim 16)\n"));
        assert!(text.ends_with("Languages:\nOther files (no symbols): 1 files, ~7 tokens\n"));
    }
}
