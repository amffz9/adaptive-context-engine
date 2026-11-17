//! JSON and text renderers for envelopes. Packet P8.
//! Contract: `plans/rust-port/contracts/front-end.md`; oracle: `src/render.ts`.

use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{Envelope, whole_float};
use ace_core::text::{js_to_fixed, js_trim_end};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Component, Path};

/// 2-space pretty JSON plus a newline.
///
/// Numbers that are whole print as integers, as `JSON.stringify` does (a float `3.0` would
/// otherwise print as `3.0`).
pub fn render_json(envelope: &Envelope) -> String {
    ace_core::envelope::to_pretty_json(envelope)
}

/// Text output for a command's envelope, trimmed and newline-terminated.
///
/// A failed envelope prints its message unchanged (the oracle returns it before trimming).
pub fn render_text(envelope: &Envelope) -> String {
    if !envelope.ok {
        let message = envelope
            .error
            .as_ref()
            .map_or("Unknown error.", |error| error.message.as_str());
        return format!("{message}\n");
    }
    let data = &envelope.data;
    let body = match envelope.command.as_str() {
        "inspect" => field(data, "content"),
        "locate" => render_locate(data, &envelope.stats),
        "grep" => render_grep(data, &envelope.stats),
        "search" => render_search(data, &envelope.stats),
        "refs" => render_refs(data, &envelope.stats),
        "query" => render_query(data),
        "ls" => render_ls(data, &envelope.root),
        "stats" => render_stats(data),
        "reindex" => ace_engine::maintenance::render_reindex_text(data),
        "cache" => cache_text(envelope),
        "embed" => render_embed(data),
        "benchmark" => render_benchmark(data),
        _ => String::new(),
    };
    format!("{}\n", js_trim_end(&body))
}

/// `cache` text plus one line per envelope warning (deviation `M23`: a repo-local `cache clear`
/// says why it removed nothing). Under `ACE_COMPAT` the `cache` envelope has no warnings, so the
/// text is the oracle's.
fn cache_text(envelope: &Envelope) -> String {
    let mut text = ace_engine::maintenance::render_cache_text(&envelope.data);
    for warning in &envelope.warnings {
        text.push('\n');
        text.push_str(warning);
    }
    text
}

/// A JSON value as JavaScript would print it inside a template literal.
fn js_str(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => {
            whole_float(number).map_or_else(|| number.to_string(), |n| n.to_string())
        }
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

/// A field as JavaScript would print it; an absent field prints `undefined`.
fn field(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(inner) => js_str(inner),
        None => "undefined".to_string(),
    }
}

/// JavaScript truthiness of an optional string field.
fn truthy_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn render_search(data: &Value, stats: &Value) -> String {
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
    let compact = deviation::active(Deviation::C1);
    for result in array(data, "results") {
        if compact {
            deviation::fired(Deviation::C1);
            lines.push(compact_symbol_line(result, ""));
            continue;
        }
        let export = if result.get("exported").and_then(Value::as_bool) == Some(true) {
            "export "
        } else {
            ""
        };
        lines.push(format!(
            "{}:{}  {}{} {}",
            field(result, "file"),
            field(result, "lineStart"),
            export,
            field(result, "kind"),
            field(result, "name")
        ));
        lines.push(format!("  {}", field(result, "signature")));
    }
    push_more_line(&mut lines, stats);
    // Deviation `S1`: only present when an exact-name hit hid weaker matches.
    if let Some(trimmed) = stats.get("trimmed").and_then(Value::as_u64) {
        lines.push(format!(
            "({trimmed} weaker matches hidden because the name matched exactly; --all shows them)"
        ));
    }
    push_outside_in(&mut lines, stats);
    lines.join("\n")
}

