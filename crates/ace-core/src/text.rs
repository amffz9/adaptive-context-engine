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

/// JavaScript `Number(string)` (ECMAScript `StringToNumber`): the JavaScript whitespace set is
/// trimmed; the empty string is `0`; `0x`/`0o`/`0b` (either case) integer literals without a sign;
/// a decimal literal with an optional sign, digits, `.`, exponent, or `Infinity`; anything else
/// (numeric separators, `inf`, `nan`, a signed hex literal, ...) is NaN. Correctly rounded.
pub fn js_number(text: &str) -> f64 {
    let text = js_trim(text);
    if text.is_empty() {
        return 0.0;
    }
    let bytes = text.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'0' {
        let bits = match bytes[1] {
            b'x' | b'X' => Some(4),
            b'o' | b'O' => Some(3),
            b'b' | b'B' => Some(1),
            _ => None,
        };
        if let Some(bits) = bits {
            return power_of_two_radix(&text[2..], bits).unwrap_or(f64::NAN);
        }
    }
    let (sign, unsigned) = match bytes[0] {
        b'+' => (1.0, &text[1..]),
        b'-' => (-1.0, &text[1..]),
        _ => (1.0, text),
    };
    if unsigned == "Infinity" {
        return sign * f64::INFINITY;
    }
    if !is_unsigned_decimal_literal(unsigned) {
        return f64::NAN;
    }
    // The grammar is checked above, so Rust's (correctly rounded) parser sees only forms it shares
    // with JavaScript.
    unsigned
        .parse::<f64>()
        .map_or(f64::NAN, |value| sign * value)
}

/// `StrUnsignedDecimalLiteral` without `Infinity`: `digits [. digits?] [exp]` or `. digits [exp]`.
fn is_unsigned_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let integer = digits(0);
    let mut index = integer;
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        fraction = digits(index + 1);
        index += 1 + fraction;
    }
    if integer == 0 && fraction == 0 {
        return false;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let exponent = digits(index);
        if exponent == 0 {
            return false;
        }
        index += exponent;
    }
    index == bytes.len()
}

/// The value of hex, octal or binary digits (`bits` per digit), correctly rounded to a double.
fn power_of_two_radix(digits: &str, bits: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let radix = 1u32 << bits;
    // Keep the leading 124 significant bits exactly; any non-zero digit past them only matters as
    // a sticky bit, far below the 53-bit significand, so one rounding of the u128 is exact.
    let mut mantissa: u128 = 0;
    let mut used = 0u32;
    let mut dropped = 0i32;
    let mut sticky = false;
    for c in digits.chars() {
        let digit = c.to_digit(radix)?;
        if used == 0 && digit == 0 {
            continue;
        }
        if used + bits <= 124 {
            mantissa = (mantissa << bits) | u128::from(digit);
            used = if used == 0 {
                32 - digit.leading_zeros()
            } else {
                used + bits
            };
        } else {
            dropped = dropped.saturating_add(i32::try_from(bits).unwrap_or(4));
            sticky |= digit != 0;
        }
    }
    if sticky {
        mantissa |= 1;
    }
    // `u128 as f64` rounds to nearest, ties to even; scaling by a power of two is exact (or
    // overflows to Infinity, as JavaScript does).
    Some(mantissa as f64 * 2f64.powi(dropped))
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

    fn same(actual: f64, expected: f64) -> bool {
        (actual.is_nan() && expected.is_nan())
            || (actual == expected && actual.is_sign_negative() == expected.is_sign_negative())
    }

    #[test]
    fn js_number_follows_string_to_number() {
        let cases: &[(&str, f64)] = &[
            ("", 0.0),
            ("   ", 0.0),
            ("\u{FEFF}\u{3000}\n", 0.0),
            ("0", 0.0),
            ("-0", -0.0),
            ("+0", 0.0),
            ("100", 100.0),
            (" 100 ", 100.0),
            ("\u{A0}42\u{2029}", 42.0),
            ("007", 7.0),
            ("08", 8.0),
            ("1.5", 1.5),
            ("1.", 1.0),
            (".5", 0.5),
            ("+.5", 0.5),
            ("-.5e1", -5.0),
            ("1e3", 1000.0),
            ("1E+3", 1000.0),
            ("1e-3", 0.001),
            ("1e999", f64::INFINITY),
            ("-1e999", f64::NEG_INFINITY),
            ("1e-999", 0.0),
            ("Infinity", f64::INFINITY),
            ("+Infinity", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("0x0", 0.0),
            ("0x10", 16.0),
            ("0XfF", 255.0),
            ("0o17", 15.0),
            ("0O7", 7.0),
            ("0b101", 5.0),
            ("0B1", 1.0),
            ("0x00000000000000000000000000000000000001", 1.0),
            ("0x1fffffffffffff", 9_007_199_254_740_991.0),
            // 2^53 + 1 rounds to even (2^53); 2^53 + 3 rounds up to 2^53 + 4.
            ("0x20000000000001", 9_007_199_254_740_992.0),
            ("0x20000000000003", 9_007_199_254_740_996.0),
            ("0.1", 0.1),
            ("9007199254740993", 9_007_199_254_740_992.0),
            ("1.7976931348623157e308", f64::MAX),
        ];
        for (input, expected) in cases {
            let actual = js_number(input);
            assert!(same(actual, *expected), "{input:?}: {actual} != {expected}");
        }
        let nan = [
            "abc",
            "1_000",
            "0x",
            "0b",
            "0o",
            "0x1g",
            "0b2",
            "0o8",
            "-0x10",
            "+0x10",
            "0x1.5",
            ".",
            "+",
            "-",
            "e5",
            "1e",
            "1e+",
            "1.5.5",
            "inf",
            "infinity",
            "INFINITY",
            "NaN",
            "nan",
            "--1",
            "1 2",
            "١",
            "\u{85}1",
            "0x\u{FF10}",
            "12px",
        ];
        for input in nan {
            assert!(js_number(input).is_nan(), "{input:?} should be NaN");
        }
    }

    #[test]
    fn js_number_rounds_long_power_of_two_literals_once() {
        // 2^64 + 1 + a sticky tail past 124 bits: still rounds to 2^64.
        let long = format!("0x1{}1", "0".repeat(40));
        assert_eq!(js_number(&long), 2f64.powi(164));
        // Exactly halfway between two doubles is ties-to-even; any later non-zero digit rounds up.
        let half = format!("0x2{}{}", "0".repeat(12), "1");
        assert_eq!(js_number(&half), 2f64.powi(53));
        let above_half = format!("0x20000000000001{}1", "0".repeat(40));
        assert_eq!(
            js_number(&above_half),
            (9_007_199_254_740_994.0f64) * 2f64.powi(164)
        );
        assert_eq!(js_number(&format!("0x{}", "f".repeat(300))), f64::INFINITY);
        assert_eq!(
            js_number(&format!("0b{}", "1".repeat(53))),
            9_007_199_254_740_991.0
        );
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
