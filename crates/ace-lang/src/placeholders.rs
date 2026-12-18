//! Same-length placeholders for words a grammar misreads (`kotlin_soft`, `c_soft`): the source is
//! rewritten before parsing, and [`restore`] maps each placeholder back in what extraction
//! produced. A placeholder has the length of its word, so lines and columns are kept.

use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};

/// A rewritten word: the placeholder in the parsed text and the word it stands for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Placeholder {
    pub placeholder: &'static str,
    pub word: &'static str,
}

/// Maps the placeholders back in names, signatures, owners, import names and reference names.
pub(crate) fn restore(
    symbols: &mut [SymbolInfo],
    imports: &mut [ImportInfo],
    references: &mut [ReferenceInfo],
    placeholders: &[Placeholder],
) {
    let fix = |text: &mut String| fix(text, placeholders);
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

/// Replaces whole-word placeholders with their words.
pub(crate) fn fix(text: &mut String, placeholders: &[Placeholder]) {
    for entry in placeholders {
        if text.contains(entry.placeholder) {
            *text = replace_word(text, entry.placeholder, entry.word);
        }
    }
}

fn replace_word(text: &str, from: &str, to: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut start = 0;
    while let Some(pos) = text[start..].find(from).map(|p| p + start) {
        let end = pos + from.len();
        let word = (pos == 0 || !is_ident(bytes[pos - 1]))
            && (end == bytes.len() || !is_ident(bytes[end]));
        if word {
            out.push_str(&text[last..pos]);
            out.push_str(to);
            last = end;
        }
        start = end;
    }
    out.push_str(&text[last..]);
    out
}

pub(crate) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

pub(crate) fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Index of the line break ending the line at `i` (or the text length); a `\r` before it is kept
/// out of the span.
pub(crate) fn line_end(bytes: &[u8], i: usize) -> usize {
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

/// Index after the character literal opening at `i`.
pub(crate) fn char_end(bytes: &[u8], i: usize) -> usize {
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
    use super::{Placeholder, fix};

    #[test]
    fn restore_replaces_whole_words_only() {
        let pairs = [
            Placeholder {
                placeholder: "opeN",
                word: "open",
            },
            Placeholder {
                placeholder: "neW",
                word: "new",
            },
        ];
        let mut s = "fun f(opeN: Boolean) = opeN && reopeN && opeNed || neW".to_owned();
        fix(&mut s, &pairs);
        assert_eq!(s, "fun f(open: Boolean) = open && reopeN && opeNed || new");
    }
}
