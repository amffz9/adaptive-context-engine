//! Kotlin grammar workarounds (deviation `X5-kt`).
//!
//! The Kotlin grammar fails on two common forms, and its error recovery then swallows the rest of
//! the file (in the trial's Kotlin corpus, 11 of 147 files lost most of their symbols):
//!
//! - `open` used as a name (`var open by remember {..}`, `open = true`, `open?.let`, `open(x)`):
//!   the grammar reads the `open` modifier. Every `open` in code that is not followed by a
//!   declaration or modifier keyword (or an annotation) becomes the same-length placeholder
//!   `opeN`, and [`restore`] maps the placeholder back in the extracted names and signatures.
//! - `var x by mutableStateOf(0); private set` on one line: the grammar needs a line break before
//!   the accessor. `; [visibility] set` at the end of a line is blanked.
//!
//! Comments and string literals are never rewritten. Lines and UTF-16 columns are kept.

use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};

const NAME: &str = "open";
const PLACEHOLDER: &str = "opeN";

/// Words after which `open` is the modifier.
const DECLARATION_WORDS: &[&str] = &[
    "class",
    "fun",
    "val",
    "var",
    "interface",
    "object",
    "override",
    "inner",
    "abstract",
    "data",
    "sealed",
    "enum",
    "annotation",
    "suspend",
    "inline",
    "operator",
    "infix",
    "tailrec",
    "external",
    "public",
    "private",
    "protected",
    "internal",
    "lateinit",
    "const",
    "value",
    "constructor",
    "expect",
    "actual",
    "open",
];

const VISIBILITIES: &[&str] = &["private", "protected", "internal", "public"];

