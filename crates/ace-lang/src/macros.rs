//! C/C++ macro rules. Packet P2. Contract: `plans/rust-port/contracts/macros.md`.
//! Oracle: `src/macros.ts`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use ace_core::text::{JS_WHITESPACE_CLASS, compare_code_points, js_trim, js_trim_end, utf16_len};
use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MacroMode {
    /// `NAME`
    Empty,
    /// `NAME()`
    EmptyCall,
    /// `NAME(=)`
    Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MacroRule {
    pub name: String,
    pub mode: MacroMode,
}

/// `.ace.json` could not be used (invalid JSON, wrong shape, or a bad entry); the message is the oracle's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

const IDENT: &str = "[A-Za-z_][A-Za-z0-9_]*";
/// JavaScript `.`: anything but a line terminator.
const DOT: &str = "[^\\n\\r\\u{2028}\\u{2029}]";

/// Compiles a pattern once. A pattern that fails to compile (a programming error) never matches.
fn compile(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

fn ws() -> String {
    format!("[{JS_WHITESPACE_CLASS}]")
}

static SPEC_IDENTITY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let ws = ws();
    compile(&format!("^({IDENT})\\({ws}*={ws}*\\)$"))
});
static SPEC_EMPTY_CALL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let ws = ws();
    compile(&format!("^({IDENT})\\({ws}*\\)$"))
});
static SPEC_IDENTIFIER: LazyLock<Option<Regex>> = LazyLock::new(|| compile(&format!("^{IDENT}$")));

static SEED_EMPTY_OBJECT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let ws = ws();
    compile(&format!(
        "^{ws}*#{ws}*define{ws}+({IDENT}){ws}*(?:/[/*]{DOT}*)?$"
    ))
});
static SEED_EMPTY_CALL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let ws = ws();
    compile(&format!(
        "^{ws}*#{ws}*define{ws}+({IDENT})\\({ws}*(?:{IDENT}(?:{ws}*,{ws}*{IDENT})*)?{ws}*\\){ws}*(?:/[/*]{DOT}*)?$"
    ))
});
static SEED_IDENTITY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let ws = ws();
    compile(&format!(
        "^{ws}*#{ws}*define{ws}+({IDENT})\\({ws}*({IDENT}){ws}*\\){ws}+({IDENT}){ws}*(?:/[/*]{DOT}*)?$"
    ))
});
static LINE_BREAK: LazyLock<Option<Regex>> = LazyLock::new(|| compile("\r?\n"));

fn captures<'a>(re: &LazyLock<Option<Regex>>, text: &'a str) -> Option<regex::Captures<'a>> {
    re.as_ref().and_then(|re| re.captures(text))
}

/// `NAME` is an empty object-like macro, `NAME()` an empty call, `NAME(=)` identity; anything else is `None`.
pub fn parse_macro_spec(spec: &str) -> Option<MacroRule> {
    let trimmed = js_trim(spec);
    if let Some(caps) = captures(&SPEC_IDENTITY, trimmed) {
        return Some(MacroRule {
            name: caps[1].to_string(),
            mode: MacroMode::Identity,
        });
    }
    if let Some(caps) = captures(&SPEC_EMPTY_CALL, trimmed) {
        return Some(MacroRule {
            name: caps[1].to_string(),
            mode: MacroMode::EmptyCall,
        });
    }
    if SPEC_IDENTIFIER
        .as_ref()
        .is_some_and(|re| re.is_match(trimmed))
    {
        return Some(MacroRule {
            name: trimmed.to_string(),
            mode: MacroMode::Empty,
        });
    }
    None
}

pub fn format_macro_spec(rule: &MacroRule) -> String {
    match rule.mode {
        MacroMode::Identity => format!("{}(=)", rule.name),
        MacroMode::EmptyCall => format!("{}()", rule.name),
        MacroMode::Empty => rule.name.clone(),
    }
}

