//! `ace refs` text.

use super::{array, compact_symbol_line, field, push_outside_in, truthy_str};
use serde_json::Value;

/// One heading line per file (in first-appearance order, so the ranking holds),
/// then `line  source text` per reference, with the enclosing symbol or import source after it.
fn push_grouped_refs(lines: &mut Vec<String>, label: &str, entries: &[Value]) {
    let mut files: Vec<(&str, Vec<&Value>)> = Vec::new();
    for entry in entries {
        let file = entry.get("file").and_then(Value::as_str).unwrap_or("");
        match files.iter_mut().find(|(f, _)| *f == file) {
            Some((_, group)) => group.push(entry),
            None => files.push((file, vec![entry])),
        }
    }
    let noun = if files.len() == 1 { "file" } else { "files" };
    lines.push(format!(
        "{label} ({} in {} {noun}):",
        entries.len(),
        files.len()
    ));
    for (file, group) in files {
        lines.push(format!("  {file}"));
        // A run of more than RUN_SHOWN + 1 references in the same enclosing symbol shows its first
        // RUN_SHOWN lines, then the remaining line numbers on one line.
        let mut start = 0;
        while start < group.len() {
            let context = ref_context(group[start]);
            let mut end = start + 1;
            while context.is_some() && end < group.len() && ref_context(group[end]) == context {
                end += 1;
            }
            let run = &group[start..end];
            if run.len() > RUN_SHOWN + 1 {
                run[..RUN_SHOWN]
                    .iter()
                    .for_each(|entry| lines.push(grouped_ref_line(entry)));
                let rest: Vec<String> = run[RUN_SHOWN..]
                    .iter()
                    .map(|entry| field(entry, "line"))
                    .collect();
                lines.push(format!(
                    "    … {} more in {}: lines {}",
                    rest.len(),
                    context.unwrap_or_default(),
                    rest.join(", ")
                ));
            } else {
                run.iter()
                    .for_each(|entry| lines.push(grouped_ref_line(entry)));
            }
            start = end;
        }
    }
}

/// References shown per run of one enclosing symbol before the rest collapse.
const RUN_SHOWN: usize = 2;

/// The enclosing symbol of a usage or member reference.
fn ref_context(entry: &Value) -> Option<&str> {
    let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
    truthy_str(entry, "contextSymbol").filter(|_| kind == "usage" || kind == "member")
}

/// `    <line>: <source text>  [in <symbol>]`.
fn grouped_ref_line(entry: &Value) -> String {
    let suffix = ref_context(entry)
        .map(|context| format!("  [in {context}]"))
        .unwrap_or_default();
    let text = match truthy_str(entry, "text") {
        Some(text) => text.to_string(),
        None => format!("{} {}", field(entry, "kind"), field(entry, "name")),
    };
    format!("    {}: {text}{suffix}", field(entry, "line"))
}

/// Receivers listed after an `R4` lookup.
const RECEIVERS_SHOWN: usize = 15;

/// How many kept references were kept only for their receiver's name.
fn push_guessed(lines: &mut Vec<String>, stats: &Value) {
    if let Some(count) = stats.get("receiverTyped").and_then(Value::as_u64) {
        let owner = field(stats, "owner");
        lines.push(format!(
            "({count} of these are calls on a receiver declared with a type that names {owner} (parameter, let or field).)"
        ));
    }
    if let Some(count) = stats.get("receiverGuessed").and_then(Value::as_u64) {
        let names: Vec<String> = stats
            .get("receiverNames")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        lines.push(format!(
            "({count} of these are calls on a receiver named {} and are kept as likely calls of this method; receivers are not resolved.)",
            names.join("/")
        ));
    }
}

/// References to the bare name that were neither kept nor listed as possible.
fn push_unattributed(lines: &mut Vec<String>, stats: &Value) {
    if let Some(count) = stats.get("unattributed").and_then(Value::as_u64) {
        let owner = field(stats, "owner");
        let name = field(stats, "memberName");
        let typed = match stats.get("otherTyped").and_then(Value::as_u64) {
            Some(other) => format!(" {other} of them are on receivers declared as another type."),
            None => String::new(),
        };
        lines.push(format!(
            "({count} other references to `{name}` are not tied to {owner}: no {owner}::{name}, and not on self inside {owner}.{typed} Other receivers are not resolved; `ace refs {name}` lists them.)"
        ));
    }
    if let Some(receivers) = stats.get("receivers").and_then(Value::as_array) {
        let name = field(stats, "memberName");
        let shown: Vec<String> = receivers
            .iter()
            .take(RECEIVERS_SHOWN)
            .map(|r| format!("{} {}", field(r, "receiver"), field(r, "count")))
            .collect();
        let rest = receivers.len().saturating_sub(RECEIVERS_SHOWN);
        let more = if rest > 0 {
            format!(", {rest} more")
        } else {
            String::new()
        };
        let example = receivers
            .first()
            .map(|r| field(r, "receiver"))
            .unwrap_or_default();
        lines.push(format!(
            "Other .{name}() calls by receiver: {}{more}. One receiver's calls: ace grep \"{example}.{name}(\"",
            shown.join(", ")
        ));
    }
}

