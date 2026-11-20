//! `ace grep` text.

use super::{array, field, push_outside_in, truthy_str};
use serde_json::Value;

/// The longest definition signature printed over grep hits, in characters.
const GREP_SIGNATURE_CHARS: usize = 200;

/// Matches grouped by file and enclosing definition, then a closing line when `--max` cut the list.
/// With `-C`/`-A`/`-B`, context lines print as `N- text` around each `N: text` match, and `--`
/// marks a gap between windows under the same definition, as ripgrep does.
pub(super) fn render_grep(data: &Value, stats: &Value) -> String {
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
    let shown = array(data, "results").len() as u64;
    let total = stats.get("total").and_then(Value::as_u64).unwrap_or(shown);
    if total > shown {
        let files = stats.get("files").and_then(Value::as_u64).unwrap_or(0);
        lines.push(format!(
            "({} more matches; {total} in {files} files in all; --max N shows more)",
            total - shown
        ));
    }
    push_outside_in(&mut lines, stats);
    lines.join("\n")
}
