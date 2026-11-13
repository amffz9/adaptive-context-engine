//! Rendering one file at detail levels L0 to L3. Pure. Packet P7.
//! Contract: `plans/rust-port/contracts/inspect-render.md`; flow: `src/retrieval.ts`.

use std::collections::HashSet;

use ace_core::deviation::{self, Deviation};
use ace_core::extensions::{C_FAMILY_EXTENSIONS, extension_of};
use ace_core::relevance::last_qualified_segment;
use ace_core::text::{js_lower, js_trim_end};
use ace_core::{FileIndex, RetrievalLevel, SymbolInfo, SymbolKind, estimate_tokens};

/// Renders `file` (symbols and imports loaded) with its `source` text.
pub fn render(
    level: RetrievalLevel,
    file: &FileIndex,
    source: &str,
    symbols: &[String],
    kinds: &[SymbolKind],
) -> String {
    match level {
        RetrievalLevel::L0 => format_l0(file, kinds),
        RetrievalLevel::L1 => format_l1(file, symbols, kinds),
        RetrievalLevel::L2 => {
            if symbols.is_empty() {
                format_l2_usage(file)
            } else {
                format_l2(file, source, symbols, kinds)
            }
        }
        RetrievalLevel::L3 => format!(
            "{}  (~{} tokens)\n\n{}",
            file.relative_path, file.total_tokens, source
        ),
    }
}

/// Token estimate of a rendered inspection (UTF-16 based).
pub fn estimated_tokens(rendered: &str) -> u32 {
    estimate_tokens(rendered)
}

/// Every symbol defined in the file can own members.
fn local_parent_names(file: &FileIndex) -> HashSet<&str> {
    file.symbols.iter().map(|s| s.name.as_str()).collect()
}

fn qualified_separator(file: &FileIndex) -> &'static str {
    let ext = extension_of(&file.relative_path);
    if C_FAMILY_EXTENSIONS.contains(&ext.as_str()) {
        "::"
    } else {
        "."
    }
}

fn matches_symbol_name(symbol: &SymbolInfo, requested: &[String]) -> bool {
    let name = js_lower(&symbol.name);
    let segment = js_lower(last_qualified_segment(&symbol.name));
    requested.iter().any(|wanted| {
        let lower = js_lower(wanted);
        lower == name || lower == segment
    })
}

fn has_local_parent(symbol: &SymbolInfo, local: &HashSet<&str>) -> bool {
    match &symbol.parent {
        Some(parent) => !parent.is_empty() && local.contains(parent.as_str()),
        None => false,
    }
}

/// True when `parent` is absent or the empty string (JavaScript falsiness).
fn has_parent(symbol: &SymbolInfo) -> bool {
    symbol.parent.as_deref().is_some_and(|p| !p.is_empty())
}

fn unresolved_owner_note(symbol: &SymbolInfo, local: &HashSet<&str>) -> String {
    if !has_parent(symbol) || has_local_parent(symbol, local) {
        return String::new();
    }
    format!(
        " [owner not defined in this file: {}]",
        symbol.parent.as_deref().unwrap_or("")
    )
}

fn matches_kinds(symbol: &SymbolInfo, kinds: &[SymbolKind]) -> bool {
    kinds.is_empty() || kinds.contains(&symbol.kind)
}

fn filtered_symbols<'a>(
    file: &'a FileIndex,
    local: &HashSet<&str>,
    symbols: &[String],
    kinds: &[SymbolKind],
) -> Vec<&'a SymbolInfo> {
    file.symbols
        .iter()
        .filter(|symbol| {
            if !symbols.is_empty() && !matches_symbol_name(symbol, symbols) {
                return false;
            }
            if !matches_kinds(symbol, kinds) {
                return false;
            }
            if !symbols.is_empty() || !kinds.is_empty() {
                return true;
            }
            !has_parent(symbol) || !has_local_parent(symbol, local)
        })
        .collect()
}

