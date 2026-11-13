//! Doc comments and the JavaScript-regex text helpers the extractors share. Packet P3 (unit C).
//! Oracle: `parser.ts:159-252` (doc comments), `465-467` (`normalizeWhitespace`).
//!
//! Every `\s` in the oracle's regexes is JavaScript whitespace (`ace_core::text::JS_WHITESPACE_CLASS`),
//! every `.` excludes the JavaScript line terminators, and `$` (no `m` flag) is end of input.

use std::sync::LazyLock;

use ace_core::deviation::{self, Deviation};
use ace_core::text::{JS_WHITESPACE_CLASS, js_trim, js_trim_end, utf16_len};
use regex::Regex;

/// Builds a regex from a template where `\s` is written `{ws}` and `.` is written `{dot}`.
#[expect(
    clippy::panic,
    reason = "the templates are fixed strings in this crate; a bad one fails every test"
)]
pub(crate) fn js_regex(template: &str) -> Regex {
    let pattern = template
        .replace("{ws}", &format!("[{JS_WHITESPACE_CLASS}]"))
        .replace("{dot}", "[^\\n\\r\\u{2028}\\u{2029}]");
    match Regex::new(&pattern) {
        Ok(regex) => regex,
        // The templates are fixed strings in this crate, so this is a programming error that
        // every unit test would hit at once.
        Err(error) => panic!("invalid built-in regex {template:?}: {error}"),
    }
}

static WS_RUN: LazyLock<Regex> = LazyLock::new(|| js_regex("{ws}+"));

/// `text.replace(/\s+/g, " ")`.
pub(crate) fn collapse_whitespace(text: &str) -> String {
    WS_RUN.replace_all(text, " ").into_owned()
}

/// `normalizeWhitespace`: `text.replace(/\s+/g, " ").trim()`.
pub(crate) fn normalize_whitespace(text: &str) -> String {
    js_trim(&collapse_whitespace(text)).to_owned()
}

/// `text.replace(regex, "")` for a non-global regex: removes the first match only.
pub(crate) fn remove_first(regex: &Regex, text: &str) -> String {
    regex.replacen(text, 1, "").into_owned()
}

/// `^#\s*(include|define|...)\b`.
fn is_c_preprocessor_line(text: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        js_regex(
            "^#{ws}*(include|define|undef|if|ifdef|ifndef|elif|else|endif|pragma|error|warning|line)([^A-Za-z0-9_]|$)",
        )
    });
    RE.is_match(text)
}

/// `isLineComment`.
fn is_line_comment(text: &str) -> bool {
    if text.starts_with("//") {
        return true;
    }
    if text.starts_with('#') {
        return !text.starts_with("#!") && !text.starts_with("#[") && !is_c_preprocessor_line(text);
    }
    false
}

/// `isRulerComment`.
fn is_ruler_comment(text: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^(//|/\*|#)[-=*/#~_+ ]*(\*/)?$"));
    RE.is_match(text) && utf16_len(text) > 2
}

/// `extractTrailingDocComment`: a trailing Doxygen comment on the symbol's own line.
pub(crate) fn extract_trailing_doc_comment(line: Option<&str>) -> Option<String> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| js_regex(r"//[!/]<{ws}*({dot}*?){ws}*$|/\*[!*]<{ws}*({dot}*?){ws}*\*/"));
    let line = line?;
    if line.is_empty() {
        return None;
    }
    let caps = RE.captures(line)?;
    let text = caps.get(1).or_else(|| caps.get(2))?.as_str();
    if text.is_empty() {
        return None;
    }
    Some(js_trim(text).to_owned())
}

