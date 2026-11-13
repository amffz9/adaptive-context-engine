//! Query and path relevance helpers (`src/relevance.ts`, `index-store.ts:183-195`).
//! Contract: `plans/rust-port/contracts/core-text.md`. Packet P1.

use std::collections::HashSet;

use crate::deviation::{self, Deviation};
use crate::text::{js_lower, js_trim, utf16_len};

/// Words dropped from a query's semantic tokens (`QUERY_STOPWORDS`).
const QUERY_STOPWORDS: [&str; 25] = [
    "a", "an", "and", "are", "does", "do", "by", "for", "from", "how", "in", "is", "of", "on",
    "or", "the", "to", "was", "were", "what", "when", "where", "which", "why", "with",
];

/// Tokens of a query, as the oracle builds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerms {
    pub raw_query: String,
    pub normalized_raw_query: String,
    pub raw_tokens: Vec<String>,
    pub semantic_tokens: Vec<String>,
}

/// `toLowerCase`.
pub fn normalize_text(text: &str) -> String {
    js_lower(text)
}

/// Lower-case with `\` turned into `/`.
pub fn normalize_path(text: &str) -> String {
    normalize_text(text).replace('\\', "/")
}

/// Last non-empty part of `text` split on `.`, `\` or `::`; the whole text if there is none.
pub fn last_qualified_segment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut last: &str = "";
    let mut start = 0;
    let mut i = 0;
    // All separators are ASCII, so byte indices are always char boundaries.
    while i < bytes.len() {
        let width = match bytes[i] {
            b'.' | b'\\' => 1,
            b':' if bytes.get(i + 1) == Some(&b':') => 2,
            _ => 0,
        };
        if width == 0 {
            i += 1;
            continue;
        }
        if i > start {
            last = &text[start..i];
        }
        i += width;
        start = i;
    }
    if start < bytes.len() {
        last = &text[start..];
    }
    if last.is_empty() { text } else { last }
}

/// Last non-empty `/` component of the normalized path; the normalized path if there is none.
pub fn last_path_segment(text: &str) -> String {
    let normalized = normalize_path(text);
    match normalized.split('/').rfind(|part| !part.is_empty()) {
        Some(part) => part.to_string(),
        None => normalized,
    }
}

/// Backslash-escapes `\`, `%` and `_` so they match literally in a SQL `LIKE ... ESCAPE '\'`.
pub fn escape_like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// How one character of a word scan is treated (`tokenize_text`, `scan_matching_words`).
enum WordChar {
    /// Not a token character: ends the current word.
    Separator,
    /// A token character: `upper` may start a camelCase word, `lower_or_digit` lets the next
    /// upper-case letter do so. `ascii` characters are pushed already lower-cased.
    Token {
        upper: bool,
        lower_or_digit: bool,
        ascii: bool,
    },
}

/// The oracle's token characters are `[A-Za-z0-9$]`; with deviation `Q14` any Unicode
/// alphanumeric character is one too (camelCase by Unicode case). ASCII never reads the switch.
#[inline]
fn classify_word_char(c: char) -> WordChar {
    if c.is_ascii() {
        if c.is_ascii_alphanumeric() || c == '$' {
            WordChar::Token {
                upper: c.is_ascii_uppercase(),
                lower_or_digit: c.is_ascii_lowercase() || c.is_ascii_digit(),
                ascii: true,
            }
        } else {
            WordChar::Separator
        }
    } else if c.is_alphanumeric() && deviation::active(Deviation::Q14) {
        deviation::fired(Deviation::Q14);
        WordChar::Token {
            upper: c.is_uppercase(),
            lower_or_digit: c.is_lowercase() || c.is_numeric(),
            ascii: false,
        }
    } else {
        WordChar::Separator
    }
}

