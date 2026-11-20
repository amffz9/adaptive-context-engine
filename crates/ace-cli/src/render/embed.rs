//! `ace embed` and `ace benchmark` text.

use super::field;
use ace_core::text::js_to_fixed;
use serde_json::Value;

/// Text for an `embed` envelope. The seconds follow JavaScript `toFixed(1)` (round half up on the
/// exact double), so 250 ms prints `0.3s`, not Rust's `{:.1}`.
pub(super) fn render_embed(data: &Value) -> String {
    let elapsed = data.get("elapsedMs").and_then(Value::as_f64).unwrap_or(0.0);
    let summary = format!(
        "Embedded {} symbols ({} reused from cache) with {} [{}, dim {}, device {}, batch {}] in {}s",
        field(data, "embedded"),
        field(data, "reused"),
        field(data, "model"),
        field(data, "dtype"),
        field(data, "dim"),
        field(data, "device"),
        field(data, "batchSize"),
        js_to_fixed(elapsed / 1000.0, 1)
    );
    if data.get("profile").and_then(Value::as_bool) != Some(true) {
        return summary;
    }
    let ms = |key: &str| {
        let value = data
            .get("timings")
            .and_then(|t| t.get(key))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        js_to_fixed(value, 1)
    };
    let timing = format!(
        "Timing (ms): model {}, prepare {}, cache {},\n  tokenize+infer {}, post-process {}, SQLite {}, tune {}",
        ms("modelLoadMs"),
        ms("prepareMs"),
        ms("cacheMs"),
        ms("inferenceMs"),
        ms("postProcessMs"),
        ms("writeMs"),
        ms("tuneMs"),
    );
    let trials = data
        .get("batchTrials")
        .and_then(Value::as_array)
        .filter(|trials| !trials.is_empty());
    let trials = match trials {
        None => String::new(),
        Some(trials) => {
            let parts: Vec<String> = trials
                .iter()
                .map(|trial| {
                    let size = field(trial, "batchSize");
                    if trial.get("error").is_some() {
                        format!("{size}=failed")
                    } else {
                        let rate = trial
                            .get("symbolsPerSecond")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        format!("{size}={} sym/s", js_to_fixed(rate, 0))
                    }
                })
                .collect();
            format!("\nBatch trials: {}", parts.join(", "))
        }
    };
    format!("{summary}\n{timing}{trials}")
}

/// Text for a `benchmark` envelope: a table of every device, dtype and batch size, then the
/// fastest.
pub(super) fn render_benchmark(data: &Value) -> String {
    let mut lines = vec![
        format!(
            "Embedding benchmark: {} ({} symbols)",
            field(data, "model"),
            field(data, "sampleSize")
        ),
        "Device   Dtype  Batch  Load ms  Run ms  Symbols/s".to_string(),
    ];
    let num = |row: &Value, key: &str| row.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    for row in data
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let head = format!(
            "{:<8} {:<6} {:>5}",
            field(row, "device"),
            field(row, "dtype"),
            field(row, "batchSize")
        );
        lines.push(match row.get("error").and_then(Value::as_str) {
            Some(error) => format!("{head}  FAILED: {error}"),
            None => format!(
                "{head}  {:>7}  {:>6}  {:>9}",
                js_to_fixed(num(row, "modelLoadMs"), 0),
                js_to_fixed(num(row, "elapsedMs"), 0),
                js_to_fixed(num(row, "symbolsPerSecond"), 0)
            ),
        });
    }
    if let Some(best) = data.get("recommended") {
        lines.push(format!(
            "Recommended: --device {} --dtype {} --batch-size {} ({} symbols/s)",
            field(best, "device"),
            field(best, "dtype"),
            field(best, "batchSize"),
            js_to_fixed(num(best, "symbolsPerSecond"), 0)
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {

    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

    #[test]
    fn embed_text_uses_to_fixed_seconds() {
        let data = |elapsed: f64| {
            json!({"model": "fake", "dtype": "q8", "device": "cpu", "batchSize": 1, "dim": 16, "embedded": 39, "reused": 0, "total": 39,
                   "elapsedMs": elapsed})
        };
        assert_eq!(
            render_text(&envelope("embed", "/r", data(2.0))),
            "Embedded 39 symbols (0 reused from cache) with fake [q8, dim 16, device cpu, batch 1] in 0.0s\n"
        );
        // `toFixed` rounds half up on the exact double: 250 ms is `0.3s` (`{:.1}` gives `0.2s`).
        assert_eq!(
            render_text(&envelope("embed", "/r", data(250.0))),
            "Embedded 39 symbols (0 reused from cache) with fake [q8, dim 16, device cpu, batch 1] in 0.3s\n"
        );
        assert_eq!(
            render_text(&envelope("embed", "/r", data(12_345.0))),
            "Embedded 39 symbols (0 reused from cache) with fake [q8, dim 16, device cpu, batch 1] in 12.3s\n"
        );
    }

    #[test]
    fn embed_profile_and_benchmark_text() {
        let data = json!({"model": "m", "dtype": "fp16", "device": "dml", "batchSize": 64,
            "dim": 384, "embedded": 10, "reused": 0, "total": 10, "elapsedMs": 1000.0,
            "profile": true,
            "timings": {"modelLoadMs": 5.0, "prepareMs": 1.0, "cacheMs": 2.0, "tuneMs": 3.0,
                        "inferenceMs": 4.0, "postProcessMs": 0.5, "writeMs": 6.0},
            "batchTrials": [{"batchSize": 1, "symbolsPerSecond": 10.4},
                            {"batchSize": 64, "error": "boom", "symbolsPerSecond": 0}]});
        assert_eq!(
            render_text(&envelope("embed", "/r", data)),
            "Embedded 10 symbols (0 reused from cache) with m [fp16, dim 384, device dml, batch 64] in 1.0s\nTiming (ms): model 5.0, prepare 1.0, cache 2.0,\n  tokenize+infer 4.0, post-process 0.5, SQLite 6.0, tune 3.0\nBatch trials: 1=10 sym/s, 64=failed\n"
        );
        let bench = json!({"model": "m", "sampleSize": 8, "results": [
            {"device": "cpu", "dtype": "q8", "batchSize": 1, "modelLoadMs": 10.0, "elapsedMs": 20.0, "symbolsPerSecond": 400.0},
            {"device": "dml", "dtype": "q8", "batchSize": 8, "error": "nope"}],
            "recommended": {"device": "cpu", "dtype": "q8", "batchSize": 1, "symbolsPerSecond": 400.0}});
        let text = render_text(&envelope("benchmark", "/r", bench));
        assert!(text.contains("Device   Dtype  Batch  Load ms  Run ms  Symbols/s\n"));
        assert!(text.contains("dml      q8         8  FAILED: nope\n"));
        assert!(
            text.ends_with("Recommended: --device cpu --dtype q8 --batch-size 1 (400 symbols/s)\n")
        );
    }
}