/// Rules from `<root>/.ace.json` `ignoreMacros`.
pub fn load_macro_config(root: &Path) -> Result<Vec<MacroRule>, ConfigError> {
    let Ok(bytes) = std::fs::read(root.join(".ace.json")) else {
        return Ok(Vec::new());
    };
    let raw = String::from_utf8_lossy(&bytes);
    let parsed: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|_| ConfigError(".ace.json is not valid JSON".to_string()))?;

    // A value that is not an object has no `ignoreMacros` (JavaScript reads `undefined`).
    let Some(specs) = parsed
        .as_object()
        .and_then(|object| object.get("ignoreMacros"))
    else {
        return Ok(Vec::new());
    };
    let not_strings =
        || ConfigError(".ace.json: ignoreMacros must be an array of strings".to_string());
    let items = specs.as_array().ok_or_else(not_strings)?;
    let mut strings = Vec::with_capacity(items.len());
    for item in items {
        strings.push(item.as_str().ok_or_else(not_strings)?);
    }

    let mut rules = Vec::with_capacity(strings.len());
    for spec in strings {
        match parse_macro_spec(spec) {
            Some(rule) => rules.push(rule),
            None => {
                return Err(ConfigError(format!(
                    ".ace.json: invalid ignoreMacros entry \"{spec}\" (use NAME, NAME(), or NAME(=))"
                )));
            }
        }
    }
    Ok(rules)
}

/// Rules scanned from one source file's `#define` lines.
pub fn seed_macro_rules(source: &str) -> Vec<MacroRule> {
    let mut rules = Vec::new();
    let lines: Vec<&str> = match LINE_BREAK.as_ref() {
        Some(re) => re.split(source).collect(),
        None => source.split('\n').collect(),
    };
    for line in lines {
        if !line.contains('#') {
            continue;
        }
        if js_trim_end(line).ends_with('\\') {
            continue; // multi-line body: not empty
        }

        if let Some(caps) = captures(&SEED_IDENTITY, line) {
            if caps[2] == caps[3] {
                rules.push(MacroRule {
                    name: caps[1].to_string(),
                    mode: MacroMode::Identity,
                });
            }
            continue;
        }
        if let Some(caps) = captures(&SEED_EMPTY_CALL, line) {
            rules.push(MacroRule {
                name: caps[1].to_string(),
                mode: MacroMode::EmptyCall,
            });
            continue;
        }
        if let Some(caps) = captures(&SEED_EMPTY_OBJECT, line) {
            rules.push(MacroRule {
                name: caps[1].to_string(),
                mode: MacroMode::Empty,
            });
        }
    }
    rules
}

fn mode_priority(mode: MacroMode) -> u8 {
    match mode {
        MacroMode::Identity => 2,
        MacroMode::EmptyCall => 1,
        MacroMode::Empty => 0,
    }
}

/// Earlier lists win by name; within a list identity beats empty-call beats empty; sorted by code point.
pub fn merge_macro_rules(lists: &[Vec<MacroRule>]) -> Vec<MacroRule> {
    let mut by_name: HashMap<&str, &MacroRule> = HashMap::new();
    let mut settled: HashSet<&str> = HashSet::new();
    for list in lists {
        let mut from_this_list: HashSet<&str> = HashSet::new();
        for rule in list {
            let name = rule.name.as_str();
            if settled.contains(name) {
                continue;
            }
            let replace = match by_name.get(name) {
                None => true,
                Some(current) => mode_priority(rule.mode) > mode_priority(current.mode),
            };
            if replace {
                by_name.insert(name, rule);
            }
            from_this_list.insert(name);
        }
        settled.extend(from_this_list);
    }
    let mut merged: Vec<MacroRule> = by_name.into_values().cloned().collect();
    merged.sort_by(|a, b| compare_code_points(&a.name, &b.name));
    merged
}

/// The merged rules formatted and joined with `,`.
pub fn macro_rules_key(rules: &[MacroRule]) -> String {
    merge_macro_rules(&[rules.to_vec()])
        .iter()
        .map(format_macro_spec)
        .collect::<Vec<_>>()
        .join(",")
}

/// Every code unit that is not `\n` becomes one space (an astral character becomes two).
pub(crate) fn blank(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\n' {
            out.push('\n');
        } else {
            for _ in 0..ch.len_utf16() {
                out.push(' ');
            }
        }
    }
    out
}