/// Possible calls listed after an `R4` lookup.
const POSSIBLE_SHOWN: usize = 12;

/// Calls whose receiver is not resolved but that are likely enough to show: in a
/// file that names the owner, or on a receiver named like it.
fn push_possible(lines: &mut Vec<String>, data: &Value, stats: &Value) {
    let entries = array(data, "possible");
    if entries.is_empty() {
        return;
    }
    let owner = field(stats, "owner");
    let shown = &entries[..entries.len().min(POSSIBLE_SHOWN)];
    if shown.iter().any(|entry| entry.get("text").is_some()) {
        push_grouped_refs(lines, "Possible calls (receiver type unknown)", shown);
    } else {
        lines.push("Possible calls (receiver type unknown):".to_string());
        for entry in shown {
            lines.push(format!(
                "  {}:{}",
                field(entry, "file"),
                field(entry, "line")
            ));
        }
    }
    let rest = entries.len() - shown.len();
    let more = if rest > 0 {
        format!(" {rest} more not shown.")
    } else {
        String::new()
    };
    lines.push(format!(
        "(These are in files that name {owner}, or on a receiver named like it; check the receiver's type.{more})"
    ));
}

const REFS_HEADER: &str = "Name-based reference candidates (binding identity is not resolved).";

pub(super) fn render_refs(data: &Value, stats: &Value) -> String {
    // One section per name.
    if let Some(names) = data.get("names").and_then(Value::as_array) {
        let mut out = vec![REFS_HEADER.to_string()];
        for entry in names {
            out.push(String::new());
            out.push(format!("== {} ==", field(entry, "name")));
            match entry.get("error").and_then(Value::as_str) {
                Some(message) => out.push(message.to_string()),
                None => {
                    let (shown, hidden_defs, hidden_refs, hidden_files) =
                        cap_refs(entry.get("data").unwrap_or(&Value::Null));
                    out.push(refs_body(
                        &shown,
                        entry.get("stats").unwrap_or(&Value::Null),
                    ));
                    if hidden_defs + hidden_refs > 0 {
                        let name = field(entry, "name");
                        let mut parts = Vec::new();
                        if hidden_defs > 0 {
                            parts.push(format!("{hidden_defs} more definitions"));
                        }
                        if hidden_refs > 0 {
                            parts.push(format!(
                                "{hidden_refs} more references in {hidden_files} files"
                            ));
                        }
                        out.push(format!(
                            "(… {}; `ace refs {name}` shows them all)",
                            parts.join(" and ")
                        ));
                    }
                }
            }
        }
        return out.join("\n");
    }
    format!("{REFS_HEADER}\n\n{}", refs_body(data, stats))
}

/// With several names (`R3`), each shows at most this many definitions and references.
const MULTI_DEFINITIONS: usize = 3;
const MULTI_REFERENCES: usize = 8;

/// `R3`: one name's data cut to the multi-name caps, with what was cut: definitions, references and
/// the files only cut references were in.
fn cap_refs(data: &Value) -> (Value, usize, usize, usize) {
    let mut shown = data.clone();
    let mut hidden_defs = 0;
    if let Some(definitions) = shown.get_mut("definitions").and_then(Value::as_array_mut) {
        hidden_defs = definitions.len().saturating_sub(MULTI_DEFINITIONS);
        definitions.truncate(MULTI_DEFINITIONS);
    }
    let mut budget = MULTI_REFERENCES;
    let mut hidden_refs = 0;
    let mut kept_files = std::collections::BTreeSet::new();
    let mut cut_files = std::collections::BTreeSet::new();
    for key in ["exports", "imports", "usages", "members", "possible"] {
        if let Some(entries) = shown.get_mut(key).and_then(Value::as_array_mut) {
            let keep = entries.len().min(budget);
            budget -= keep;
            for (index, entry) in entries.iter().enumerate() {
                let file = field(entry, "file");
                if index < keep {
                    kept_files.insert(file);
                } else {
                    cut_files.insert(file);
                }
            }
            hidden_refs += entries.len() - keep;
            entries.truncate(keep);
        }
    }
    let hidden_files = cut_files.difference(&kept_files).count()
        + usize::from(cut_files.iter().any(|file| kept_files.contains(file)));
    (shown, hidden_defs, hidden_refs, hidden_files)
}