/// Deviation `C1`: one line per symbol, `<indent><file>:<line>  [export ]<signature>`. The
/// signature already names the symbol (and usually its kind: `function f(..)`, `class A`, `pub fn
/// f(..)`), so the old kind/name line is dropped. `export ` is added for an exported symbol unless
/// the signature already opens with a visibility word (`export`, `pub`, `public`). A signature that
/// is empty or does not contain the symbol's name falls back to `<kind> <name>` plus the signature.
fn compact_symbol_line(symbol: &Value, indent: &str) -> String {
    let signature = field(symbol, "signature");
    let signature = signature.trim();
    let name = field(symbol, "name");
    let bare = name.rsplit("::").next().unwrap_or(&name);
    let describes = !signature.is_empty() && !bare.is_empty() && signature.contains(bare);
    let body = if describes {
        signature.to_string()
    } else if signature.is_empty() {
        format!("{} {}", field(symbol, "kind"), name)
    } else {
        format!("{} {}  {}", field(symbol, "kind"), name, signature)
    };
    let opens_with_visibility = ["export", "pub", "public"].iter().any(|word| {
        body.strip_prefix(word)
            .is_some_and(|rest| rest.starts_with([' ', '(']))
    });
    let export =
        symbol.get("exported").and_then(Value::as_bool) == Some(true) && !opens_with_visibility;
    format!(
        "{indent}{}:{}  {}{body}",
        field(symbol, "file"),
        field(symbol, "lineStart"),
        if export { "export " } else { "" }
    )
}

fn render_locate(data: &Value, stats: &Value) -> String {
    let mut lines: Vec<String> = array(data, "results")
        .iter()
        .map(|result| field(result, "file"))
        .collect();
    push_more_line(&mut lines, stats);
    lines.join("\n")
}

/// Deviation `C2`: `(<K> more; --max N shows more)` when `--max` cut the list.
fn push_more_line(lines: &mut Vec<String>, stats: &Value) {
    if let Some(more) = stats.get("more").and_then(Value::as_u64) {
        lines.push(format!("({more} more; --max N shows more)"));
    }
}

/// Deviation `R1`: one heading line per file (in first-appearance order, so the ranking holds),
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

/// References shown per run of one enclosing symbol before the rest collapse (deviation `R1`).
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

/// Deviation `T3`: the longest definition signature printed over grep hits, in characters.
const GREP_SIGNATURE_CHARS: usize = 200;