/// A `#` line that is code, not a comment: a C# directive `is_c_preprocessor_line` does not know
/// (`#region`, `#endregion`, `#nullable`), `#name` followed by `=`, `;`, `(`, `{` or nothing (a
/// JavaScript private member), or a line ending in `{`, `}` or `;` (a CSS id rule).
fn is_hash_code_line(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('#') else {
        return false;
    };
    if text.ends_with(['{', '}', ';']) {
        return true;
    }
    if ["region", "endregion", "nullable"]
        .iter()
        .any(|directive| rest.starts_with(directive))
    {
        return true;
    }
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$') {
        return false;
    }
    let after = rest.trim_start_matches(|c: char| {
        c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '-'
    });
    let after = js_trim(after);
    after.is_empty() || after.starts_with(['=', ';', '(', '{'])
}

/// `text` (trimmed) is exactly one `/* ... */` or `<!-- ... -->` comment.
fn is_whole_block_comment(text: &str) -> bool {
    let (opener, closer) = if text.starts_with("/*") {
        ("/*", "*/")
    } else if text.starts_with("<!--") {
        ("<!--", "-->")
    } else {
        return false;
    };
    text[opener.len()..]
        .find(closer)
        .is_some_and(|at| opener.len() + at + closer.len() == text.len())
}

fn is_block_comment_end(text: &str) -> bool {
    text.contains("*/") || text.contains("-->")
}

fn is_block_comment_start(text: &str) -> bool {
    text.contains("/*") || text.contains("<!--")
}

