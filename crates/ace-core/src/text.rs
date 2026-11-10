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
    let rounded = if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    };
    if rounded == 0.0 && (value < 0.0 || (value == 0.0 && value.is_sign_negative())) {
        // JavaScript yields -0 for values in [-0.5, 0).
        -0.0
    } else {
        rounded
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

    /// Every character JavaScript's `\s` / `trim` treats as whitespace.
    fn js_whitespace_chars() -> Vec<char> {
        let mut chars = vec![
            '\t', '\n', '\u{0B}', '\u{0C}', '\r', ' ', '\u{A0}', '\u{1680}',
        ];
        chars.extend('\u{2000}'..='\u{200A}');
        chars.extend([
            '\u{2028}', '\u{2029}', '\u{202F}', '\u{205F}', '\u{3000}', '\u{FEFF}',
        ]);
        chars
    }

    #[test]
    fn trim_strips_every_javascript_whitespace_character() {
        let chars = js_whitespace_chars();
        assert_eq!(chars.len(), 25);
        for c in chars {
            let text = format!("{c}x{c}");
            assert_eq!(js_trim(&text), "x", "U+{:04X}", c as u32);
            assert_eq!(js_trim_end(&text), format!("{c}x"), "U+{:04X}", c as u32);
            assert_eq!(js_trim(&c.to_string()), "", "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn trim_keeps_characters_javascript_does_not_strip() {
        // U+0085 is Rust whitespace but not JavaScript whitespace; the others are
        // neighbours of the stripped ranges (U+180E and U+200B are not whitespace in modern JS).
        for c in [
            '\u{85}', '\u{180E}', '\u{200B}', '\u{2060}', '\u{FFFE}', '\u{1F}', '\u{21}', 'x',
        ] {
            let text = format!("{c}x{c}");
            assert_eq!(js_trim(&text), text, "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn whitespace_class_compiles_and_matches_exactly_the_javascript_set() {
        let pattern = format!("^[{JS_WHITESPACE_CLASS}]$");
        let re = regex::Regex::new(&pattern).expect("class compiles");
        let expected = js_whitespace_chars();
        for c in expected.iter() {
            assert!(
                re.is_match(&c.to_string()),
                "U+{:04X} should match",
                *c as u32
            );
        }
        let mut matched = 0;
        for code in 0..=0x10FFFFu32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            if re.is_match(&c.to_string()) {
                matched += 1;
                assert!(expected.contains(&c), "U+{code:04X} must not match");
            }
        }
        assert_eq!(matched, expected.len());
    }

    #[test]
    fn lower_and_code_point_order() {
        assert_eq!(js_lower("AbC\u{130}"), "abci\u{307}");
        assert_eq!(compare_code_points("a", "b"), Ordering::Less);
        // Code-point order (unlike UTF-16 order) puts the astral character after U+FF5E.
        assert_eq!(compare_code_points("\u{FF5E}", "\u{1F600}"), Ordering::Less);
    }

    #[test]
    fn utf16_len_examples() {
        assert_eq!(utf16_len("\u{1F600}"), 2);
        assert_eq!(utf16_len(""), 0);
        assert_eq!(utf16_len("\u{FF5E}"), 1);
    }

    #[test]
    fn round_examples_from_the_contract() {
        // JavaScript gives -0 for these; the sign is observable when serialised.
        assert!(js_round(-0.5).is_sign_negative());
        assert!(js_round(-0.4).is_sign_negative());
        assert!(js_round(-0.0).is_sign_negative());
        assert!(!js_round(0.4).is_sign_negative());
        assert_eq!(js_round(-0.5), 0.0);
        assert_eq!(js_round(0.5), 1.0);
        assert_eq!(js_round(1.5), 2.0);
        assert_eq!(js_round(-1.5), -1.0);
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
        assert_eq!(js_round(f64::INFINITY), f64::INFINITY);
        assert!(js_round(f64::NAN).is_nan());
    }
}