fn refs_body(data: &Value, stats: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    let definitions = array(data, "definitions");
    if !definitions.is_empty() {
        lines.push("Definitions:".to_string());
        for definition in definitions {
            lines.push(compact_symbol_line(definition, "  "));
        }
    }
    for (label, key) in [
        ("Exports", "exports"),
        ("Imports", "imports"),
        ("Usages", "usages"),
        ("Member references", "members"),
    ] {
        let entries = array(data, key);
        if entries.is_empty() {
            continue;
        }
        // The engine attached each reference's source line; group by file like `rg --heading`.
        if entries.iter().any(|entry| entry.get("text").is_some()) {
            push_grouped_refs(&mut lines, label, entries);
            continue;
        }
        lines.push(format!("{label}:"));
        for entry in entries {
            let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
            let suffix = if let Some(context) =
                truthy_str(entry, "contextSymbol").filter(|_| kind == "usage" || kind == "member")
            {
                format!(" used in {context}")
            } else if let Some(source) = truthy_str(entry, "source") {
                format!(" from \"{source}\"")
            } else {
                String::new()
            };
            lines.push(format!(
                "  {}:{}  {} {}{}",
                field(entry, "file"),
                field(entry, "line"),
                field(entry, "kind"),
                field(entry, "name"),
                suffix
            ));
        }
    }
    // Say so when only definitions matched, so absence needs no second check.
    // Not when an owner or `--in` filtered references away: then absence is not known.
    if !definitions.is_empty()
        && stats.get("unattributed").is_none()
        && stats.get("outsideIn").is_none()
        && ["exports", "imports", "usages", "members", "possible"]
            .iter()
            .all(|key| array(data, key).is_empty())
    {
        let symbol = field(data, "symbol");
        lines.push(
            match stats.get("textOccurrences").and_then(Value::as_u64) {
                Some(0) => "No references: no call, import or member access of this name in the indexed files, and the whole word appears nowhere else in them (text checked).".to_string(),
                Some(count) => format!(
                    "No parsed references, but the whole word appears {count} more times as text in {} files (strings, comments, macros): ace grep \"{symbol}\" shows them.",
                    field(stats, "textFiles")
                ),
                None => "No references: no call, import or member access of this name in the indexed files.".to_string(),
            },
        );
    }
    // Only present when exact-name entries hid partial-name ones.
    if let Some(trimmed) = stats.get("trimmed").and_then(Value::as_u64) {
        lines.push(format!(
            "({trimmed} partial-name matches hidden because the name matched exactly; --all shows them)"
        ));
    }
    push_guessed(&mut lines, stats);
    push_possible(&mut lines, data, stats);
    push_unattributed(&mut lines, stats);
    push_outside_in(&mut lines, stats);
    lines.join("\n")
}

#[cfg(test)]
mod tests {

    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

    #[test]
    fn refs_text_groups_and_suffixes() {
        let data = json!({
            "symbol": "foo",
            "definitions": [
                {"file": "a.ts", "lineStart": 1, "kind": "function", "name": "foo", "signature": "function foo()"}
            ],
            "exports": [{"file": "a.ts", "line": 1, "kind": "export", "name": "foo"}],
            "imports": [{"file": "b.ts", "line": 1, "kind": "import", "name": "foo", "source": "./a"}],
            "usages": [
                {"file": "b.ts", "line": 4, "kind": "usage", "name": "foo", "contextSymbol": "run"},
                {"file": "b.ts", "line": 5, "kind": "usage", "name": "foo", "contextSymbol": "", "source": "./z"},
                {"file": "b.ts", "line": 6, "kind": "usage", "name": "foo"}
            ],
            "members": [{"file": "c.ts", "line": 2, "kind": "member", "name": "foo", "contextSymbol": "go"}]
        });
        // Hand-written fixture.
        assert_eq!(
            render_text(&envelope("refs", "/r", data)),
            include_str!("../../tests/fixtures/refs_compact.txt"),
        );
    }

    #[test]
    fn refs_without_definitions_or_members_skips_those_blocks() {
        let data = json!({
            "definitions": [], "exports": [], "imports": [],
            "usages": [{"file": "b.ts", "line": 6, "kind": "usage", "name": "foo"}]
        });
        assert_eq!(
            render_text(&envelope("refs", "/r", data)),
            "Name-based reference candidates (binding identity is not resolved).\n\nUsages:\n  b.ts:6  usage foo\n"
        );
    }
}