/// The rewritten text, or `None` when nothing needed it.
pub fn rewrite(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut changed = false;
    let mut i = 0;
    let mut block_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if block_depth > 0 {
            // Kotlin block comments nest.
            if b == b'/' && next == Some(b'*') {
                block_depth += 1;
                i += 2;
            } else if b == b'*' && next == Some(b'/') {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match b {
            b'/' if next == Some(b'/') => i = line_end(bytes, i),
            b'/' if next == Some(b'*') => {
                block_depth = 1;
                i += 2;
            }
            b'"' => i = string_end(bytes, i),
            b'\'' => i = char_end(bytes, i),
            b'`' => {
                i = bytes[i + 1..]
                    .iter()
                    .position(|c| *c == b'`')
                    .map_or(bytes.len(), |p| i + p + 2)
            }
            b';' => {
                if let Some(end) = accessor_after_semicolon(bytes, i) {
                    out[i..end].fill(b' ');
                    changed = true;
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ if is_ident_start(b) => {
                let start = i;
                while i < bytes.len() && is_ident(bytes[i]) {
                    i += 1;
                }
                if &text[start..i] == NAME
                    && (start == 0 || bytes[start - 1] != b'@')
                    && !followed_by_declaration(bytes, i)
                {
                    out[start..i].copy_from_slice(PLACEHOLDER.as_bytes());
                    changed = true;
                }
            }
            _ => i += 1,
        }
    }
    // Only ASCII bytes were replaced by ASCII bytes, so the text is still UTF-8.
    changed.then(|| String::from_utf8(out).expect("ASCII-for-ASCII rewrite keeps UTF-8"))
}

/// Maps the placeholder back in everything extraction produced from the rewritten text.
pub fn restore(
    symbols: &mut [SymbolInfo],
    imports: &mut [ImportInfo],
    references: &mut [ReferenceInfo],
) {
    for s in symbols {
        fix(&mut s.name);
        fix(&mut s.signature);
        if let Some(parent) = &mut s.parent {
            fix(parent);
        }
        s.children.iter_mut().for_each(fix);
    }
    for i in imports {
        i.names.iter_mut().for_each(fix);
        for b in i.bindings.iter_mut().flatten() {
            fix(&mut b.imported_name);
            fix(&mut b.local_name);
        }
    }
    for r in references {
        fix(&mut r.name);
        if let Some(context) = &mut r.context_symbol {
            fix(context);
        }
    }
}

/// Replaces whole-word placeholders with the original name.
fn fix(text: &mut String) {
    if !text.contains(PLACEHOLDER) {
        return;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(pos) = text[from..].find(PLACEHOLDER).map(|p| p + from) {
        let end = pos + PLACEHOLDER.len();
        let word = (pos == 0 || !is_ident(bytes[pos - 1]))
            && (end == bytes.len() || !is_ident(bytes[end]));
        if word {
            out.push_str(&text[last..pos]);
            out.push_str(NAME);
            last = end;
        }
        from = end;
    }
    out.push_str(&text[last..]);
    *text = out;
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Whether the next word after `from` (skipping blanks, line breaks and comments-free space) is a
/// declaration or modifier keyword, or an annotation follows.
fn followed_by_declaration(bytes: &[u8], from: usize) -> bool {
    let mut i = from;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i == from && i < bytes.len() {
        return false;
    }
    if bytes.get(i) == Some(&b'@') {
        return true;
    }
    let start = i;
    while i < bytes.len() && is_ident(bytes[i]) {
        i += 1;
    }
    let word = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
    DECLARATION_WORDS.contains(&word)
}

/// For a `;` followed only by `[visibility] set` and blanks up to the line end, the end of that
/// span (exclusive, before the line break).
fn accessor_after_semicolon(bytes: &[u8], semi: usize) -> Option<usize> {
    let end = line_end(bytes, semi);
    let rest = std::str::from_utf8(&bytes[semi + 1..end]).ok()?;
    let mut words = rest.split_whitespace();
    let first = words.next()?;
    let ok = match first {
        "set" => words.next().is_none(),
        v if VISIBILITIES.contains(&v) => words.next() == Some("set") && words.next().is_none(),
        _ => false,
    };
    ok.then_some(end)
}

/// Index of the line break ending the line at `i` (or the text length); a `\r` before it is kept
/// out of the span.
fn line_end(bytes: &[u8], i: usize) -> usize {
    let end = bytes[i..]
        .iter()
        .position(|c| *c == b'\n')
        .map_or(bytes.len(), |p| i + p);
    if end > i && bytes[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
}

/// Index after the string literal opening at `i` (`"..."` or `"""..."""`; templates are skipped
/// with the string).
fn string_end(bytes: &[u8], i: usize) -> usize {
    if bytes[i..].starts_with(b"\"\"\"") {
        let mut j = i + 3;
        while j < bytes.len() {
            if bytes[j..].starts_with(b"\"\"\"") {
                // A raw string may end with more than three quotes.
                j += 3;
                while bytes.get(j) == Some(&b'"') {
                    j += 1;
                }
                return j;
            }
            j += 1;
        }
        return bytes.len();
    }
    let mut j = i + 1;
    let mut depth = 0usize;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'$' if bytes.get(j + 1) == Some(&b'{') => {
                depth += 1;
                j += 2;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                j += 1;
            }
            b'"' if depth == 0 => return j + 1,
            b'\n' if depth == 0 => return j,
            _ => j += 1,
        }
    }
    bytes.len()
}

/// Index after the character literal opening at `i`.
fn char_end(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'\'' => return j + 1,
            b'\n' => return j,
            _ => j += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::{fix, rewrite};

    #[test]
    fn open_as_a_name_becomes_the_placeholder() {
        let src = "var open by remember { mutableStateOf(false) }\nif (open) open = false\nopen?.let(::add)\nopen(key, n++, ct)\nx.open()\n";
        let out = rewrite(src).unwrap();
        assert_eq!(out, src.replace("open", "opeN"));
        assert_eq!(out.len(), src.len());
    }

    #[test]
    fn the_open_modifier_is_kept() {
        for src in [
            "open class A",
            "open fun f() {}",
            "open\nclass A",
            "open override fun f() {}",
            "open @Ann fun f() {}",
            "protected open val x = 1",
            "@open fun f() {}",
        ] {
            assert_eq!(rewrite(src), None, "{src}");
        }
    }

    #[test]
    fn comments_strings_and_backticks_are_left_alone() {
        let src = "// open\n/* open /* nested */ open */\nval s = \"open ${open} open\"\nval r = \"\"\"open\"\"\"\nval c = 'o'\nval `open` = 1\n";
        assert_eq!(rewrite(src), None);
    }

    #[test]
    fn a_setter_after_a_semicolon_is_blanked() {
        let src = "    var saving by mutableStateOf(false); private set\r\n    var x = 1; set\n    a(); b()\n";
        let out = rewrite(src).unwrap();
        let expected = src
            .replace("; private set", &" ".repeat("; private set".len()))
            .replace("; set", "     ");
        assert_eq!(out, expected);
    }

    #[test]
    fn restore_replaces_whole_words_only() {
        let mut s = "fun f(opeN: Boolean) = opeN && reopeN && opeNed".to_owned();
        fix(&mut s);
        assert_eq!(s, "fun f(open: Boolean) = open && reopeN && opeNed");
    }
}