/// Lower-cases a word in place: ASCII characters were pushed lower-cased already, so only a word
/// holding a non-ASCII character (deviation `Q14`) needs JavaScript `toLowerCase`.
#[inline]
fn finish_word(word: &mut String, non_ascii: bool) {
    if non_ascii {
        *word = js_lower(word);
    }
}

/// Words of `text`: camelCase boundaries split, non-`[A-Za-z0-9$]` runs separate, lower-cased,
/// de-duplicated keeping the first occurrence. With deviation `Q14`, Unicode letters and digits
/// are token characters too.
pub fn tokenize_text(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current = String::new();
    let mut non_ascii = false;
    // `replace(/([a-z0-9])([A-Z])/g, "$1 $2")`: the uppercase letter can never also be the
    // lowercase side of another match, so a plain look-behind is equivalent.
    let mut prev_lower_or_digit = false;
    let mut flush = |current: &mut String, non_ascii: &mut bool, tokens: &mut Vec<String>| {
        if !current.is_empty() {
            finish_word(current, *non_ascii);
            let word = std::mem::take(current);
            if seen.insert(word.clone()) {
                tokens.push(word);
            }
        }
        *non_ascii = false;
    };
    for c in text.chars() {
        match classify_word_char(c) {
            WordChar::Token {
                upper,
                lower_or_digit,
                ascii,
            } => {
                if upper && prev_lower_or_digit {
                    flush(&mut current, &mut non_ascii, &mut tokens);
                }
                if ascii {
                    current.push(c.to_ascii_lowercase());
                } else {
                    current.push(c);
                    non_ascii = true;
                }
                prev_lower_or_digit = lower_or_digit;
            }
            WordChar::Separator => {
                flush(&mut current, &mut non_ascii, &mut tokens);
                prev_lower_or_digit = false;
            }
        }
    }
    flush(&mut current, &mut non_ascii, &mut tokens);
    tokens
}

/// How many semantic tokens must hit: 0 for none, 2 for three or more, otherwise 1.
pub fn required_semantic_hits(total_tokens: usize) -> usize {
    if total_tokens == 0 {
        0
    } else if total_tokens >= 3 {
        2
    } else {
        1
    }
}

/// Number of equal leading path components after `normalize_path`; 0 if either side is absent or empty.
pub fn path_prefix_similarity(a: Option<&str>, b: Option<&str>) -> usize {
    let (Some(a), Some(b)) = (a, b) else {
        return 0;
    };
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let a = normalize_path(a);
    let b = normalize_path(b);
    a.split('/')
        .filter(|part| !part.is_empty())
        .zip(b.split('/').filter(|part| !part.is_empty()))
        .take_while(|(x, y)| x == y)
        .count()
}

/// Lower-cased `[A-Za-z0-9]+` runs that follow a `.`, when the query has a `.`, `/` or `\`.
fn extension_tokens(query: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    if !query.contains(['.', '/', '\\']) {
        return tokens;
    }
    let bytes = query.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'.' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end > start {
                tokens.insert(query[start..end].to_ascii_lowercase());
                i = end;
                continue;
            }
        }
        i += 1;
    }
    tokens
}

/// Tokens of `query`; semantic tokens drop stopwords and extension-looking tokens.
pub fn build_query_terms(query: &str) -> QueryTerms {
    let raw_tokens = tokenize_text(query);
    let ignored = extension_tokens(query);
    let mut semantic_tokens: Vec<String> = raw_tokens
        .iter()
        .filter(|token| !QUERY_STOPWORDS.contains(&token.as_str()) && !ignored.contains(*token))
        .cloned()
        .collect();
    // Deviation `Q2`: a query of stopwords (or extension-looking tokens) only scores its raw
    // tokens instead of matching every candidate with nothing.
    if semantic_tokens.is_empty() && !raw_tokens.is_empty() && deviation::active(Deviation::Q2) {
        deviation::fired(Deviation::Q2);
        semantic_tokens = raw_tokens.clone();
    }
    QueryTerms {
        raw_query: query.to_string(),
        normalized_raw_query: normalize_text(js_trim(query)),
        raw_tokens,
        semantic_tokens,
    }
}