fn format_l2_usage(file: &FileIndex) -> String {
    let rel = &file.relative_path;
    [
        format!("{rel}  (L2 requires symbol names)"),
        String::new(),
        format!("Usage: ace inspect {rel} --level L2 --symbols name1,name2"),
        format!("   or: ace inspect {rel} --level L2 --symbol name1 --symbol name2"),
        format!("Tip: use ace inspect {rel} --level L1 to browse signatures first."),
        "Tip: quote shell-special names like '$foo' or '&--primary'.".to_string(),
    ]
    .join("\n")
}

fn format_l0_symbol_name(symbol: &SymbolInfo, local: &HashSet<&str>, file: &FileIndex) -> String {
    if !has_parent(symbol) {
        return symbol.name.clone();
    }
    let parent = symbol.parent.as_deref().unwrap_or("");
    let separator = qualified_separator(file);
    if has_local_parent(symbol, local) {
        return format!("{parent}{separator}{}", symbol.name);
    }
    // `.prototype.` is a JS/TS idiom; C-family files use `Owner::member`.
    if symbol.kind == SymbolKind::Method && separator == "." {
        return format!("{parent}.prototype.{}", symbol.name);
    }
    format!("{parent}{separator}{}", symbol.name)
}

/// `I1`: the `L<line> ` prefix of an L0 or L1 entry (the symbol's first line); empty under the
/// oracle. Fires once per prefix written.
fn line_prefix(symbol: &SymbolInfo) -> String {
    if !deviation::active(Deviation::I1) {
        return String::new();
    }
    deviation::fired(Deviation::I1);
    format!("L{} ", symbol.line_start)
}

/// `-> { a, b }`; under `I1` each member that has a symbol in the file carries its line:
/// `-> { L12 a, L20 b }`.
fn children_suffix(file: &FileIndex, symbol: &SymbolInfo) -> String {
    if symbol.children.is_empty() {
        return String::new();
    }
    let members: Vec<String> = symbol
        .children
        .iter()
        .map(|name| {
            let member = file
                .symbols
                .iter()
                .find(|s| s.parent.as_deref() == Some(symbol.name.as_str()) && s.name == *name);
            match member {
                Some(member) => format!("{}{name}", line_prefix(member)),
                None => name.clone(),
            }
        })
        .collect();
    format!(" -> {{ {} }}", members.join(", "))
}

fn exported_suffix(symbol: &SymbolInfo) -> &'static str {
    if symbol.exported { " [exported]" } else { "" }
}

fn format_l0(file: &FileIndex, kinds: &[SymbolKind]) -> String {
    let local = local_parent_names(file);
    let mut lines: Vec<String> = vec![
        format!(
            "{}  (~{} tokens, {} symbols)",
            file.relative_path,
            file.total_tokens,
            file.symbols.len()
        ),
        String::new(),
    ];

    if !file.symbols.is_empty() {
        lines.push("Symbols:".to_string());
        if !kinds.is_empty() {
            for sym in filtered_symbols(file, &local, &[], kinds) {
                let children = if !has_parent(sym) {
                    children_suffix(file, sym)
                } else {
                    String::new()
                };
                lines.push(format!(
                    "  {}{} {}{}{}",
                    line_prefix(sym),
                    sym.kind.as_str(),
                    format_l0_symbol_name(sym, &local, file),
                    exported_suffix(sym),
                    children
                ));
            }
        } else {
            for sym in &file.symbols {
                let nested_container =
                    has_parent(sym) && has_local_parent(sym, &local) && !sym.children.is_empty();
                if has_parent(sym) && !nested_container {
                    continue;
                }
                lines.push(format!(
                    "  {}{} {}{}{}",
                    line_prefix(sym),
                    sym.kind.as_str(),
                    format_l0_symbol_name(sym, &local, file),
                    exported_suffix(sym),
                    children_suffix(file, sym)
                ));
            }

            let unresolved: Vec<&SymbolInfo> = file
                .symbols
                .iter()
                .filter(|s| has_parent(s) && !has_local_parent(s, &local))
                .collect();
            if !unresolved.is_empty() {
                lines.push(String::new());
                lines.push("Symbols with owners not defined in this file:".to_string());
                for sym in unresolved {
                    lines.push(format!(
                        "  {}{} {}{}",
                        line_prefix(sym),
                        sym.kind.as_str(),
                        format_l0_symbol_name(sym, &local, file),
                        exported_suffix(sym)
                    ));
                }
            }
        }
    }

    if !file.imports.is_empty() {
        lines.push(String::new());
        let sources: Vec<&str> = file.imports.iter().map(|i| i.source.as_str()).collect();
        lines.push(format!("Imports: {}", sources.join(", ")));
    }

    lines.join("\n")
}

