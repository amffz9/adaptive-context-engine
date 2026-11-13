//! Body text for the lexical index (deviation `X4-body`): the words of each symbol's own lines and
//! of the lines no symbol owns, as the text of a contentless full-text row.
//!
//! A symbol owns the lines of its range that no inner symbol (a method of a class, a nested
//! function) covers, so a class does not repeat the text of its methods. Each row is a list of
//! distinct lower-case words: an identifier is stored whole (underscores removed, `get_users` and
//! `getUsers` both give `getusers`) and split into its words (`get`, `users`), so a query word
//! finds identifiers that only contain it. Words shorter than [`MIN_WORD`] letters are dropped.

use crate::SymbolInfo;
use std::collections::HashSet;

/// Source bytes read from one symbol's own lines.
pub const MAX_SYMBOL_BODY_BYTES: usize = 4096;
/// Source bytes read from the lines of a file that no symbol owns.
pub const MAX_FILE_BODY_BYTES: usize = 16384;
/// Shortest word stored.
pub const MIN_WORD: usize = 3;
/// Longest word stored.
pub const MAX_WORD: usize = 48;

/// The body text of one file: one word list per symbol (same order as the symbols) and one for the
/// lines no symbol owns. An empty string means nothing to index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileBody {
    pub file: String,
    pub symbols: Vec<String>,
}

/// Distinct words of `text` appended to `out` (space separated), skipping those in `seen`.
fn add_words(text: &str, seen: &mut HashSet<String>, out: &mut String) {
    let push = |word: &str, seen: &mut HashSet<String>, out: &mut String| {
        let count = word.chars().count();
        if !(MIN_WORD..=MAX_WORD).contains(&count) {
            return;
        }
        let lower = word.to_lowercase();
        if seen.insert(lower.clone()) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&lower);
        }
    };
    let mut start: Option<usize> = None;
    let identifier = |run: &str, seen: &mut HashSet<String>, out: &mut String| {
        // The whole identifier without underscores, then its camelCase / snake_case parts.
        let whole: String = run.chars().filter(|c| *c != '_').collect();
        push(&whole, seen, out);
        let mut part = String::new();
        let mut previous: Option<char> = None;
        let chars: Vec<char> = run.chars().collect();
        for (i, c) in chars.iter().copied().enumerate() {
            let boundary = c == '_'
                || previous.is_some_and(|p| {
                    (p.is_lowercase() && c.is_uppercase())
                        || (p.is_uppercase()
                            && c.is_uppercase()
                            && chars.get(i + 1).is_some_and(|n| n.is_lowercase()))
                });
            if boundary && !part.is_empty() {
                if part != whole {
                    push(&part, seen, out);
                }
                part.clear();
            }
            if c != '_' {
                part.push(c);
            }
            previous = Some(c);
        }
        if !part.is_empty() && part != whole {
            push(&part, seen, out);
        }
    };
    for (index, c) in text.char_indices() {
        let word_char = c.is_alphanumeric() || c == '_';
        match (word_char, start) {
            (true, None) => start = Some(index),
            (false, Some(from)) => {
                identifier(&text[from..index], seen, out);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        identifier(&text[from..], seen, out);
    }
}

fn words(text: &str) -> String {
    let mut seen = HashSet::new();
    let mut out = String::new();
    add_words(text, &mut seen, &mut out);
    out
}

/// The body text of `content`, given its symbols (lines are 1-based, ranges inclusive). Each
/// symbol's own lines are read up to [`MAX_SYMBOL_BODY_BYTES`], the unowned lines up to
/// [`MAX_FILE_BODY_BYTES`].
pub fn file_body(content: &str, symbols: &[SymbolInfo]) -> FileBody {
    let lines: Vec<&str> = content.lines().collect();
    const NONE: u32 = u32::MAX;
    let mut owner = vec![NONE; lines.len()];
    // Larger ranges first, so the innermost symbol writes last.
    let mut order: Vec<usize> = (0..symbols.len()).collect();
    let span = |s: &SymbolInfo| s.line_end.max(s.line_start) - s.line_start;
    order.sort_by(|a, b| span(&symbols[*b]).cmp(&span(&symbols[*a])).then(a.cmp(b)));
    for index in order {
        let symbol = &symbols[index];
        if symbol.line_start == 0 {
            continue;
        }
        let first = symbol.line_start as usize - 1;
        let last = (symbol.line_end.max(symbol.line_start) as usize).min(lines.len());
        for slot in owner.iter_mut().take(last).skip(first) {
            *slot = index as u32;
        }
    }
    let mut texts: Vec<String> = vec![String::new(); symbols.len()];
    let mut file_text = String::new();
    for (line, who) in lines.iter().zip(&owner) {
        let (target, cap) = if *who == NONE {
            (&mut file_text, MAX_FILE_BODY_BYTES)
        } else {
            (&mut texts[*who as usize], MAX_SYMBOL_BODY_BYTES)
        };
        if target.len() < cap {
            target.push_str(line);
            target.push('\n');
        }
    }
    FileBody {
        file: words(&file_text),
        symbols: texts.iter().map(|text| words(text)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SymbolKind;

    fn symbol(name: &str, start: u32, end: u32) -> SymbolInfo {
        SymbolInfo {
            id: None,
            name: name.into(),
            kind: SymbolKind::Function,
            line_start: start,
            line_end: end,
            doc_comment: None,
            signature: String::new(),
            tokens: 0,
            signature_tokens: 0,
            children: Vec::new(),
            exported: false,
            parent: None,
        }
    }

    #[test]
    fn identifiers_are_stored_whole_and_split() {
        assert_eq!(
            words("getUsers(user_id) XMLParser x ab"),
            "getusers get users userid user xmlparser xml parser"
        );
    }

    #[test]
    fn a_symbol_owns_only_the_lines_no_inner_symbol_covers() {
        let content = "import fs;\nclass Widget {\n  fieldAlpha;\n  method() {\n    innerBeta();\n  }\n}\ntopGamma();\n";
        let symbols = vec![symbol("Widget", 2, 7), symbol("method", 4, 6)];
        let body = file_body(content, &symbols);
        assert_eq!(body.symbols[0], "class widget fieldalpha field alpha");
        assert_eq!(body.symbols[1], "method innerbeta inner beta");
        assert_eq!(body.file, "import topgamma top gamma");
    }

    #[test]
    fn long_bodies_are_cut() {
        let line = "wordy ".repeat(10);
        let content = (0..2000)
            .map(|i| format!("{line}w{i}\n"))
            .collect::<String>();
        let symbols = vec![symbol("big", 1, 2000)];
        let body = file_body(&content, &symbols);
        assert!(body.symbols[0].contains("wordy"));
        assert!(!body.symbols[0].contains("w1999"));
        assert!(body.symbols[0].len() < MAX_SYMBOL_BODY_BYTES);
    }
}