/// Which of `candidates` match a word of `text`, scanning the words in place (no token list is
/// built). The words are `tokenize_text`'s (same split, same lower-casing; its de-duplication
/// cannot change an "any word matches" test), each also tried without a leading `$`.
fn scan_matching_words(candidates: &[&String], text: &str) -> Vec<String> {
    let long: Vec<bool> = candidates
        .iter()
        .map(|token| utf16_len(token) >= 4)
        .collect();
    let mut hit = vec![false; candidates.len()];
    let mut missing = candidates.len();
    let mut word = String::new();
    let check = |word: &str, hit: &mut Vec<bool>, missing: &mut usize| {
        if word.is_empty() {
            return;
        }
        let bare = (word.starts_with('$') && utf16_len(word) > 1).then(|| &word[1..]);
        for (index, token) in candidates.iter().enumerate() {
            if hit[index] {
                continue;
            }
            let matches =
                |w: &str| w == token.as_str() || (long[index] && w.starts_with(token.as_str()));
            if matches(word) || bare.is_some_and(matches) {
                hit[index] = true;
                *missing -= 1;
            }
        }
    };
    let mut prev_lower_or_digit = false;
    let mut non_ascii = false;
    for c in text.chars() {
        if missing == 0 {
            break;
        }
        match classify_word_char(c) {
            WordChar::Token {
                upper,
                lower_or_digit,
                ascii,
            } => {
                if upper && prev_lower_or_digit {
                    finish_word(&mut word, non_ascii);
                    check(&word, &mut hit, &mut missing);
                    word.clear();
                    non_ascii = false;
                }
                if ascii {
                    word.push(c.to_ascii_lowercase());
                } else {
                    word.push(c);
                    non_ascii = true;
                }
                prev_lower_or_digit = lower_or_digit;
            }
            WordChar::Separator => {
                finish_word(&mut word, non_ascii);
                check(&word, &mut hit, &mut missing);
                word.clear();
                non_ascii = false;
                prev_lower_or_digit = false;
            }
        }
    }
    if missing > 0 {
        finish_word(&mut word, non_ascii);
        check(&word, &mut hit, &mut missing);
    }
    candidates
        .iter()
        .zip(hit)
        .filter(|(_, hit)| *hit)
        .map(|(token, _)| (*token).clone())
        .collect()
}

