//! Signatures and names. Packet P3 (unit D). Oracle: `parser.ts:256-282` (`extractSignature`),
//! `426-463` (`getNodeName`), `469-502` (`extractAssignmentSignature`), `535-557`
//! (`declarationPrefix`, `declarationSignature`), `2180-2185` (`capSignature`).

use std::sync::LazyLock;

use ace_core::deviation::{self, Deviation};
use ace_core::text::{js_trim, js_trim_end, utf16_len};
use ace_core::{SymbolInfo, estimate_tokens};
use regex::Regex;
use tree_sitter::Node;

use crate::cpp::unwrap_declarator_name;
use crate::doc_comments::{collapse_whitespace, js_regex, normalize_whitespace, remove_first};
use crate::tables::{BODY_FIELD_NAMES, signature_cap};
use crate::tree::{Ctx, children, field};

static TRAILING_BRACE: LazyLock<Regex> = LazyLock::new(|| js_regex("{ws}*[{:]{ws}*$"));
static TRAILING_SEMICOLON: LazyLock<Regex> = LazyLock::new(|| js_regex("{ws}*;{ws}*$"));
static TRAILING_ARROW: LazyLock<Regex> = LazyLock::new(|| js_regex("{ws}*=>{ws}*$"));

/// `text.replace(/\s*[{:]\s*$/, "")`.
pub(crate) fn strip_trailing_brace(text: &str) -> String {
    remove_first(&TRAILING_BRACE, text)
}

/// `text.replace(/\s*;\s*$/, "")`.
pub(crate) fn strip_trailing_semicolon(text: &str) -> String {
    remove_first(&TRAILING_SEMICOLON, text)
}

/// `text.replace(/\s*=>\s*$/, "")`.
pub(crate) fn strip_trailing_arrow(text: &str) -> String {
    remove_first(&TRAILING_ARROW, text)
}

/// `normalizeWhitespace(node.text.replace(/\s*;\s*$/, ""))`.
pub(crate) fn statement_signature(ctx: &Ctx, node: Node) -> String {
    normalize_whitespace(&strip_trailing_semicolon(ctx.text(node)))
}

/// `extractSignature`.
pub(crate) fn extract_signature(ctx: &Ctx, node: Node) -> String {
    for field_name in BODY_FIELD_NAMES {
        if let Some(body) = field(node, field_name) {
            let sig = js_trim(ctx.slice(node.start_byte(), body.start_byte()));
            return collapse_whitespace(&strip_trailing_brace(sig));
        }
    }
    let body = children(node).into_iter().find(|c| {
        matches!(
            c.kind(),
            "block" | "compound_statement" | "declaration_list" | "class_body" | "enum_class_body"
        )
    });
    if let Some(body) = body {
        let sig = js_trim(ctx.slice(node.start_byte(), body.start_byte()));
        return collapse_whitespace(&strip_trailing_brace(sig));
    }
    let text = ctx.text(node);
    let first_line = text.split('\n').next().unwrap_or("");
    let first = js_trim(&strip_trailing_brace(first_line)).to_owned();
    // Deviation `X6-kt`: a Kotlin function's body is an unnamed `function_body` child (block or
    // `= expression`), so the oracle keeps only the first line: a parameter list that wraps is cut
    // and an expression body leaves a trailing `=`. The signature runs to the body instead.
    if deviation::active(Deviation::X6Kt)
        && let Some(body) = children(node)
            .into_iter()
            .find(|c| c.kind() == "function_body")
    {
        let head = js_trim(ctx.slice(node.start_byte(), body.start_byte()));
        let sig = collapse_whitespace(&strip_trailing_brace(head));
        if sig != first {
            deviation::fired(Deviation::X6Kt);
        }
        return sig;
    }
    first
}

/// `extractAssignmentSignature`.
pub(crate) fn extract_assignment_signature(ctx: &Ctx, node: Node) -> String {
    if let Some(right) = field(node, "right") {
        for field_name in BODY_FIELD_NAMES {
            if let Some(body) = field(right, field_name) {
                let sig = js_trim(ctx.slice(node.start_byte(), body.start_byte()));
                return normalize_whitespace(&strip_trailing_brace(&strip_trailing_arrow(sig)));
            }
        }
        let body = children(right).into_iter().find(|c| {
            matches!(
                c.kind(),
                "statement_block" | "block" | "compound_statement" | "declaration_list"
            )
        });
        if let Some(body) = body {
            let sig = js_trim(ctx.slice(node.start_byte(), body.start_byte()));
            return normalize_whitespace(&strip_trailing_brace(&strip_trailing_arrow(sig)));
        }
    }
    let first_line = ctx.text(node).split('\n').next().unwrap_or("");
    normalize_whitespace(&strip_trailing_brace(&strip_trailing_semicolon(first_line)))
}

