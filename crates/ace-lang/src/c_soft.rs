//! C source on the C++ grammar.
//!
//! `.c` files are parsed with the C++ grammar, which reads C++ keywords that are ordinary names in
//! C (`new`, `class`, `template`, `this`, ...) as keywords: `static int template(int operator)`
//! loses the whole function and `f(new)` becomes an error node. In a C source file every such
//! word outside comments, string and character literals and `#include` lines becomes a
//! same-length placeholder (its last letter upper-cased), and [`restore`] maps the placeholders
//! back in what extraction produced. Lines and UTF-16 columns are kept.
//!
//! Words that mean the same in C (`bool`, `true`, `static_assert`, `alignas`, ...) and the
//! alternative operator spellings (`and`, `or`, `not`, which `<iso646.h>` defines as operators)
//! are left alone.

use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};

use crate::placeholders::{self, Placeholder, char_end, is_ident, is_ident_start, line_end};

const fn pair(placeholder: &'static str, word: &'static str) -> Placeholder {
    Placeholder { placeholder, word }
}

/// C++ keywords that C code may use as names, with their placeholders.
const WORDS: &[Placeholder] = &[
    pair("catcH", "catch"),
    pair("clasS", "class"),
    pair("co_awaiT", "co_await"),
    pair("co_returN", "co_return"),
    pair("co_yielD", "co_yield"),
    pair("concepT", "concept"),
    pair("const_casT", "const_cast"),
    pair("decltypE", "decltype"),
    pair("deletE", "delete"),
    pair("dynamic_casT", "dynamic_cast"),
    pair("expliciT", "explicit"),
    pair("exporT", "export"),
    pair("frienD", "friend"),
    pair("mutablE", "mutable"),
    pair("namespacE", "namespace"),
    pair("neW", "new"),
    pair("noexcepT", "noexcept"),
    pair("operatoR", "operator"),
    pair("privatE", "private"),
    pair("protecteD", "protected"),
    pair("publiC", "public"),
    pair("reinterpret_casT", "reinterpret_cast"),
    pair("requireS", "requires"),
    pair("static_casT", "static_cast"),
    pair("templatE", "template"),
    pair("thiS", "this"),
    pair("throW", "throw"),
    pair("trY", "try"),
    pair("typeiD", "typeid"),
    pair("typenamE", "typename"),
    pair("usinG", "using"),
    pair("virtuaL", "virtual"),
];

/// The rewritten text, or `None` when no word needed it.
pub fn rewrite(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut changed = false;
    let mut i = 0;
    let mut line_start = true;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if line_start && is_include_line(bytes, i) {
            i = line_end(bytes, i);
            continue;
        }
        line_start = b == b'\n' || (line_start && (b == b' ' || b == b'\t'));
        match b {
            b'/' if next == Some(b'/') => i = line_end(bytes, i),
            b'/' if next == Some(b'*') => {
                i = bytes[i + 2..]
                    .windows(2)
                    .position(|w| w == b"*/")
                    .map_or(bytes.len(), |p| i + 2 + p + 2);
            }
            b'"' => i = string_end(bytes, i),
            b'\'' => i = char_end(bytes, i),
            _ if is_ident_start(b) => {
                let start = i;
                while i < bytes.len() && is_ident(bytes[i]) {
                    i += 1;
                }
                if let Some(entry) = WORDS.iter().find(|e| e.word.as_bytes() == &bytes[start..i]) {
                    out[start..i].copy_from_slice(entry.placeholder.as_bytes());
                    changed = true;
                }
            }
            _ => i += 1,
        }
    }
    // Only ASCII bytes were replaced by ASCII bytes, so the text is still UTF-8.
    changed.then(|| String::from_utf8(out).ok()).flatten()
}

/// Maps the placeholders back in everything extraction produced from the rewritten text.
pub fn restore(
    symbols: &mut [SymbolInfo],
    imports: &mut [ImportInfo],
    references: &mut [ReferenceInfo],
) {
    placeholders::restore(symbols, imports, references, WORDS);
}

/// Whether the line from `i` (after any indentation) is an `#include` or `#import` directive,
/// whose `<...>` path is not a string literal.
fn is_include_line(bytes: &[u8], i: usize) -> bool {
    let rest = &bytes[i..];
    let Some(rest) = rest.strip_prefix(b"#") else {
        return false;
    };
    let start = rest
        .iter()
        .position(|c| *c != b' ' && *c != b'\t')
        .unwrap_or(rest.len());
    let rest = &rest[start..];
    rest.starts_with(b"include") || rest.starts_with(b"import")
}

/// Index after the string literal opening at `i`; an unterminated one ends at its line break.
fn string_end(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'"' => return j + 1,
            b'\n' => return j,
            _ => j += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::{WORDS, rewrite};

    #[test]
    fn cpp_keywords_used_as_names_become_placeholders() {
        let src = "static int template(int operator) { return operator; }\nint new = 1, class;\nf(this->x, delete);\n";
        let out = rewrite(src).unwrap();
        assert_eq!(out.len(), src.len());
        assert_eq!(
            out,
            "static int templatE(int operatoR) { return operatoR; }\nint neW = 1, clasS;\nf(thiS->x, deletE);\n"
        );
    }

    #[test]
    fn comments_strings_chars_and_includes_are_left_alone() {
        let src = "// new class\n/* this\n template */\nconst char *s = \"new \\\" class\";\nchar c = 'n';\n#include <new/class.h>\n  #  import \"this.h\"\nint renew, classes, new_x;\n";
        assert_eq!(rewrite(src), None);
    }

    #[test]
    fn placeholders_keep_the_length_and_are_not_keywords() {
        for entry in WORDS {
            assert_eq!(entry.placeholder.len(), entry.word.len(), "{}", entry.word);
            assert_ne!(entry.placeholder, entry.word);
            assert_eq!(
                entry.placeholder.to_ascii_lowercase(),
                entry.word,
                "{}",
                entry.word
            );
        }
    }
}