fn is_identifier_byte(byte: Option<&u8>) -> bool {
    byte.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Index of the `)` matching the `(` at `open`, by naive counting, or `None`.
fn matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                // `depth` is at least 1 here because scanning starts on the `(`.
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// True when `prefix` matches `^\s*#\s*define\b` (JavaScript `\s`, ASCII `\b`).
fn is_define_prefix(prefix: &str) -> bool {
    let rest = skip_ws(prefix);
    let Some(rest) = rest.strip_prefix('#') else {
        return false;
    };
    let Some(rest) = skip_ws(rest).strip_prefix("define") else {
        return false;
    };
    !rest
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn skip_ws(text: &str) -> &str {
    text.trim_start_matches(is_js_ws)
}

fn is_js_ws(c: char) -> bool {
    js_trim(c.encode_utf8(&mut [0u8; 4])).is_empty()
}

fn find_from(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| position + from)
}

/// Blanks matching macro uses, keeping every UTF-16 column (an astral character becomes two spaces).
pub fn strip_macros(source: &str, rules: &[MacroRule]) -> String {
    if rules.is_empty() {
        return source.to_string();
    }

    let mut result: Vec<u8> = source.as_bytes().to_vec();
    for rule in rules {
        let name = rule.name.as_bytes();
        // A match of the empty name never advances in the oracle; nothing sensible to strip.
        if name.is_empty() {
            continue;
        }
        let blanked_name_len = utf16_len(&rule.name);
        let mut search_from = 0usize;
        while let Some(index) = find_from(&result, name, search_from) {
            search_from = index + name.len();
            let end = index + name.len();

            // Whole-word match only.
            if (index > 0 && is_identifier_byte(result.get(index - 1)))
                || is_identifier_byte(result.get(end))
            {
                continue;
            }

            // Never strip the macro's own #define line.
            let line_start = result[..(index + 1).min(result.len())]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |p| p + 1);
            if let Ok(prefix) = std::str::from_utf8(&result[line_start..index])
                && is_define_prefix(prefix)
            {
                continue;
            }

            if rule.mode == MacroMode::Empty {
                let replacement = blank(&rule.name);
                result.splice(index..end, replacement.bytes());
                search_from = index + blanked_name_len;
                continue;
            }

            // Function-like: require `(` after spaces or tabs.
            let mut open = end;
            while matches!(result.get(open), Some(b' ' | b'\t')) {
                open += 1;
            }
            if result.get(open) != Some(&b'(') {
                continue;
            }
            let Some(close) = matching_paren(&result, open) else {
                continue;
            };

            if rule.mode == MacroMode::EmptyCall {
                let replacement = blank(&String::from_utf8_lossy(&result[index..=close]));
                result.splice(index..=close, replacement.bytes());
            } else {
                // Identity: keep the argument, blank `NAME(` and replace `)` by a space.
                result[close] = b' ';
                let replacement = blank(&String::from_utf8_lossy(&result[index..=open]));
                result.splice(index..=open, replacement.bytes());
            }
            search_from = index + blanked_name_len;
        }
    }
    String::from_utf8_lossy(&result).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, mode: MacroMode) -> MacroRule {
        MacroRule {
            name: name.to_string(),
            mode,
        }
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ace-macros-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn load_with(tag: &str, content: &str) -> Result<Vec<MacroRule>, ConfigError> {
        let dir = temp_root(tag);
        std::fs::write(dir.join(".ace.json"), content).expect("write config");
        let result = load_macro_config(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn parse_spec_forms() {
        assert_eq!(
            parse_macro_spec("CALLBACK"),
            Some(rule("CALLBACK", MacroMode::Empty))
        );
        assert_eq!(
            parse_macro_spec("DECLSPEC_NOTHROW()"),
            Some(rule("DECLSPEC_NOTHROW", MacroMode::EmptyCall))
        );
        assert_eq!(
            parse_macro_spec("CPP_11(=)"),
            Some(rule("CPP_11", MacroMode::Identity))
        );
        assert_eq!(
            parse_macro_spec("FOO( = )"),
            Some(rule("FOO", MacroMode::Identity))
        );
        assert_eq!(
            parse_macro_spec("  FOO(  )\u{FEFF}"),
            Some(rule("FOO", MacroMode::EmptyCall))
        );
        assert_eq!(parse_macro_spec("not a macro"), None);
        assert_eq!(parse_macro_spec("1FOO"), None);
        assert_eq!(parse_macro_spec(""), None);
        assert_eq!(parse_macro_spec("FOO(x)"), None);
        assert_eq!(parse_macro_spec("FOO\u{E9}"), None);
    }

    #[test]
    fn format_spec_is_inverse() {
        for spec in ["A", "A()", "A(=)"] {
            let parsed = parse_macro_spec(spec).expect("parses");
            assert_eq!(format_macro_spec(&parsed), spec);
        }
    }

    #[test]
    fn merge_earlier_lists_win_and_sorts() {
        let merged = merge_macro_rules(&[
            vec![rule("X", MacroMode::Identity)],
            vec![rule("X", MacroMode::Empty), rule("A", MacroMode::Empty)],
        ]);
        assert_eq!(
            merged,
            vec![rule("A", MacroMode::Empty), rule("X", MacroMode::Identity)]
        );
        // Settled by an earlier list even when that rule has lower priority.
        let merged = merge_macro_rules(&[
            vec![rule("X", MacroMode::Empty)],
            vec![rule("X", MacroMode::Identity)],
        ]);
        assert_eq!(merged, vec![rule("X", MacroMode::Empty)]);
        // Within one list priority wins, ties keep the first.
        let merged = merge_macro_rules(&[vec![
            rule("X", MacroMode::Empty),
            rule("X", MacroMode::Identity),
            rule("X", MacroMode::EmptyCall),
            rule("Y", MacroMode::EmptyCall),
            rule("Y", MacroMode::Empty),
        ]]);
        assert_eq!(
            merged,
            vec![
                rule("X", MacroMode::Identity),
                rule("Y", MacroMode::EmptyCall)
            ]
        );
        assert!(merge_macro_rules(&[]).is_empty());
    }

    #[test]
    fn merge_sorts_by_code_point() {
        let merged = merge_macro_rules(&[vec![
            rule("b", MacroMode::Empty),
            rule("B", MacroMode::Empty),
            rule("_", MacroMode::Empty),
            rule("a", MacroMode::Empty),
        ]]);
        let names: Vec<&str> = merged.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["B", "_", "a", "b"]);
    }

    #[test]
    fn rules_key_is_stable() {
        let merged = merge_macro_rules(&[
            vec![rule("X", MacroMode::Identity)],
            vec![rule("X", MacroMode::Empty), rule("A", MacroMode::Empty)],
        ]);
        assert_eq!(macro_rules_key(&merged), "A,X(=)");
        let mut reversed = merged.clone();
        reversed.reverse();
        assert_eq!(macro_rules_key(&reversed), "A,X(=)");
        assert_eq!(macro_rules_key(&[]), "");
        assert_eq!(
            macro_rules_key(&[rule("B", MacroMode::EmptyCall), rule("A", MacroMode::Empty)]),
            "A,B()"
        );
    }

    #[test]
    fn load_config_missing_or_unreadable_is_empty() {
        let dir = temp_root("missing");
        assert_eq!(load_macro_config(&dir), Ok(vec![]));
        std::fs::create_dir(dir.join(".ace.json")).expect("dir named like the config");
        assert_eq!(load_macro_config(&dir), Ok(vec![]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_config_reads_rules() {
        assert_eq!(
            load_with("ok", r#"{"ignoreMacros": ["A", "B()", " C(=) "]}"#),
            Ok(vec![
                rule("A", MacroMode::Empty),
                rule("B", MacroMode::EmptyCall),
                rule("C", MacroMode::Identity)
            ])
        );
    }

    #[test]
    fn load_config_absent_or_non_object_is_empty() {
        for (tag, content) in [
            ("noprop", r#"{"other": 1}"#),
            ("arr", "[1,2]"),
            ("null", "null"),
            ("num", "5"),
            ("str", "\"x\""),
        ] {
            assert_eq!(load_with(tag, content), Ok(vec![]), "{content}");
        }
    }

    #[test]
    fn load_config_errors_use_oracle_messages() {
        assert_eq!(
            load_with("badjson", "{nope"),
            Err(ConfigError(".ace.json is not valid JSON".to_string()))
        );
        assert_eq!(
            load_with("empty", ""),
            Err(ConfigError(".ace.json is not valid JSON".to_string()))
        );
        let not_array = Err(ConfigError(
            ".ace.json: ignoreMacros must be an array of strings".to_string(),
        ));
        assert_eq!(load_with("notarr", r#"{"ignoreMacros": "A"}"#), not_array);
        assert_eq!(load_with("null2", r#"{"ignoreMacros": null}"#), not_array);
        assert_eq!(
            load_with("mixed", r#"{"ignoreMacros": ["A", 1]}"#),
            not_array
        );
        assert_eq!(
            load_with("badentry", r#"{"ignoreMacros": ["A", " not a macro "]}"#),
            Err(ConfigError(
                ".ace.json: invalid ignoreMacros entry \" not a macro \" (use NAME, NAME(), or NAME(=))"
                    .to_string()
            ))
        );
    }

    #[test]
    fn seed_basic_forms() {
        let rules = seed_macro_rules(
            "\n#define EMPTY\n#define EMPTY_WITH_COMMENT   // nothing\n#define EMPTY_CALL(a, b)\n#define CPP_11(x) x\n#define NOT_IDENTITY(x) y\n#define HAS_BODY 42\n#define MULTI(x) \\\n  x\n#define FN(x) ((x) * 2)\n",
        );
        assert_eq!(
            rules,
            vec![
                rule("EMPTY", MacroMode::Empty),
                rule("EMPTY_WITH_COMMENT", MacroMode::Empty),
                rule("EMPTY_CALL", MacroMode::EmptyCall),
                rule("CPP_11", MacroMode::Identity),
            ]
        );
    }

    #[test]
    fn seed_edge_cases() {
        assert_eq!(
            seed_macro_rules("  #  define X /* c */\r\n#define Y() // c\r\n#define Z(a) a\r\n"),
            vec![
                rule("X", MacroMode::Empty),
                rule("Y", MacroMode::EmptyCall),
                rule("Z", MacroMode::Identity)
            ]
        );
        // Mismatched identity does not fall through to the other forms.
        assert!(seed_macro_rules("#define F(x) y").is_empty());
        assert!(seed_macro_rules("#define X 1").is_empty());
        // Trailing backslash (JavaScript trimEnd) skips the line.
        assert!(seed_macro_rules("#define X \\\u{3000}").is_empty());
        // A line terminator inside the comment tail is not matched by `.`.
        assert!(seed_macro_rules("#define X // a\u{2028}b").is_empty());
    }

    #[test]
    fn strip_contract_examples() {
        assert_eq!(
            strip_macros("FOO(a+b) x", &[rule("FOO", MacroMode::Identity)]),
            "    a+b  x"
        );
        assert_eq!(
            strip_macros("\u{1F600} FOO", &[rule("FOO", MacroMode::Empty)]),
            "\u{1F600}    "
        );
        assert_eq!(
            strip_macros("#define FOO\nFOO", &[rule("FOO", MacroMode::Empty)]),
            "#define FOO\n   "
        );
        assert_eq!(strip_macros("FOO", &[]), "FOO");
    }

    #[test]
    fn strip_blanks_astral_as_two_units_and_carriage_return() {
        let out = strip_macros("A(\u{1F600}\r\nz) B", &[rule("A", MacroMode::EmptyCall)]);
        // `A(` + 2 units + `\r` become 5 spaces, the line break stays, `z)` and the space too.
        assert_eq!(out, "     \n   B");
        let identity = strip_macros("F(\u{1F600})", &[rule("F", MacroMode::Identity)]);
        assert_eq!(identity, "  \u{1F600} ");
        // Outside a blanked region an astral character is untouched.
        let empty = strip_macros("\u{1F600}\u{1F600}CB", &[rule("CB", MacroMode::Empty)]);
        assert_eq!(empty, "\u{1F600}\u{1F600}  ");
    }

    #[test]
    fn strip_word_boundaries_and_function_forms() {
        let rules = [rule("CB", MacroMode::Empty)];
        assert_eq!(
            strip_macros("xCB CBx _CB CB_ CB", &rules),
            "xCB CBx _CB CB_   "
        );
        // Non-ASCII neighbours are not word characters.
        assert_eq!(strip_macros("\u{E9}CB", &rules), "\u{E9}  ");
        // Spaces and tabs before `(`, but not a newline.
        let call = [rule("N", MacroMode::EmptyCall)];
        assert_eq!(strip_macros("N \t(a)b", &call), "      b");
        assert_eq!(strip_macros("N\n(a)", &call), "N\n(a)");
        // No `(`, no closing paren: skipped.
        assert_eq!(strip_macros("N x", &call), "N x");
        assert_eq!(strip_macros("N(a", &call), "N(a");
        // Naive parenthesis counting ignores strings.
        assert_eq!(strip_macros("N(\")\")x", &call), "    \")x");
    }

    #[test]
    fn strip_define_line_protection() {
        let rules = [rule("X", MacroMode::Empty)];
        assert_eq!(strip_macros("  #  define X\nX", &rules), "  #  define X\n ");
        // Continuation lines are not protected.
        assert_eq!(strip_macros("#define Y \\\n X", &rules), "#define Y \\\n  ");
        // `#define` followed by a word character is not a define prefix.
        assert_eq!(strip_macros("#defineX X", &rules), "#defineX  ");
        // Earlier blanking in the same pass makes the later `X` look like a define line.
        assert_eq!(strip_macros("X #define X", &rules), "  #define X");
    }

    #[test]
    fn strip_rules_apply_sequentially_on_blanked_text() {
        let rules = [rule("A", MacroMode::Identity), rule("B", MacroMode::Empty)];
        assert_eq!(strip_macros("A(B) B", &rules), "      ");
        // Identity keeps its argument, so a nested use is stripped by the same scan.
        assert_eq!(
            strip_macros("A(A(x))", &[rule("A", MacroMode::Identity)]),
            "    x  "
        );
    }
}