/// Deviation `T1`: matches grouped by file, `  <line>: <text>  [in <symbol> <start>-<end>]`, then a
/// closing line when `--max` cut the list.
fn render_grep(data: &Value, stats: &Value) -> String {
    deviation::fired(Deviation::T1);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    // Deviation `T3`: hits sit under their enclosing definition, printed once as
    // `  <start>-<end>  <signature>`, so the definition line is shown rather than implied.
    let grouped = deviation::active(Deviation::T3);
    let mut current_symbol: Option<(String, String)> = None;
    for result in array(data, "results") {
        let file = field(result, "file");
        if file != current {
            lines.push(file.clone());
            current = file;
            current_symbol = None;
        }
        if grouped {
            let key = truthy_str(result, "symbol")
                .map(|name| (name.to_string(), field(result, "symbolLine")));
            match &key {
                Some(key) if current_symbol.as_ref() != Some(key) => {
                    deviation::fired(Deviation::T3);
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
            current_symbol = key;
            lines.push(format!(
                "{indent}{}: {}",
                field(result, "line"),
                field(result, "text")
            ));
            continue;
        }
        let symbol = match truthy_str(result, "symbol") {
            Some(symbol) => format!(
                "  [in {symbol} {}-{}]",
                field(result, "symbolLine"),
                field(result, "symbolEnd")
            ),
            None => String::new(),
        };
        lines.push(format!(
            "  {}: {}{symbol}",
            field(result, "line"),
            field(result, "text")
        ));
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

/// Receivers listed after an `R4` lookup.
const RECEIVERS_SHOWN: usize = 15;

/// Deviation `R4`: how many kept references were kept only for their receiver's name.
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

/// Deviation `R4`: references to the bare name that were neither kept nor listed as possible.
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

/// Deviation `R4`: calls whose receiver is not resolved but that are likely enough to show: in a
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

/// Deviation `W1`: matches the `--in` filter hid.
fn push_outside_in(lines: &mut Vec<String>, stats: &Value) {
    if let Some(hidden) = stats.get("outsideIn").and_then(Value::as_u64) {
        lines.push(format!("({hidden} more matches outside --in)"));
    }
}

const REFS_HEADER: &str = "Name-based reference candidates (binding identity is not resolved).";

fn render_refs(data: &Value, stats: &Value) -> String {
    // Deviation `R3`: one section per name.
    if let Some(names) = data.get("names").and_then(Value::as_array) {
        deviation::fired(Deviation::R3);
        let mut out = vec![REFS_HEADER.to_string()];
        let counts: Vec<usize> = names
            .iter()
            .map(|entry| reference_count(entry.get("data").unwrap_or(&Value::Null)))
            .collect();
        let cap = shared_cap(&counts);
        for entry in names {
            out.push(String::new());
            out.push(format!("== {} ==", field(entry, "name")));
            match entry.get("error").and_then(Value::as_str) {
                Some(message) => out.push(message.to_string()),
                None => {
                    let (shown, hidden_defs, hidden_refs, hidden_files) =
                        cap_refs(entry.get("data").unwrap_or(&Value::Null), cap);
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

/// With several names (`R3`), each shows at most this many definitions, and the references share
/// `MULTI_TOTAL`: every name shows at least `MULTI_REFERENCES`, and what small names leave over
/// raises the cap for the others.
const MULTI_DEFINITIONS: usize = 3;
const MULTI_REFERENCES: usize = 8;
const MULTI_TOTAL: usize = 32;
const REF_KEYS: [&str; 5] = ["exports", "imports", "usages", "members", "possible"];

/// `R3`: the per-name reference cap for names with these reference counts.
fn shared_cap(counts: &[usize]) -> usize {
    let mut cap = MULTI_REFERENCES;
    let largest = counts.iter().copied().max().unwrap_or(0);
    while cap < largest
        && counts
            .iter()
            .map(|count| (*count).min(cap + 1))
            .sum::<usize>()
            <= MULTI_TOTAL
    {
        cap += 1;
    }
    cap
}

/// The number of references in one name's refs data.
fn reference_count(data: &Value) -> usize {
    REF_KEYS.iter().map(|key| array(data, key).len()).sum()
}

/// `R3`: one name's data cut to the multi-name caps, with what was cut: definitions, references and
/// the files only cut references were in.
fn cap_refs(data: &Value, cap: usize) -> (Value, usize, usize, usize) {
    let mut shown = data.clone();
    let mut hidden_defs = 0;
    if let Some(definitions) = shown.get_mut("definitions").and_then(Value::as_array_mut) {
        hidden_defs = definitions.len().saturating_sub(MULTI_DEFINITIONS);
        definitions.truncate(MULTI_DEFINITIONS);
    }
    let mut budget = cap;
    let mut hidden_refs = 0;
    let mut kept_files = std::collections::BTreeSet::new();
    let mut cut_files = std::collections::BTreeSet::new();
    for key in REF_KEYS {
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
        let compact = deviation::active(Deviation::C1);
        for definition in definitions {
            if compact {
                deviation::fired(Deviation::C1);
                lines.push(compact_symbol_line(definition, "  "));
                continue;
            }
            lines.push(format!(
                "  {}:{}  {} {}",
                field(definition, "file"),
                field(definition, "lineStart"),
                field(definition, "kind"),
                field(definition, "name")
            ));
            lines.push(format!("  {}", field(definition, "signature")));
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
        // `R1`: the engine attached each reference's source line; group by file like `rg --heading`.
        if entries.iter().any(|entry| entry.get("text").is_some()) {
            deviation::fired(Deviation::R1);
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
    // Deviation `R3`: say so when only definitions matched, so absence needs no second check.
    // Not when `R4` or `--in` filtered references away: then absence is not known.
    if deviation::active(Deviation::R3)
        && !definitions.is_empty()
        && stats.get("unattributed").is_none()
        && stats.get("outsideIn").is_none()
        && ["exports", "imports", "usages", "members", "possible"]
            .iter()
            .all(|key| array(data, key).is_empty())
    {
        deviation::fired(Deviation::R3);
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
    // Deviation `R2`: only present when exact-name entries hid partial-name ones.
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

/// `renderEmbed` (contract `embeddings.md` section 6.3): the seconds use `toFixed(1)`, so 250 ms
/// prints `0.3s` (round half up on the exact double), not Rust's `{:.1}`.
fn render_embed(data: &Value) -> String {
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

/// `renderBenchmark`: a table of every device, dtype and batch size, then the fastest.
fn render_benchmark(data: &Value) -> String {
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

/// `renderQuery`: an optional `query "<q>" (<mode>)` header, then per result a head line with the
/// primary-reason label and coverage, and under `--explain` a line of matched tokens and reasons.
fn render_query(data: &Value) -> String {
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
        // Deviation `Q11`: the body line the query words were found on.
        if let Some(text) = truthy_str(result, "matchText") {
            deviation::fired(Deviation::Q11);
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

/// `path.relative(root, dir)` for absolute paths, with `/` separators.
fn relative_path(root: &str, dir: &str) -> String {
    fn parts(path: &str) -> Vec<String> {
        Path::new(path)
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                Component::ParentDir => Some("..".to_string()),
                _ => None,
            })
            .collect()
    }
    let from = parts(root);
    let to = parts(dir);
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = vec![".."; from.len() - common];
    out.extend(to[common..].iter().map(String::as_str));
    out.join("/")
}

fn render_ls(data: &Value, root: &str) -> String {
    let files = array(data, "files");
    let tree = data.get("tree").and_then(Value::as_bool) == Some(true);
    let mut lines: Vec<String> = Vec::new();
    let summary = |file: &Value| {
        if file.get("parsed").and_then(Value::as_bool) == Some(false) {
            format!("(~{} tokens, no symbols)", field(file, "totalTokens"))
        } else {
            format!(
                "({} symbols, ~{} tokens)",
                field(file, "symbolCount"),
                field(file, "totalTokens")
            )
        }
    };

    if !tree {
        for file in files {
            lines.push(format!(
                "{}  {}",
                field(file, "relativePath"),
                summary(file)
            ));
            let symbols: Vec<String> = array(file, "symbols").iter().map(js_str).collect();
            if !symbols.is_empty() {
                lines.push(format!("  {}", symbols.join(", ")));
            }
        }
        return lines.join("\n");
    }

    let dir = data.get("dir").and_then(Value::as_str).unwrap_or("");
    let relative_dir = relative_path(root, dir);
    let prefix = if relative_dir.is_empty() {
        String::new()
    } else {
        format!("{relative_dir}/")
    };
    let mut seen: HashSet<String> = HashSet::new();
    for file in files {
        let relative = file
            .get("relativePath")
            .and_then(Value::as_str)
            .unwrap_or("");
        let local = if prefix.is_empty() {
            relative
        } else {
            relative.strip_prefix(prefix.as_str()).unwrap_or(relative)
        };
        let parts: Vec<&str> = local.split('/').collect();
        let file_name = parts.last().copied().unwrap_or("");
        let dir_parts = &parts[..parts.len() - 1];
        let dir_path = dir_parts.join("/");
        if !dir_path.is_empty() {
            for depth in 1..=dir_parts.len() {
                let ancestor = dir_parts[..depth].join("/");
                if seen.insert(ancestor) {
                    lines.push(format!(
                        "{}{}/",
                        "  ".repeat(depth - 1),
                        dir_parts[depth - 1]
                    ));
                }
            }
        }
        let indent = if dir_path.is_empty() {
            String::new()
        } else {
            "  ".repeat(parts.len() - 1)
        };
        lines.push(format!("{indent}{file_name}  {}", summary(file)));
    }
    lines.join("\n")
}

fn render_stats(data: &Value) -> String {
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
    use super::*;
    use ace_core::envelope::{CliError, ErrorCode, SCHEMA_VERSION};
    use serde_json::json;

    fn envelope(command: &str, root: &str, data: Value) -> Envelope {
        Envelope {
            ok: true,
            command: command.into(),
            root: root.into(),
            data,
            error: None,
            warnings: vec![],
            suggestions: vec![],
            stats: json!({}),
            schema_version: SCHEMA_VERSION,
        }
    }

    #[test]
    fn json_is_two_space_pretty_with_a_newline() {
        let text = render_json(&envelope("stats", "/r", json!({"a": [1, 2], "b": {}})));
        assert_eq!(
            text,
            "{\n  \"ok\": true,\n  \"command\": \"stats\",\n  \"root\": \"/r\",\n  \"data\": {\n    \"a\": [\n      1,\n      2\n    ],\n    \"b\": {}\n  },\n  \"warnings\": [],\n  \"suggestions\": [],\n  \"stats\": {},\n  \"schemaVersion\": 1\n}\n"
        );
    }

    #[test]
    fn whole_floats_print_as_integers() {
        let text = render_json(&envelope(
            "stats",
            "/r",
            json!({"savingsPct": 75.0, "score": 0.5, "n": 3}),
        ));
        assert!(text.contains("\"savingsPct\": 75,"), "{text}");
        assert!(text.contains("\"score\": 0.5,"), "{text}");
        assert!(text.contains("\"n\": 3\n"), "{text}");
    }

    #[test]
    fn error_envelope_renders_message_in_text_and_error_in_json() {
        let error = CliError::new(ErrorCode::NotFound, "File not found: x");
        let envelope = Envelope {
            ok: false,
            command: "inspect".into(),
            root: "/r".into(),
            data: Value::Null,
            error: Some(error.to_body()),
            warnings: vec![],
            suggestions: vec![],
            stats: json!({}),
            schema_version: SCHEMA_VERSION,
        };
        assert_eq!(render_text(&envelope), "File not found: x\n");
        let json = render_json(&envelope);
        assert!(json.contains("\"data\": null,"));
        assert!(json.contains("\"code\": \"not_found\""));
    }

    #[test]
    fn inspect_prints_content_trimmed() {
        let envelope = envelope(
            "inspect",
            "/r",
            json!({"file": "a.ts", "level": "L1", "content": "line 1\nline 2  \n\n\u{FEFF}"}),
        );
        assert_eq!(render_text(&envelope), "line 1\nline 2\n");
    }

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
        // Oracle layout (deviation `C1` off): a kind/name line, then the signature.
        deviation::scoped(deviation::ALL, || {
            assert_eq!(
                render_text(&matched),
                "a.ts:3  export function foo\n  function foo(): void\nb/c.ts:10  method bar\n  bar()\n"
            );
        });
        deviation::scoped(deviation::NONE, || {
            assert_eq!(
                render_text(&matched),
                "a.ts:3  export function foo(): void\nb/c.ts:10  bar()\n"
            );
        });
        let partial = envelope(
            "search",
            "/r",
            json!({"query": "zed", "nameMatched": false, "results": results}),
        );
        assert!(
            render_text(&partial).starts_with("No symbol named \"zed\". Partial matches:\na.ts:3")
        );
    }

    #[test]
    fn compact_symbol_lines_keep_the_export_marker_and_fall_back_without_the_name() {
        let line = |symbol: Value| compact_symbol_line(&symbol, "");
        // The marker is added when the signature does not already open with a visibility word.
        assert_eq!(
            line(
                json!({"file": "a.ts", "lineStart": 3, "kind": "function", "name": "f", "signature": "function f(x: number): void", "exported": true})
            ),
            "a.ts:3  export function f(x: number): void"
        );
        assert_eq!(
            line(
                json!({"file": "a.rs", "lineStart": 4, "kind": "function", "name": "f", "signature": "pub fn f()", "exported": true})
            ),
            "a.rs:4  pub fn f()"
        );
        assert_eq!(
            line(
                json!({"file": "A.java", "lineStart": 5, "kind": "class", "name": "A", "signature": "public class A", "exported": true})
            ),
            "A.java:5  public class A"
        );
        assert_eq!(
            line(
                json!({"file": "a.py", "lineStart": 6, "kind": "function", "name": "f", "signature": "def f(x)", "exported": false})
            ),
            "a.py:6  def f(x)"
        );
        // A qualified name is found by its last segment.
        assert_eq!(
            line(
                json!({"file": "w.cpp", "lineStart": 9, "kind": "function", "name": "Widget::draw", "signature": "void Widget::draw()", "exported": false})
            ),
            "w.cpp:9  void Widget::draw()"
        );
        // The signature does not name the symbol, or is empty: kind and name come back.
        assert_eq!(
            line(
                json!({"file": "w.kt", "lineStart": 7, "kind": "method", "name": "Widget", "signature": "constructor() : this(\"d\")", "exported": false})
            ),
            "w.kt:7  method Widget  constructor() : this(\"d\")"
        );
        assert_eq!(
            line(
                json!({"file": "x.ts", "lineStart": 1, "kind": "variable", "name": "x", "signature": "", "exported": true})
            ),
            "x.ts:1  export variable x"
        );
        assert_eq!(
            compact_symbol_line(
                &json!({"file": "a.ts", "lineStart": 1, "kind": "function", "name": "f", "signature": "function f()"}),
                "  "
            ),
            "  a.ts:1  function f()"
        );
    }

    #[test]
    fn locate_lists_paths() {
        let envelope = envelope(
            "locate",
            "/r",
            json!({"query": "x", "results": [{"file": "src/a.ts"}, {"file": "src/b.ts"}]}),
        );
        assert_eq!(render_text(&envelope), "src/a.ts\nsrc/b.ts\n");
    }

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
        // Fixtures `refs_oracle.txt` / `refs_compact.txt`: the same refs data rendered with `C1` off
        // (kind/name line plus signature line) and on (one definition line); hand-written.
        deviation::scoped(deviation::ALL, || {
            assert_eq!(
                render_text(&envelope("refs", "/r", data.clone())),
                include_str!("../tests/fixtures/refs_oracle.txt"),
            );
        });
        deviation::scoped(deviation::NONE, || {
            assert_eq!(
                render_text(&envelope("refs", "/r", data)),
                include_str!("../tests/fixtures/refs_compact.txt"),
            );
        });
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

    #[test]
    fn ls_flat_lists_symbols() {
        let data = json!({
            "dir": "/r/src", "tree": false,
            "files": [
                {"relativePath": "src/a.ts", "symbolCount": 2, "totalTokens": 40, "symbols": ["function a (exported)", "class B"], "depth": 0},
                {"relativePath": "src/z.ts", "symbolCount": 0, "totalTokens": 3, "symbols": [], "depth": 0}
            ]
        });
        assert_eq!(
            render_text(&envelope("ls", "/r", data)),
            "src/a.ts  (2 symbols, ~40 tokens)\n  function a (exported), class B\nsrc/z.ts  (0 symbols, ~3 tokens)\n"
        );
    }

    #[test]
    fn ls_tree_is_relative_to_the_listed_directory() {
        let files = json!([
            {"relativePath": "src/a.ts", "symbolCount": 1, "totalTokens": 5, "symbols": [], "depth": 0},
            {"relativePath": "src/x/y/b.ts", "symbolCount": 2, "totalTokens": 6, "symbols": [], "depth": 2},
            {"relativePath": "src/x/y/c.ts", "symbolCount": 3, "totalTokens": 7, "symbols": [], "depth": 2},
            {"relativePath": "src/x/d.ts", "symbolCount": 4, "totalTokens": 8, "symbols": [], "depth": 1}
        ]);
        let data = json!({"dir": "/r/src", "tree": true, "files": files});
        assert_eq!(
            render_text(&envelope("ls", "/r", data)),
            "a.ts  (1 symbols, ~5 tokens)\nx/\n  y/\n    b.ts  (2 symbols, ~6 tokens)\n    c.ts  (3 symbols, ~7 tokens)\n  d.ts  (4 symbols, ~8 tokens)\n"
        );
        let from_root = json!({"dir": "/r", "tree": true, "files": files});
        assert_eq!(
            render_text(&envelope("ls", "/r", from_root))
                .lines()
                .take(3)
                .collect::<Vec<_>>(),
            ["src/", "  a.ts  (1 symbols, ~5 tokens)", "  x/"]
        );
    }

    #[test]
    fn relative_paths_follow_node() {
        assert_eq!(relative_path("/r", "/r"), "");
        assert_eq!(relative_path("/r", "/r/a/b"), "a/b");
        assert_eq!(relative_path("/r/a", "/r/b"), "../b");
        assert_eq!(relative_path("/r/a", "/r"), "..");
    }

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

    #[test]
    fn ls_shows_token_counts_only_for_unparsed_files() {
        let data = json!({"dir": "/r", "tree": false, "files": [
            {"relativePath": "a.ts", "symbolCount": 1, "totalTokens": 5, "symbols": [], "depth": 0, "parsed": true},
            {"relativePath": "README.md", "symbolCount": 0, "totalTokens": 9, "symbols": [], "depth": 0, "parsed": false}
        ]});
        assert_eq!(
            render_text(&envelope("ls", "/r", data)),
            "a.ts  (1 symbols, ~5 tokens)\nREADME.md  (~9 tokens, no symbols)\n"
        );
    }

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
    fn embed_text_uses_to_fixed_seconds() {
        let data = |elapsed: f64| {
            json!({"model": "fake", "dtype": "q8", "device": "cpu", "batchSize": 1, "dim": 16, "embedded": 39, "reused": 0, "total": 39,
                   "elapsedMs": elapsed})
        };
        // E01.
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

    #[test]
    fn query_explain_prints_ranks_and_dense_sim_with_to_fixed() {
        // D07 (the first two lines) and H15's file line; `0.125` checks round half up.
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

    #[test]
    fn reindex_and_cache_text() {
        assert_eq!(
            render_text(&envelope(
                "reindex",
                "/r",
                json!({"indexed": 2, "elapsedMs": 4})
            )),
            "Reindexed 2 files in 4ms. Cache saved.\n"
        );
        assert_eq!(
            render_text(&envelope(
                "cache",
                "/r",
                json!({"action": "list", "indexes": [], "removed": []})
            )),
            "\n"
        );
        assert_eq!(
            render_text(&envelope(
                "cache",
                "/r",
                json!({"action": "clear", "indexes": [], "removed": ["/i/a/ace.db"]})
            )),
            "Removed 1 cached index(es).\n"
        );
    }

    #[test]
    fn cache_text_appends_envelope_warnings() {
        let mut repo_local = envelope(
            "cache",
            "/r",
            json!({"action": "clear", "indexes": [], "removed": []}),
        );
        repo_local.warnings = vec![
            "Repo-local index /r/.ace.db is not managed by ace cache; delete it to rebuild.".into(),
        ];
        assert_eq!(
            render_text(&repo_local),
            "Removed 0 cached index(es).\nRepo-local index /r/.ace.db is not managed by ace cache; delete it to rebuild.\n"
        );
    }

    #[test]
    fn unknown_commands_render_a_bare_newline() {
        assert_eq!(render_text(&envelope("debug", "/r", json!({}))), "\n");
    }
}
