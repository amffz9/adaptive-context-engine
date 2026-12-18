//! JSON and text renderers for envelopes.

mod embed;
mod grep;
mod inspect;
mod locate;
mod ls;
mod query;
mod refs;
mod search;
mod stats;

use ace_core::envelope::{Envelope, whole_float};
use ace_core::text::js_trim_end;
use serde_json::Value;

// One renderer per command; `render_text` dispatches to them.
use embed::{render_benchmark, render_embed};
use grep::render_grep;
use inspect::render_inspect;
use locate::render_locate;
use ls::render_ls;
use query::render_query;
use refs::render_refs;
use search::render_search;
use stats::render_stats;

/// 2-space pretty JSON plus a newline.
///
/// Numbers that are whole print as integers, as `JSON.stringify` does (a float `3.0` would
/// otherwise print as `3.0`).
pub fn render_json(envelope: &Envelope) -> String {
    ace_core::envelope::to_pretty_json(envelope)
}

/// Text output for a command's envelope, trimmed and newline-terminated.
///
/// A failed envelope prints its message unchanged, before any trimming.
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
        "inspect" => render_inspect(data),
        "locate" => render_locate(data, &envelope.stats),
        "grep" => render_grep(data, &envelope.stats),
        "search" => render_search(data, &envelope.stats),
        "refs" => render_refs(data, &envelope.stats),
        "query" => render_query(data),
        "ls" => render_ls(data, &envelope.root),
        "stats" => render_stats(data),
        "reindex" => ace_engine::maintenance::render_reindex_text(data),
        "cache" => cache_text(envelope),
        "uninit" => ace_engine::maintenance::render_uninit_text(data),
        "embed" => render_embed(data),
        "benchmark" => render_benchmark(data),
        _ => String::new(),
    };
    format!("{}\n", js_trim_end(&body))
}

/// `cache` text plus one line per envelope warning (a repo-local `cache clear` says why it
/// removed nothing).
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

/// One line per symbol, `<indent><file>:<line>  [export ]<signature>`. The signature already
/// names the symbol (and usually its kind: `function f(..)`, `class A`, `pub fn f(..)`), so
/// there is no separate kind/name line. `export ` is added for an exported symbol unless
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

/// `(<K> more; --max N shows more)` when `--max` cut the list.
fn push_more_line(lines: &mut Vec<String>, stats: &Value) {
    if let Some(more) = stats.get("more").and_then(Value::as_u64) {
        lines.push(format!("({more} more; --max N shows more)"));
    }
}

/// Matches the `--in` filter hid.
fn push_outside_in(lines: &mut Vec<String>, stats: &Value) {
    if let Some(hidden) = stats.get("outsideIn").and_then(Value::as_u64) {
        lines.push(format!("({hidden} more matches outside --in)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::envelope::{CliError, ErrorCode, SCHEMA_VERSION};
    use serde_json::json;

    pub(super) fn envelope(command: &str, root: &str, data: Value) -> Envelope {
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
            "Repo-local index /r/.ace/ace.db is not managed by ace cache; delete it to rebuild."
                .into(),
        ];
        assert_eq!(
            render_text(&repo_local),
            "Removed 0 cached index(es).\nRepo-local index /r/.ace/ace.db is not managed by ace cache; delete it to rebuild.\n"
        );
    }

    #[test]
    fn unknown_commands_render_a_bare_newline() {
        assert_eq!(render_text(&envelope("debug", "/r", json!({}))), "\n");
    }
}
