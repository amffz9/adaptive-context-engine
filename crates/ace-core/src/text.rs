//! JavaScript-compatible text helpers. Contract: `plans/rust-port/contracts/core-text.md`.
//! Owned by packet P1. Public signatures are fixed; fill the bodies and add tests.

use std::cmp::Ordering;

/// JavaScript whitespace as a regex character-class body (for building `regex` patterns).
pub const JS_WHITESPACE_CLASS: &str = "\\t\\n\\x0B\\x0C\\r \\u{A0}\\u{1680}\\u{2000}-\\u{200A}\\u{2028}\\u{2029}\\u{202F}\\u{205F}\\u{3000}\\u{FEFF}";

/// `String.prototype.trim`: strips the JavaScript whitespace set (U+FEFF yes, U+0085 no).
pub fn js_trim(text: &str) -> &str {
    let _ = text;
    unimplemented!("packet P1")
}

/// `String.prototype.trimEnd`.
pub fn js_trim_end(text: &str) -> &str {
    let _ = text;
    unimplemented!("packet P1")
}

/// Length in UTF-16 code units (JavaScript `.length`).
pub fn utf16_len(text: &str) -> usize {
    let _ = text;
    unimplemented!("packet P1")
}

/// JavaScript `Math.round`: halves round toward +infinity, exact for every double.
pub fn js_round(value: f64) -> f64 {
    let _ = value;
    unimplemented!("packet P1")
}

/// Code-point order (equal to UTF-8 byte order).
pub fn compare_code_points(a: &str, b: &str) -> Ordering {
    let _ = (a, b);
    unimplemented!("packet P1")
}

/// JavaScript `toLowerCase`.
pub fn js_lower(text: &str) -> String {
    let _ = text;
    unimplemented!("packet P1")
}
