//! JavaScript-compatible text helpers.

use std::cmp::Ordering;

/// JavaScript whitespace as a regex character-class body (for building `regex` patterns).
pub const JS_WHITESPACE_CLASS: &str = "\\t\\n\\x0B\\x0C\\r \\u{A0}\\u{1680}\\u{2000}-\\u{200A}\\u{2028}\\u{2029}\\u{202F}\\u{205F}\\u{3000}\\u{FEFF}";

/// True for the characters JavaScript's `trim` strips (U+FEFF yes, U+0085 no).
pub fn is_js_whitespace(c: char) -> bool {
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

/// JavaScript `Number.prototype.toString()` (radix 10): shortest round-trip digits, decimal
/// notation when `1e-7 <= |x| < 1e21`, else exponent form (`1e-7`, `1.5e+21`). `-0` prints `0`.
pub fn js_number_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // Rust's `{:e}` without precision prints the shortest digits that round-trip.
    let exp_form = format!("{:e}", value.abs());
    let (mantissa, exponent) = exp_form.split_once('e').unwrap_or((&exp_form, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let k = digits.len() as i64;
    // value = 0.d1d2..dk × 10^n
    let n = exponent.parse::<i64>().unwrap_or(0) + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e_sign = if e >= 0 { "+" } else { "-" };
        let head = if k == 1 {
            digits.to_string()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        format!("{head}e{e_sign}{}", e.abs())
    };
    format!("{sign}{body}")
}

/// JavaScript `Number.prototype.toFixed(digits)`: the exact value of the double rounded half up
/// (away from zero) at `digits` decimals; a negative value gets `-` (so `-0.001` gives `-0.00`
/// while `-0` gives `0.00`); `|x| >= 1e21` prints as [`js_number_string`].
pub fn js_to_fixed(value: f64, digits: u32) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.abs() >= 1e21 || value.is_infinite() {
        return js_number_string(value);
    }
    let (sign, magnitude) = if value < 0.0 {
        ("-", -value)
    } else {
        ("", value.abs())
    };
    // 1100 decimals hold every double's exact expansion (at most 1074 fractional digits).
    let exact = format!("{magnitude:.1100}");
    let (integer, fraction) = exact.split_once('.').unwrap_or((&exact, ""));
    let digits = digits as usize;
    let mut kept: Vec<u8> = integer
        .bytes()
        .chain(fraction.bytes().take(digits))
        .collect();
    if fraction
        .as_bytes()
        .get(digits)
        .is_some_and(|next| *next >= b'5')
    {
        // Round half up: carry through the kept digits.
        let mut index = kept.len();
        loop {
            if index == 0 {
                kept.insert(0, b'1');
                break;
            }
            index -= 1;
            if kept[index] == b'9' {
                kept[index] = b'0';
            } else {
                kept[index] += 1;
                break;
            }
        }
    }
    let text = String::from_utf8(kept).unwrap_or_default();
    let split = text.len() - digits;
    if digits == 0 {
        format!("{sign}{text}")
    } else {
        format!("{sign}{}.{}", &text[..split], &text[split..])
    }
}

/// UTF-16 units sampled from the start of a text by [`looks_minified_text`].
const MINIFIED_SAMPLE_CHARS: usize = 64 * 1024;
/// A line longer than this, in UTF-16 units, is a minified-looking line.
const MINIFIED_LONG_LINE_CHARS: usize = 2000;
/// Average sampled line length above which a text with a long line is minified.
const MINIFIED_AVERAGE_LINE_CHARS: f64 = 500.0;

/// Whether code text looks minified or generated: some line over 2,000 UTF-16 units and an
/// average line over 500, over the first 65,536 units. Used for whole `.js`/`.css` files and
/// for inline `<script>`/`<style>` blocks.
pub fn looks_minified_text(text: &str) -> bool {
    // Sample the first 65,536 UTF-16 units, as JavaScript's `slice`: an astral character that
    // straddles the limit contributes its first unit only.
    let mut sample_len = 0usize;
    let mut lines = 1usize;
    let mut line_len = 0usize;
    let mut long_line = false;
    'chars: for character in text.chars() {
        let width = character.len_utf16();
        let mut take = width;
        if sample_len + width > MINIFIED_SAMPLE_CHARS {
            take = MINIFIED_SAMPLE_CHARS - sample_len;
            if take == 0 {
                break 'chars;
            }
        }
        if character == '\n' {
            long_line |= line_len > MINIFIED_LONG_LINE_CHARS;
            lines += 1;
            line_len = 0;
        } else {
            line_len += take;
        }
        sample_len += take;
        if take < width {
            break 'chars;
        }
    }
    long_line |= line_len > MINIFIED_LONG_LINE_CHARS;
    if !long_line {
        return false;
    }
    sample_len as f64 / lines as f64 > MINIFIED_AVERAGE_LINE_CHARS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_fixed_rounds_the_exact_value_half_up() {
        assert_eq!(js_to_fixed(0.125, 2), "0.13");
        assert_eq!(js_to_fixed(0.25, 1), "0.3");
        assert_eq!(js_to_fixed(-0.001, 2), "-0.00");
        assert_eq!(js_to_fixed(-0.0, 2), "0.00");
        assert_eq!(js_to_fixed(0.295, 2), "0.29");
        assert_eq!(js_to_fixed(1e20, 2), "100000000000000000000.00");
        assert_eq!(js_to_fixed(1e21, 2), "1e+21");
        assert_eq!(js_to_fixed(0.29991122606338466, 2), "0.30");
        assert_eq!(js_to_fixed(0.24131457989819, 2), "0.24");
        assert_eq!(js_to_fixed(0.0, 1), "0.0");
        assert_eq!(js_to_fixed(0.25 / 1.0, 1), "0.3");
        assert_eq!(js_to_fixed(0.05, 1), "0.1");
        assert_eq!(js_to_fixed(9.96, 1), "10.0");
        assert_eq!(js_to_fixed(99.5, 0), "100");
        assert_eq!(js_to_fixed(1.005, 2), "1.00");
        assert_eq!(js_to_fixed(-1.5, 0), "-2");
        assert_eq!(js_to_fixed(2.5, 0), "3");
        assert_eq!(js_to_fixed(f64::NAN, 2), "NaN");
        assert_eq!(js_to_fixed(1234.5678, 3), "1234.568");
    }

    #[test]
    fn number_string_follows_javascript() {
        assert_eq!(js_number_string(1e-5), "0.00001");
        assert_eq!(js_number_string(1e-7), "1e-7");
        assert_eq!(js_number_string(1.5e21), "1.5e+21");
        assert_eq!(js_number_string(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(js_number_string(1e21), "1e+21");
        assert_eq!(js_number_string(1e20), "100000000000000000000");
        assert_eq!(js_number_string(123.456), "123.456");
        assert_eq!(js_number_string(-0.000001), "-0.000001");
        assert_eq!(js_number_string(1.25e-7), "1.25e-7");
        assert_eq!(js_number_string(-0.0), "0");
        assert_eq!(js_number_string(10.0), "10");
        assert_eq!(js_number_string(27.348425709081447), "27.348425709081447");
        assert_eq!(
            js_number_string(-0.028037069212547117),
            "-0.028037069212547117"
        );
        assert_eq!(js_number_string(5e-324), "5e-324");
        assert_eq!(js_number_string(f64::MAX), "1.7976931348623157e+308");
        assert_eq!(js_number_string(f64::INFINITY), "Infinity");
    }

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
