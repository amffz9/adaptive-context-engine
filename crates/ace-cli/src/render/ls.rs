//! `ace ls` text.

use super::{array, field, js_str};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Component, Path};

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

pub(super) fn render_ls(data: &Value, root: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_text;
    use crate::render::tests::envelope;

    use serde_json::json;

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
}
