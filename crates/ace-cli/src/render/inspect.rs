//! `ace inspect` text.

use super::{array, field};
use ace_core::text::js_trim_end;
use serde_json::Value;

/// One file: its content as rendered. Several files (`data.files`): each file's content, or
/// `<path>: <error message>` for a file that failed, in the order given and separated by `---`
/// lines, then a closing line naming the files the output limit left out.
pub(super) fn render_inspect(data: &Value) -> String {
    let Some(files) = data.get("files").and_then(Value::as_array) else {
        return field(data, "content");
    };
    let blocks: Vec<String> = files
        .iter()
        .map(|entry| match entry.get("data") {
            Some(file) => js_trim_end(&field(file, "content")).to_string(),
            None => format!(
                "{}: {}",
                field(entry, "path"),
                entry
                    .get("error")
                    .map_or_else(String::new, |error| field(error, "message"))
            ),
        })
        .collect();
    let omitted: Vec<&str> = array(data, "omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut text = blocks.join("\n---\n");
    if !omitted.is_empty() {
        text.push_str("\n\n");
        text.push_str(&ace_engine::commands::omitted_line(&omitted));
    }
    text
}

#[cfg(test)]
mod tests {
    use crate::render::render_text;
    use crate::render::tests::envelope;
    use serde_json::json;

    #[test]
    fn several_files_print_in_order_with_errors_and_the_left_out_line() {
        let envelope = envelope(
            "inspect",
            "/r",
            json!({
                "level": "L0",
                "files": [
                    {"path": "a.ts", "data": {"file": "a.ts", "level": "L0", "content": "a.ts  (~5 tokens full)\n\nfunction a\n\n"}, "stats": {}},
                    {"path": "nope.ts", "error": {"code": "not_found", "message": "File not found: /r/nope.ts"}},
                    {"path": "b.ts", "data": {"file": "b.ts", "level": "L0", "content": "b.ts  (~3 tokens full)"}, "stats": {}},
                ],
                "omitted": ["c.ts", "d.ts"],
            }),
        );
        let text = render_text(&envelope);
        assert_eq!(
            text,
            format!(
                "a.ts  (~5 tokens full)\n\nfunction a\n---\nnope.ts: File not found: /r/nope.ts\n---\nb.ts  (~3 tokens full)\n\n{}\n",
                ace_engine::commands::omitted_line(&["c.ts", "d.ts"])
            )
        );
        assert!(text.contains("2 more file(s) not inspected"), "{text}");
        assert!(text.contains(": c.ts, d.ts."), "{text}");
    }
}