fn render_children(
    file: &FileIndex,
    parent_name: &str,
    depth: usize,
    visited: &mut HashSet<String>,
    lines: &mut Vec<String>,
) {
    for child in &file.symbols {
        if child.parent.as_deref() != Some(parent_name) {
            continue;
        }
        lines.push(format!(
            "{}{}{}",
            "  ".repeat(depth),
            line_prefix(child),
            child.signature
        ));
        if !child.children.is_empty() && !visited.contains(&child.name) {
            visited.insert(child.name.clone());
            render_children(file, &child.name, depth + 1, visited, lines);
        }
    }
}

fn format_l1(file: &FileIndex, symbols: &[String], kinds: &[SymbolKind]) -> String {
    let local = local_parent_names(file);
    let mut lines: Vec<String> = vec![
        format!(
            "{}  (~{} tokens full)",
            file.relative_path, file.total_tokens
        ),
        String::new(),
    ];

    for sym in filtered_symbols(file, &local, symbols, kinds) {
        lines.push(format!(
            "{}{}{}{}",
            line_prefix(sym),
            if sym.exported { "export " } else { "" },
            sym.signature,
            unresolved_owner_note(sym, &local)
        ));
        if symbols.is_empty() && kinds.is_empty() && !sym.children.is_empty() {
            let mut visited: HashSet<String> = HashSet::new();
            visited.insert(sym.name.clone());
            render_children(file, &sym.name, 1, &mut visited, &mut lines);
        }
        lines.push(String::new());
    }

    js_trim_end(&lines.join("\n")).to_string()
}

/// `content.split("\n").slice(start - 1, end).join("\n")` with JavaScript `slice` semantics.
fn extract_lines(content: &str, start: u32, end: u32) -> String {
    let lines: Vec<&str> = content.split('\n').collect();
    let len = lines.len() as i64;
    let norm = |index: i64| -> usize {
        if index < 0 {
            (len + index).max(0) as usize
        } else {
            index.min(len) as usize
        }
    };
    let from = norm(i64::from(start) - 1);
    let to = norm(i64::from(end));
    if from >= to {
        return String::new();
    }
    lines[from..to].join("\n")
}

fn format_l2(
    file: &FileIndex,
    source: &str,
    symbol_names: &[String],
    kinds: &[SymbolKind],
) -> String {
    let local = local_parent_names(file);
    let mut lines: Vec<String> = vec![
        format!(
            "{}  (targeted read: {})",
            file.relative_path,
            symbol_names.join(", ")
        ),
        String::new(),
    ];

    for sym in &file.symbols {
        if matches_symbol_name(sym, symbol_names) && matches_kinds(sym, kinds) {
            lines.push(format!(
                "// {} {} L{}-{}",
                sym.kind.as_str(),
                sym.name,
                sym.line_start,
                sym.line_end
            ));
            if let Some(doc) = sym.doc_comment.as_deref().filter(|d| !d.is_empty()) {
                lines.push(doc.to_string());
            }
            lines.push(extract_lines(source, sym.line_start, sym.line_end));
            lines.push(String::new());
        }
    }

    if lines.len() <= 2 {
        lines.push(format!(
            "No symbols matched [{}]. Available symbols:",
            symbol_names.join(", ")
        ));
        for sym in filtered_symbols(file, &local, &[], kinds) {
            if !has_parent(sym) || !has_local_parent(sym, &local) || !kinds.is_empty() {
                lines.push(format!(
                    "  {} {} (L{}-{}){}",
                    sym.kind.as_str(),
                    format_l0_symbol_name(sym, &local, file),
                    sym.line_start,
                    sym.line_end,
                    unresolved_owner_note(sym, &local)
                ));
            }
        }
    }

    js_trim_end(&lines.join("\n")).to_string()
}