/// Tokens of `tokens` that match `text` (exact word, or prefix when the token has 4 or more characters).
pub fn matching_words(tokens: &[String], text: &str) -> Vec<String> {
    // Every word match is also a substring match, so most texts skip tokenizing.
    let lower_text = js_lower(text);
    let candidates: Vec<&String> = tokens
        .iter()
        .filter(|token| lower_text.contains(token.strip_prefix('$').unwrap_or(token)))
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    scan_matching_words(&candidates, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn tokenize_examples() {
        assert_eq!(
            tokenize_text("fooBarBaz_qux1"),
            strs(&["foo", "bar", "baz", "qux1"])
        );
        assert_eq!(
            tokenize_text("$scope.getUser"),
            strs(&["$scope", "get", "user"])
        );
        // Global non-overlapping replacement: `aBcD` gives `a Bc D`.
        assert_eq!(tokenize_text("aBcD"), strs(&["a", "bc", "d"]));
        assert_eq!(tokenize_text("a1B"), strs(&["a1", "b"]));
        assert_eq!(tokenize_text("ABC"), strs(&["abc"]));
        assert_eq!(tokenize_text("aBC"), strs(&["a", "bc"]));
        assert_eq!(tokenize_text("foo foo FOO fooFoo"), strs(&["foo"]));
        assert_eq!(tokenize_text(""), Vec::<String>::new());
        assert_eq!(tokenize_text("  --  "), Vec::<String>::new());
        assert_eq!(tokenize_text("$"), strs(&["$"]));
        assert_eq!(tokenize_text("a\u{1F600}b"), strs(&["a", "b"]));
        // Oracle: non-ASCII characters are separators.
        deviation::scoped(deviation::ALL, || {
            assert_eq!(tokenize_text("caf\u{E9}Bar"), strs(&["caf", "bar"]));
            assert_eq!(tokenize_text("na\u{EF}ve"), strs(&["na", "ve"]));
        });
    }

    #[test]
    fn q14_unicode_letters_are_token_characters() {
        let (tokens, fires) = deviation::capture(|| {
            deviation::scoped(deviation::ALL & !Deviation::Q14.bit(), || {
                tokenize_text("caf\u{E9}Order na\u{EF}veSort")
            })
        });
        assert_eq!(tokens, strs(&["caf\u{E9}", "order", "na\u{EF}ve", "sort"]));
        assert_eq!(fires, [(Deviation::Q14, "-".to_string())]);
        deviation::scoped(deviation::ALL & !Deviation::Q14.bit(), || {
            // Unicode case: upper-case non-ASCII letters are lower-cased and start a camelCase
            // word after a lower-case letter; `\u{E9}` (lower) before `B` splits as well.
            assert_eq!(tokenize_text("CAF\u{C9}"), strs(&["caf\u{E9}"]));
            assert_eq!(
                tokenize_text("caf\u{E9}\u{C9}x"),
                strs(&["caf\u{E9}", "\u{E9}x"])
            );
            assert_eq!(tokenize_text("\u{E9}B"), strs(&["\u{E9}", "b"]));
            assert_eq!(
                tokenize_text("\u{3B1}\u{3B2}\u{3B3}"),
                strs(&["\u{3B1}\u{3B2}\u{3B3}"])
            );
            // Emoji and other symbols still separate.
            assert_eq!(tokenize_text("a\u{1F600}b"), strs(&["a", "b"]));
            // Word scans agree with the tokenizer.
            assert_eq!(
                matching_words(&strs(&["caf\u{E9}"]), "function caf\u{E9}Order()"),
                strs(&["caf\u{E9}"])
            );
            assert_eq!(
                matching_words(&strs(&["caf\u{E9}"]), "cafeteria"),
                Vec::<String>::new()
            );
        });
        // ASCII text never fires.
        let (_, fires) = deviation::capture(|| tokenize_text("plain ascii"));
        assert!(fires.is_empty());
        // Oracle word scans split at the accent.
        deviation::scoped(deviation::ALL, || {
            assert_eq!(
                matching_words(&strs(&["caf"]), "function caf\u{E9}Order()"),
                strs(&["caf"])
            );
        });
    }

    #[test]
    fn tokenize_dedups_keeping_first_occurrence() {
        assert_eq!(tokenize_text("b a b fooA a"), strs(&["b", "a", "foo"]));
    }

    #[test]
    fn last_qualified_segment_examples() {
        assert_eq!(last_qualified_segment("App\\Models::Asset.name"), "name");
        assert_eq!(last_qualified_segment("Foo::bar"), "bar");
        assert_eq!(last_qualified_segment("a.b."), "b");
        assert_eq!(last_qualified_segment("plain"), "plain");
        assert_eq!(last_qualified_segment("a:b"), "a:b");
        assert_eq!(last_qualified_segment("a:::b"), ":b");
        assert_eq!(last_qualified_segment("a:::"), ":");
        assert_eq!(last_qualified_segment("..."), "...");
        assert_eq!(last_qualified_segment("::"), "::");
        assert_eq!(last_qualified_segment(""), "");
        assert_eq!(last_qualified_segment("caf\u{E9}.\u{1F600}x"), "\u{1F600}x");
    }

    #[test]
    fn escape_like_pattern_escapes_wildcards() {
        assert_eq!(escape_like_pattern("a_b%c\\d"), "a\\_b\\%c\\\\d");
        assert_eq!(escape_like_pattern("plain"), "plain");
        assert_eq!(escape_like_pattern(""), "");
    }

    #[test]
    fn normalize_helpers() {
        assert_eq!(normalize_text("FooBar"), "foobar");
        assert_eq!(normalize_path("Src\\Foo\\Bar.TS"), "src/foo/bar.ts");
        assert_eq!(last_path_segment("Src\\Foo\\Bar.TS"), "bar.ts");
        assert_eq!(last_path_segment("a/b/"), "b");
        assert_eq!(last_path_segment("///"), "///");
        assert_eq!(last_path_segment(""), "");
    }

    #[test]
    fn required_hits() {
        assert_eq!(required_semantic_hits(0), 0);
        assert_eq!(required_semantic_hits(1), 1);
        assert_eq!(required_semantic_hits(2), 1);
        assert_eq!(required_semantic_hits(3), 2);
        assert_eq!(required_semantic_hits(10), 2);
    }

    #[test]
    fn path_prefix_similarity_examples() {
        assert_eq!(path_prefix_similarity(Some("src/ui"), Some("SRC/ui/x")), 2);
        assert_eq!(path_prefix_similarity(Some("Src/A"), Some("src/a")), 2);
        assert_eq!(path_prefix_similarity(Some("a\\b\\c"), Some("a/b/d")), 2);
        assert_eq!(path_prefix_similarity(Some("/a//b"), Some("a/b/c")), 2);
        assert_eq!(path_prefix_similarity(Some("a/b"), Some("c/b")), 0);
        assert_eq!(path_prefix_similarity(None, Some("a")), 0);
        assert_eq!(path_prefix_similarity(Some("a"), None), 0);
        assert_eq!(path_prefix_similarity(Some(""), Some("a")), 0);
        assert_eq!(path_prefix_similarity(Some("a"), Some("")), 0);
        assert_eq!(path_prefix_similarity(Some("///"), Some("a")), 0);
    }

    #[test]
    fn build_query_terms_drops_stopwords_and_extensions() {
        let terms = build_query_terms("  How does Auth.service work?  ");
        assert_eq!(terms.raw_query, "  How does Auth.service work?  ");
        assert_eq!(terms.normalized_raw_query, "how does auth.service work?");
        assert_eq!(
            terms.raw_tokens,
            strs(&["how", "does", "auth", "service", "work"])
        );
        // `.service` follows a dot, so it is treated as an extension.
        assert_eq!(terms.semantic_tokens, strs(&["auth", "work"]));
    }

    #[test]
    fn build_query_terms_extension_handling() {
        let terms = build_query_terms("parser.ts and the PARSER.TS file");
        assert_eq!(terms.semantic_tokens, strs(&["parser", "file"]));
        // No `.`, `/` or `\` in the query: nothing is ignored as an extension.
        let terms = build_query_terms("ts parser");
        assert_eq!(terms.semantic_tokens, strs(&["ts", "parser"]));
        // A slash alone enables the scan, but only `.x` runs count.
        let terms = build_query_terms("src/ts");
        assert_eq!(terms.semantic_tokens, strs(&["src", "ts"]));
        let terms = build_query_terms("p.b.c x.");
        assert_eq!(terms.semantic_tokens, strs(&["p", "x"]));
        let terms = build_query_terms("");
        assert!(terms.raw_tokens.is_empty() && terms.semantic_tokens.is_empty());
        assert_eq!(terms.normalized_raw_query, "");
    }

    #[test]
    fn build_query_terms_trims_with_javascript_whitespace() {
        assert_eq!(
            build_query_terms("\u{FEFF}Abc\u{FEFF}").normalized_raw_query,
            "abc"
        );
        assert_eq!(
            build_query_terms("\u{85}Abc").normalized_raw_query,
            "\u{85}abc"
        );
    }

    #[test]
    fn stopword_list_is_the_oracle_list() {
        assert_eq!(QUERY_STOPWORDS.len(), 25);
        let text = "a an and are does do by for from how in is of on or the to was were what when where which why with";
        let terms = deviation::scoped(deviation::ALL, || build_query_terms(text));
        assert!(terms.semantic_tokens.is_empty());
        assert_eq!(terms.raw_tokens.len(), 25);
    }

    #[test]
    fn q2_stopword_only_queries_score_their_raw_tokens() {
        let only_q2 = deviation::ALL & !Deviation::Q2.bit();
        let (terms, fires) =
            deviation::capture(|| deviation::scoped(only_q2, || build_query_terms("the")));
        assert_eq!(terms.semantic_tokens, strs(&["the"]));
        assert_eq!(fires, [(Deviation::Q2, "-".to_string())]);
        // Extension-only queries too; queries with a semantic token and token-less ones unchanged.
        deviation::scoped(only_q2, || {
            assert_eq!(build_query_terms(".ts").semantic_tokens, strs(&["ts"]));
            assert_eq!(
                build_query_terms("the user").semantic_tokens,
                strs(&["user"])
            );
            assert!(build_query_terms("!!!").semantic_tokens.is_empty());
        });
        let (_, fires) =
            deviation::capture(|| deviation::scoped(only_q2, || build_query_terms("the user")));
        assert!(fires.is_empty());
        deviation::scoped(deviation::ALL, || {
            assert!(build_query_terms("the").semantic_tokens.is_empty());
        });
    }

    #[test]
    fn matching_words_exact_and_prefix() {
        let t = |v: &[&str]| strs(v);
        // Exact word.
        assert_eq!(matching_words(&t(&["user"]), "getUser"), strs(&["user"]));
        // Prefix needs 4 or more characters.
        assert_eq!(
            matching_words(&t(&["statement"]), "run statements"),
            strs(&["statement"])
        );
        assert_eq!(
            matching_words(&t(&["use"]), "getUser"),
            Vec::<String>::new()
        );
        assert_eq!(matching_words(&t(&["user"]), "getUsers"), strs(&["user"]));
        // Short tokens must equal a word.
        assert_eq!(matching_words(&t(&["q"]), "$query"), Vec::<String>::new());
        assert_eq!(
            matching_words(&t(&["$t"]), "$tiebreaker"),
            Vec::<String>::new()
        );
        // `$query` counts as `query` too.
        assert_eq!(matching_words(&t(&["query"]), "$query"), strs(&["query"]));
        assert_eq!(matching_words(&t(&["$query"]), "$query"), strs(&["$query"]));
        // A `$` token is not a candidate unless the stripped form is a substring.
        assert_eq!(matching_words(&t(&["$zzz"]), "query"), Vec::<String>::new());
        // A bare `$` word is not expanded.
        assert_eq!(matching_words(&t(&["$"]), "a $ b"), strs(&["$"]));
        assert_eq!(
            matching_words(&t(&["xyz", "user"]), "getUser"),
            strs(&["user"])
        );
        assert_eq!(matching_words(&[], "anything"), Vec::<String>::new());
        assert_eq!(matching_words(&t(&["user"]), ""), Vec::<String>::new());
    }

    #[test]
    fn matching_words_substring_prefilter_does_not_match_inside_words() {
        // "ser" is a substring of "user" but neither equals a word nor is long enough to prefix.
        assert_eq!(
            matching_words(&strs(&["ser"]), "getUser"),
            Vec::<String>::new()
        );
        // A 4-letter token inside a word is not a prefix match.
        assert_eq!(
            matching_words(&strs(&["tuse"]), "getUser"),
            Vec::<String>::new()
        );
        assert_eq!(
            matching_words(&strs(&["sers"]), "getUsers"),
            Vec::<String>::new()
        );
    }
}
