//! `ace grep` text.

use super::{array, field, push_outside_in, truthy_str};
use serde_json::Value;

/// The longest definition signature printed over grep hits, in characters.
const GREP_SIGNATURE_CHARS: usize = 200;

/// Matches grouped by file and enclosing definition, then a closing line when `--max` cut the list.
/// With `-C`/`-A`/`-B`, context lines print as `N- text` around each `N: text` match, and `--`
/// marks a gap between windows under the same definition, as ripgrep does.
pub(super) fn render_grep(data: &Value, stats: &Value) -> String {
    match data.get("mode").and_then(Value::as_str) {
        Some("count") => return render_counts(data, stats),
        Some("compact") => return render_compact(data, stats),
        _ => {}
    }
    let with_context = data.get("context").is_some();
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    // The last line printed in the current file, for the `--` between windows.
    let mut printed_to: Option<u64> = None;
    // Hits sit under their enclosing definition, printed once as `  <start>-<end>  <signature>`,
    // so the definition line is shown rather than implied.
    let mut current_symbol: Option<(String, String)> = None;
    for result in array(data, "results") {
        let file = field(result, "file");
        if file != current {
            lines.push(file.clone());
            current = file;
            current_symbol = None;
            printed_to = None;
        }
        let key = truthy_str(result, "symbol")
            .map(|name| (name.to_string(), field(result, "symbolLine")));
        match &key {
            Some(key) if current_symbol.as_ref() != Some(key) => {
                let signature = truthy_str(result, "symbolSignature")
                    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("{} {}", field(result, "symbolKind"), key.0));
                let signature = if signature.chars().count() > GREP_SIGNATURE_CHARS {
                    let cut: String = signature.chars().take(GREP_SIGNATURE_CHARS).collect();
                    format!("{}…", cut.trim_end())
                } else {
                    signature
                };
                lines.push(format!(
                    "  {}-{}  {signature}",
                    field(result, "symbolLine"),
                    field(result, "symbolEnd")
                ));
            }
            _ => {}
        }
        let indent = if key.is_some() { "    " } else { "  " };
        let before = array(result, "before");
        let after = array(result, "after");
        let first = before
            .first()
            .unwrap_or(result)
            .get("line")
            .and_then(Value::as_u64);
        if with_context
            && current_symbol == key
            && printed_to.is_some_and(|to| first.is_some_and(|first| first > to + 1))
        {
            lines.push(format!("{indent}--"));
        }
        current_symbol = key;
        let context_line =
            |entry: &Value| format!("{indent}{}- {}", field(entry, "line"), field(entry, "text"));
        lines.extend(before.iter().map(context_line));
        lines.push(format!(
            "{indent}{}: {}",
            field(result, "line"),
            field(result, "text")
        ));
        lines.extend(after.iter().map(context_line));
        printed_to = after
            .last()
            .unwrap_or(result)
            .get("line")
            .and_then(Value::as_u64);
    }
    push_closing_lines(&mut lines, data, stats);
    lines.join("\n")
}

/// The line `--max` cut the matches at, and the matches `--in` hid.
fn push_closing_lines(lines: &mut Vec<String>, data: &Value, stats: &Value) {
    let shown = array(data, "results").len() as u64;
    let total = stats.get("total").and_then(Value::as_u64).unwrap_or(shown);
    if total > shown {
        let files = stats.get("files").and_then(Value::as_u64).unwrap_or(0);
        lines.push(format!(
            "({} more matches; {total} in {files} files in all; --max N shows more)",
            total - shown
        ));
    }
    push_outside_in(lines, stats);
}

