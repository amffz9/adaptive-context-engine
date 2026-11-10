//! JavaScript-compatible text helpers. Contract: `plans/rust-port/contracts/core-text.md`.
//! Owned by packet P1. Public signatures are fixed; fill the bodies and add tests.

use std::cmp::Ordering;

/// JavaScript whitespace as a regex character-class body (for building `regex` patterns).
pub const JS_WHITESPACE_CLASS: &str = "\\t\\n\\x0B\\x0C\\r \\u{A0}\\u{1680}\\u{2000}-\\u{200A}\\u{2028}\\u{2029}\\u{202F}\\u{205F}\\u{3000}\\u{FEFF}";

/// True for the characters JavaScript's `trim` strips (U+FEFF yes, U+0085 no).
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim`: strips the JavaScript whitespace set (U+FEFF yes, U+0085 no).
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// `String.prototype.trimEnd`.
pub fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_whitespace)
}

/// Length in UTF-16 code units (JavaScript `.length`).
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// JavaScript `Math.round`: halves round toward +infinity, exact for every double.
pub fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

/// Code-point order (equal to UTF-8 byte order).
pub fn compare_code_points(a: &str, b: &str) -> Ordering {
    a.cmp(b)
}

/// JavaScript `toLowerCase`.
pub fn js_lower(text: &str) -> String {
    text.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_follows_javascript() {
        assert_eq!(js_trim("\u{FEFF}x\u{FEFF}"), "x");
        assert_eq!(js_trim("\u{85}x"), "\u{85}x");
        assert_eq!(js_trim_end(" x \u{3000}\n"), " x");
        assert_eq!(js_trim("\u{A0}\u{2028}x\u{2029}"), "x");
    }

    #[test]
    fn utf16_len_counts_astral_twice() {
        assert_eq!(utf16_len("a\u{1F600}"), 3);
    }

    #[test]
    fn round_matches_math_round() {
        assert_eq!(js_round(0.499_999_999_999_999_94), 0.0);
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(-0.4), 0.0);
    }
}
