//! Alternate preprocessor branches (deviation `X5-pp`).
//!
//! tree-sitter parses every branch of a `#if`/`#elif`/`#else` group as code. When each branch opens
//! a brace that one shared `}` after `#endif` closes (`#if A` `if (x) {` `#else` `if (y) {` `#endif`),
//! the parser sees two `{` for one `}` and every definition after the group is lost. For such a
//! group (two or more branches, at least one with a nonzero brace balance) every branch but the
//! first is blanked together with the group's own directive lines, keeping each line and UTF-16
//! column, so the first branch is parsed as plain code; balanced groups are left alone.

use crate::macros::blank;

#[derive(Clone, Copy, PartialEq)]
enum Line {
    If,
    Else,
    Endif,
    OtherDirective,
    /// A line continuing the directive above it (`\` at the end of the previous line).
    Continuation,
    Code(i32),
}

/// The text with the alternate branches of brace-unbalanced conditional groups blanked, or `None`
/// when no group needed it.
pub fn blank_alternate_branches(text: &str) -> Option<String> {
    if !text.contains('#') {
        return None;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut kinds = classify(&lines);

    struct Group {
        branches: Vec<(usize, usize)>,
        directives: Vec<usize>,
        start: usize,
    }
    let mut stack: Vec<Group> = Vec::new();
    let mut blanked = vec![false; lines.len()];
    let mut any = false;
    for i in 0..lines.len() {
        match kinds[i] {
            Line::If => stack.push(Group {
                branches: Vec::new(),
                directives: vec![i],
                start: i + 1,
            }),
            Line::Else => {
                if let Some(group) = stack.last_mut() {
                    group.branches.push((group.start, i));
                    group.directives.push(i);
                    group.start = i + 1;
                }
            }
            Line::Endif => {
                let Some(mut group) = stack.pop() else {
                    continue;
                };
                group.branches.push((group.start, i));
                group.directives.push(i);
                if group.branches.len() < 2 {
                    continue;
                }
                let balance = |(from, to): (usize, usize), kinds: &[Line]| -> i32 {
                    kinds[from..to]
                        .iter()
                        .map(|k| if let Line::Code(d) = k { *d } else { 0 })
                        .sum()
                };
                if group.branches.iter().all(|b| balance(*b, &kinds) == 0) {
                    continue;
                }
                for &(from, to) in &group.branches[1..] {
                    for line in from..to {
                        blanked[line] = true;
                        // Blanked lines no longer count toward an enclosing group's balance.
                        if let Line::Code(_) = kinds[line] {
                            kinds[line] = Line::Code(0);
                        }
                    }
                }
                // The directives go too, so the kept branch is plain code: a `}` left inside a
                // `#if` node still breaks the parse.
                for &line in &group.directives {
                    blanked[line] = true;
                    let mut next = line + 1;
                    while next < lines.len() && kinds[next] == Line::Continuation {
                        blanked[next] = true;
                        next += 1;
                    }
                }
                any = true;
            }
            _ => {}
        }
    }
    if !any {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if blanked[i] {
            out.push_str(&blank(line));
        } else {
            out.push_str(line);
        }
    }
    Some(out)
}

/// Directive kind or code brace balance per line. Braces in comments, string and character
/// literals and directive lines do not count. A directive continues onto the next line after a
/// trailing `\`, and also while a block comment opened in it is still open (comments are removed
/// before lines are spliced, so a multi-line comment inside a `#define` body needs no `\`).
fn classify(lines: &[&str]) -> Vec<Line> {
    let mut kinds = Vec::with_capacity(lines.len());
    let mut in_block = false;
    let mut continued = false;
    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if continued {
            in_block = brace_balance(trimmed, in_block).1;
            continued = in_block || trimmed.ends_with('\\');
            kinds.push(Line::Continuation);
            continue;
        }
        let head = trimmed.trim_start();
        if !in_block && head.starts_with('#') {
            in_block = brace_balance(trimmed, false).1;
            continued = in_block || trimmed.ends_with('\\');
            let word: String = head[1..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            kinds.push(match word.as_str() {
                "if" | "ifdef" | "ifndef" => Line::If,
                "elif" | "elifdef" | "elifndef" | "else" => Line::Else,
                "endif" => Line::Endif,
                _ => Line::OtherDirective,
            });
            continue;
        }
        let (delta, still_in_block) = brace_balance(trimmed, in_block);
        in_block = still_in_block;
        kinds.push(Line::Code(delta));
    }
    kinds
}

/// `{` minus `}` outside comments and literals, and whether a block comment is still open.
fn brace_balance(line: &str, mut in_block: bool) -> (i32, bool) {
    let bytes = line.as_bytes();
    let mut delta = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if in_block {
            if b == b'*' && next == Some(b'/') {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match b {
            b'/' if next == Some(b'/') => break,
            b'/' if next == Some(b'*') => {
                in_block = true;
                i += 2;
                continue;
            }
            b'"' => i = skip_literal(bytes, i, b'"'),
            // A quote after a digit is a C++14 digit separator (1'000), not a character literal.
            b'\'' if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() => {
                i = skip_literal(bytes, i, b'\'')
            }
            b'{' => delta += 1,
            b'}' => delta -= 1,
            _ => {}
        }
        i += 1;
    }
    (delta, in_block)
}

/// Index of the closing quote of the literal opened at `open` (or the last byte when unclosed).
fn skip_literal(bytes: &[u8], open: usize, quote: u8) -> usize {
    let mut i = open + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote => return i,
            _ => i += 1,
        }
    }
    bytes.len().saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::blank_alternate_branches;

    /// `src` with the given (0-based) lines blanked to spaces of the same length.
    fn blanked(src: &str, lines: &[usize]) -> String {
        src.split('\n')
            .enumerate()
            .map(|(i, l)| {
                if lines.contains(&i) {
                    " ".repeat(l.len())
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn unbalanced_branches_keep_only_the_first_as_plain_code() {
        let src = "int f() {\n#if A\n  if (a) {\n#else\n  if (b) {\n#endif\n    g();\n  }\n}\nint h() { return 1; }\n";
        assert_eq!(
            blank_alternate_branches(src).unwrap(),
            blanked(src, &[1, 3, 4, 5])
        );
        // Branches that each close a brace (AIPathfind.cpp 7391-7408).
        let closing = "void g() {\n  for (;;) {\n#if A\n    x();\n  }\n#else\n  }\n  x();\n#endif\n  y();\n}\n";
        assert_eq!(
            blank_alternate_branches(closing).unwrap(),
            blanked(closing, &[2, 5, 6, 7, 8])
        );
    }

    #[test]
    fn a_comment_inside_a_define_body_keeps_the_directive_going() {
        // always.h: a `/* .. */` without `\` inside a multi-line `#define`, then `} \`.
        let src = "#if A\n#define M \\\n { \\\n  /*\n  note\n  */ \\\n  x(); \\\n } \\\n\n#else\n#define M\n#endif\n";
        assert_eq!(blank_alternate_branches(src), None);
    }

    #[test]
    fn directive_continuations_are_blanked_with_their_directive() {
        let src = "#if A && \\\n    B\n{\n#else\n{\n#endif\n}\n";
        assert_eq!(
            blank_alternate_branches(src).unwrap(),
            blanked(src, &[0, 1, 3, 4, 5])
        );
    }

    #[test]
    fn balanced_groups_and_single_branches_are_left_alone() {
        assert_eq!(
            blank_alternate_branches("#if A\nvoid f() {}\n#else\nvoid g() {}\n#endif\n"),
            None
        );
        assert_eq!(
            blank_alternate_branches("#ifdef A\n  if (a) {\n#endif\n  }\n"),
            None
        );
        assert_eq!(blank_alternate_branches("int x;\n"), None);
    }

    #[test]
    fn braces_in_comments_literals_and_directives_do_not_count() {
        let src = "#if A\nconst char* s = \"{\"; // {\n/* { */ char c = '{';\n#define M {\n#else\nint y = 1'000;\n#endif\n";
        assert_eq!(blank_alternate_branches(src), None);
    }

    #[test]
    fn elif_chains_and_nesting_resolve_inner_groups_first() {
        let src = "#if A\n{\n#elif B\n{\n#else\n{\n#endif\n}\n";
        assert_eq!(
            blank_alternate_branches(src).unwrap(),
            blanked(src, &[0, 2, 3, 4, 5, 6])
        );
        // The inner group is resolved first, so the outer group is balanced afterwards and kept.
        let nested = "#if X\n#if A\n{\n#else\n{\n#endif\n}\n#else\nint z;\n#endif\n";
        assert_eq!(
            blank_alternate_branches(nested).unwrap(),
            blanked(nested, &[1, 3, 4, 5])
        );
    }

    #[test]
    fn columns_survive_astral_characters_and_carriage_returns() {
        let src = "#if A\r\n{\r\n#else\r\n{ /* \u{1F600} */\r\n#endif\r\n}\r\n";
        let out = blank_alternate_branches(src).unwrap();
        assert_eq!(
            out.split('\n').nth(3).unwrap().encode_utf16().count(),
            "{ /* \u{1F600} */\r".encode_utf16().count()
        );
    }
}