/// `--compact`: the matches grouped by file as the default prints them, one `  <line>: <text>`
/// line per match, without the enclosing definitions; context lines are `  <line>- <text>`, and
/// `--` marks a gap between windows.
fn render_compact(data: &Value, stats: &Value) -> String {
    let with_context = data.get("context").is_some();
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    // The last line printed in the current file, for the `--` between windows.
    let mut printed_to: Option<u64> = None;
    for result in array(data, "results") {
        let file = field(result, "file");
        if file != current {
            lines.push(file.clone());
            current = file;
            printed_to = None;
        }
        let before = array(result, "before");
        let after = array(result, "after");
        let first = before
            .first()
            .unwrap_or(result)
            .get("line")
            .and_then(Value::as_u64);
        if with_context && printed_to.is_some_and(|to| first.is_some_and(|first| first > to + 1)) {
            lines.push("  --".to_string());
        }
        let context_line =
            |entry: &Value| format!("  {}- {}", field(entry, "line"), field(entry, "text"));
        lines.extend(before.iter().map(context_line));
        lines.push(format!(
            "  {}: {}",
            field(result, "line"),
            field(result, "text")
        ));
        lines.extend(after.iter().map(context_line));
        printed_to = after
            .last()
            .unwrap_or(result)
            .get("line")
            .and_then(Value::as_u64);
    }
    push_closing_lines(&mut lines, data, stats);
    lines.join("\n")
}

/// `--count`: one `<file>:<count>` line per file, as `grep -c` prints it, then the totals.
fn render_counts(data: &Value, stats: &Value) -> String {
    let results = array(data, "results");
    let mut lines: Vec<String> = results
        .iter()
        .map(|result| format!("{}:{}", field(result, "file"), field(result, "count")))
        .collect();
    let total = stats.get("total").and_then(Value::as_u64).unwrap_or(0);
    let files = stats.get("files").and_then(Value::as_u64).unwrap_or(0);
    let listed = results.len() as u64;
    if files > listed {
        lines.push(format!(
            "({} more files; {total} matches in {files} files in all; --max N shows more)",
            files - listed
        ));
    } else {
        lines.push(format!("({total} matches in {files} files)"));
    }
    push_outside_in(&mut lines, stats);
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use crate::render::render_text;
    use crate::render::tests::envelope;
    use serde_json::{Value, json};

    fn grep(data: Value, stats: Value) -> String {
        let mut envelope = envelope("grep", "/r", data);
        envelope.stats = stats;
        render_text(&envelope)
    }

    #[test]
    fn counts_print_one_line_per_file_and_the_totals() {
        let data = json!({"pattern": "x", "mode": "count", "results": [
            {"file": "a.rs", "count": 3}, {"file": "b.rs", "count": 1}]});
        assert_eq!(
            grep(
                data.clone(),
                json!({"resultCount": 2, "total": 4, "files": 2})
            ),
            "a.rs:3\nb.rs:1\n(4 matches in 2 files)\n"
        );
        assert_eq!(
            grep(
                data,
                json!({"resultCount": 2, "total": 9, "files": 5, "outsideIn": 2})
            ),
            "a.rs:3\nb.rs:1\n(3 more files; 9 matches in 5 files in all; --max N shows more)\n(2 more matches outside --in)\n"
        );
    }

    #[test]
    fn compact_prints_one_line_per_match_without_definitions() {
        let data = json!({"pattern": "x", "mode": "compact", "results": [
            {"file": "a.rs", "line": 3, "text": "let x = 1;"},
            {"file": "a.rs", "line": 9, "text": "x += 1;"},
            {"file": "b.rs", "line": 1, "text": "x"}]});
        assert_eq!(
            grep(data, json!({"resultCount": 3, "total": 5, "files": 2})),
            "a.rs\n  3: let x = 1;\n  9: x += 1;\nb.rs\n  1: x\n(2 more matches; 5 in 2 files in all; --max N shows more)\n"
        );
        let data = json!({"pattern": "x", "mode": "compact", "context": {"before": 1, "after": 1}, "results": [
            {"file": "a.rs", "line": 3, "text": "x", "before": [{"line": 2, "text": "{"}], "after": [{"line": 4, "text": "}"}]},
            {"file": "a.rs", "line": 5, "text": "x", "before": [], "after": []},
            {"file": "a.rs", "line": 9, "text": "x", "before": [{"line": 8, "text": "y"}], "after": []},
            {"file": "b.rs", "line": 1, "text": "x", "before": [], "after": []}]});
        assert_eq!(
            grep(data, json!({"resultCount": 4, "total": 4, "files": 2})),
            "a.rs\n  2- {\n  3: x\n  4- }\n  5: x\n  --\n  8- y\n  9: x\nb.rs\n  1: x\n"
        );
    }
}