/// `getNodeName`.
pub(crate) fn get_node_name(ctx: &Ctx, node: Node) -> String {
    for field_name in ["name", "declarator"] {
        if let Some(name_node) = field(node, field_name) {
            if let Some(inner) = field(name_node, "name") {
                return ctx.text(inner).to_owned();
            }
            return unwrap_declarator_name(ctx, name_node)
                .unwrap_or_else(|| ctx.text(name_node).to_owned());
        }
    }
    let kids = children(node);
    for child in &kids {
        if child.kind() == "type_spec"
            && let Some(name_node) = field(*child, "name")
        {
            return ctx.text(name_node).to_owned();
        }
    }
    for child in &kids {
        if matches!(
            child.kind(),
            "name"
                | "identifier"
                | "type_identifier"
                | "property_identifier"
                | "field_identifier"
                | "variable_name"
        ) {
            return ctx.text(*child).to_owned();
        }
    }
    "<anonymous>".to_owned()
}

/// The name of a Rust `impl_item` under deviation `X1-rs` (item 40): the base name of its `type`
/// field (`impl Shape for Circle` and `impl<T> Wrapper<T>` give `Circle` and `Wrapper`), never the
/// `trait` field. `None` when the node has no `type` field.
pub(crate) fn rust_impl_type_name(ctx: &Ctx, node: Node) -> Option<String> {
    let mut current = field(node, "type")?;
    loop {
        let next = match current.kind() {
            "generic_type" | "reference_type" | "pointer_type" => field(current, "type"),
            "scoped_type_identifier" => field(current, "name"),
            _ => None,
        };
        match next {
            Some(next) => current = next,
            None => break,
        }
    }
    Some(normalize_whitespace(ctx.text(current)))
}

/// The name of a Go embedded struct field (item 41, `X1-go`): the last identifier of its type
/// (`sync.Mutex` and `*pkg.List[T]` give `Mutex` and `List`).
pub(crate) fn go_embedded_field_name(ctx: &Ctx, node: Node) -> Option<String> {
    let mut current = field(node, "type")?;
    loop {
        let next = match current.kind() {
            "qualified_type" => field(current, "name"),
            "generic_type" => field(current, "type"),
            "pointer_type" => current.named_child(0),
            _ => None,
        };
        match next {
            Some(next) => current = next,
            None => break,
        }
    }
    Some(normalize_whitespace(ctx.text(current)))
}

/// `declarationPrefix(node, new Set([elementType]))`.
pub(crate) fn declaration_prefix(ctx: &Ctx, node: Node, element_type: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for child in children(node) {
        if child.kind() == element_type {
            break;
        }
        if matches!(child.kind(), "," | ";") {
            continue;
        }
        parts.push(ctx.text(child));
    }
    normalize_whitespace(&parts.join(" "))
}

/// `declarationSignature(node, element)`.
pub(crate) fn declaration_signature(ctx: &Ctx, node: Node, element: Node) -> String {
    let prefix = declaration_prefix(ctx, node, element.kind());
    let text = normalize_whitespace(&strip_trailing_semicolon(ctx.text(element)));
    let joined: Vec<&str> = [prefix.as_str(), text.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    normalize_whitespace(&joined.join(" "))
}

/// `lastQualifiedSegment` (`relevance.ts:41`): split on `.`, `\` or `::`, drop empty parts, last.
pub(crate) fn last_qualified_segment(text: &str) -> &str {
    let mut last: Option<&str> = None;
    let mut rest = text;
    loop {
        let next = [rest.find('.'), rest.find('\\'), rest.find("::")]
            .into_iter()
            .flatten()
            .min();
        match next {
            Some(index) => {
                let part = &rest[..index];
                if !part.is_empty() {
                    last = Some(part);
                }
                let sep_len = if rest[index..].starts_with("::") {
                    2
                } else {
                    1
                };
                rest = &rest[index + sep_len..];
            }
            None => {
                if !rest.is_empty() {
                    last = Some(rest);
                }
                break;
            }
        }
    }
    last.unwrap_or(text)
}

/// `capSignature`: 1000 UTF-16 units for callables, 200 otherwise.
///
/// The oracle's `slice` can split a surrogate pair and keep a lone high surrogate, which a Rust
/// `String` cannot hold; it becomes U+FFFD (also one UTF-16 unit, so `signatureTokens` agree).
pub(crate) fn cap_signature(mut symbol: SymbolInfo) -> SymbolInfo {
    let max = signature_cap(symbol.kind);
    if utf16_len(&symbol.signature) <= max {
        return symbol;
    }
    let mut cut = String::new();
    let mut units = 0usize;
    for ch in symbol.signature.chars() {
        let width = ch.len_utf16();
        if units + width > max {
            if units < max {
                cut.push('\u{FFFD}');
            }
            break;
        }
        cut.push(ch);
        units += width;
    }
    let signature = format!("{} …", js_trim_end(&cut));
    symbol.signature_tokens = estimate_tokens(&signature);
    symbol.signature = signature;
    symbol
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_segment() {
        assert_eq!(last_qualified_segment("App\\Models::Asset.name"), "name");
        assert_eq!(last_qualified_segment("a::"), "a");
        assert_eq!(last_qualified_segment("::"), "::");
        assert_eq!(last_qualified_segment("Widget"), "Widget");
    }

    #[test]
    fn brace_strip() {
        assert_eq!(strip_trailing_brace("class A {"), "class A");
        assert_eq!(strip_trailing_brace("def f():"), "def f()");
    }
}
