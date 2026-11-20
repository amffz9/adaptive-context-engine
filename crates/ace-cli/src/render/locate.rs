//! `ace locate` text.

use super::{array, field, push_more_line};
use serde_json::Value;

pub(super) fn render_locate(data: &Value, stats: &Value) -> String {
    let mut lines: Vec<String> = array(data, "results")
        .iter()
        .map(|result| field(result, "file"))
        .collect();
    push_more_line(&mut lines, stats);
    lines.join("\n")
}

#[cfg(test)]
mod tests {

    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

    #[test]
    fn locate_lists_paths() {
        let envelope = envelope(
            "locate",
            "/r",
            json!({"query": "x", "results": [{"file": "src/a.ts"}, {"file": "src/b.ts"}]}),
        );
        assert_eq!(render_text(&envelope), "src/a.ts\nsrc/b.ts\n");
    }
}