/// `extractLeadingDocComment(source, lineStart)`, with the source already split into lines.
pub(crate) fn extract_leading_doc_comment(lines: &[&str], line_start: u32) -> Option<String> {
    let end = line_start as i64 - 2;
    if end < 0 {
        return None;
    }
    let end = end as usize;
    let line_at = |i: usize| -> &str { lines.get(i).copied().unwrap_or("") };

    if js_trim(line_at(end)).is_empty() {
        return None;
    }

    if is_line_comment(js_trim(line_at(end))) {
        let mut start = end;
        while start > 0 && is_line_comment(js_trim(line_at(start - 1))) {
            start -= 1;
        }
        // Deviation `X3-doc`: the oracle also requires a blank line (or the file start) above the
        // run, so a documented member directly after code lost its doc.
        // `isLineComment` also takes C# `#region` and JavaScript `#field;` lines, which are code;
        // a run after code that holds one is no doc.
        let after_code = start > 0 && !js_trim(line_at(start - 1)).is_empty();
        if after_code
            && (!deviation::active(Deviation::X3Doc)
                || (start..=end).any(|i| is_hash_code_line(js_trim(line_at(i)))))
        {
            return None;
        }
        let doc_lines: Vec<&str> = (start..=end)
            .map(line_at)
            .filter(|line| !is_ruler_comment(js_trim(line)))
            .collect();
        if doc_lines.is_empty() {
            return None;
        }
        if after_code {
            deviation::fired(Deviation::X3Doc);
        }
        return Some(js_trim_end(&doc_lines.join("\n")).to_owned());
    }

    if is_block_comment_end(js_trim(line_at(end))) {
        let mut start = end as i64;
        while start >= 0 {
            let trimmed = js_trim(line_at(start as usize));
            if trimmed.is_empty() {
                return None;
            }
            if is_block_comment_start(trimmed) {
                break;
            }
            start -= 1;
        }
        if start < 0 {
            return None;
        }
        let start = start as usize;
        let joined = (start..=end).map(line_at).collect::<Vec<_>>().join("\n");
        // Deviation `X3-doc`, as above, for a block that is one whole comment only: it opens its
        // first line and its first closer ends the last line. Otherwise the lines hold code (in
        // `int a; /* count */` the comment is `a`'s; `/\..*/;` is a regex literal).
        if start > 0 && !js_trim(line_at(start - 1)).is_empty() {
            if !is_whole_block_comment(js_trim(&joined)) || !deviation::active(Deviation::X3Doc) {
                return None;
            }
            deviation::fired(Deviation::X3Doc);
        }
        return Some(js_trim_end(&joined).to_owned());
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_follows_javascript() {
        assert_eq!(normalize_whitespace("  a\u{FEFF}\t b \u{85}"), "a b \u{85}");
    }

    #[test]
    fn trailing_doxygen() {
        assert_eq!(
            extract_trailing_doc_comment(Some("int x; ///< The x.  ")),
            Some("The x.".into())
        );
        assert_eq!(
            extract_trailing_doc_comment(Some("int y; /**< Why */")),
            Some("Why".into())
        );
        assert_eq!(extract_trailing_doc_comment(Some("int z; ///<")), None);
    }

    #[test]
    fn leading_comment_runs() {
        let lines = ["", "// one", "// two", "int a;"];
        assert_eq!(
            extract_leading_doc_comment(&lines, 4),
            Some("// one\n// two".into())
        );
        let lines = ["x", "// one", "int a;"];
        let oracle = deviation::scoped(deviation::ALL, || extract_leading_doc_comment(&lines, 3));
        assert_eq!(oracle, None);
        let lines = ["/**", " * doc", " */", "int a;"];
        assert_eq!(
            extract_leading_doc_comment(&lines, 4),
            Some("/**\n * doc\n */".into())
        );
        let lines = ["#include <x>", "int a;"];
        assert_eq!(extract_leading_doc_comment(&lines, 2), None);
    }

    /// Deviation `X3-doc` (owner A6): a comment run or block directly after a line of code is the
    /// next symbol's doc, and fires; the oracle path rejects it. A block comment that shares its
    /// first line with code stays rejected.
    #[test]
    fn doc_directly_after_code() {
        let only_doc = deviation::ALL & !Deviation::X3Doc.bit();
        let cases: [(&[&str], u32, Option<&str>); 11] = [
            (
                &["x = 1", "# one", "# two", "def f(): pass"],
                4,
                Some("# one\n# two"),
            ),
            (&["int a;", "/// doc g", "int g();"], 3, Some("/// doc g")),
            (
                &["  x = 1;", "  /**", "   * Doc m.", "   */", "  m() {}"],
                5,
                Some("  /**\n   * Doc m.\n   */"),
            ),
            (
                &["int a;", "<!-- note -->", "<p>"],
                3,
                Some("<!-- note -->"),
            ),
            (&["struct S {", "  int a; /* count */", "  int b;"], 3, None),
            (&["x", "// ----------", "int a;"], 3, None),
            (&["}", "#region Types", "class A {}"], 3, None),
            (&["}", "#app div.item { color: red; }", ".b {}"], 3, None),
            (
                &[
                    "class A {",
                    "  #o;",
                    "  #raw = null;",
                    "  // state",
                    "  m() {}",
                ],
                5,
                None,
            ),
            (
                &["x = 1", "#Doc for f.", "def f(): pass"],
                3,
                Some("#Doc for f."),
            ),
            (
                &[
                    "x;",
                    "/**",
                    "* Constants",
                    "*/",
                    "const a = /[^.]*/;",
                    "const b = /\\..*/;",
                    "f();",
                ],
                7,
                None,
            ),
        ];
        for (lines, line_start, expected) in cases {
            let (fixed, fires) = deviation::capture(|| {
                deviation::scoped(only_doc, || extract_leading_doc_comment(lines, line_start))
            });
            assert_eq!(fixed.as_deref(), expected, "{lines:?}");
            let fired = !fires.is_empty();
            assert_eq!(fired, expected.is_some(), "{lines:?} {fires:?}");
            let oracle = deviation::scoped(deviation::ALL, || {
                extract_leading_doc_comment(lines, line_start)
            });
            assert_eq!(oracle, None, "{lines:?}");
        }
        // A blank line or the file start above: unchanged, no fire.
        let lines = ["x", "", "// one", "int a;"];
        let (fixed, fires) = deviation::capture(|| {
            deviation::scoped(only_doc, || extract_leading_doc_comment(&lines, 4))
        });
        assert_eq!(fixed.as_deref(), Some("// one"));
        assert!(fires.is_empty());
    }
}
