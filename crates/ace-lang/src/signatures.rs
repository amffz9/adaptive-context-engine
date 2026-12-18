//! Signatures and names.

use std::sync::LazyLock;

use ace_core::text::{js_trim, js_trim_end, utf16_len};
use ace_core::{SymbolInfo, estimate_tokens};
use regex::Regex;
use tree_sitter::Node;

use crate::cpp::unwrap_declarator_name;
use crate::doc_comments::{collapse_whitespace, js_regex, normalize_whitespace, remove_first};
use crate::tables::{BODY_FIELD_NAMES, signature_cap};
use crate::tree::{Ctx, Grammar, children, field};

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

/// The node text without a trailing `;`, whitespace-normalised.
pub(crate) fn statement_signature(ctx: &Ctx, node: Node) -> String {
    normalize_whitespace(&strip_trailing_semicolon(ctx.text(node)))
}

/// A declaration that is whole without a body: a TypeScript method, function or property
/// signature, or a C# method with none (an interface or abstract method). Its signature is all of
/// its text, which may wrap onto several lines.
fn is_bodiless_member(ctx: &Ctx, node: Node) -> bool {
    match node.kind() {
        "method_signature"
        | "abstract_method_signature"
        | "function_signature"
        | "property_signature" => true,
        "method_declaration" => ctx.grammar() == Grammar::CSharp && field(node, "body").is_none(),
        _ => false,
    }
}

/// The signature of a declaration: the text from the node start up to its body (a body-like
/// field, else the first block-like child), whitespace-collapsed and without a trailing `{` or
/// `:`. With no body, the first line of the text.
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
    if is_bodiless_member(ctx, node) {
        return statement_signature(ctx, node);
    }
    let text = ctx.text(node);
    let first_line = text.split('\n').next().unwrap_or("");
    let first = js_trim(&strip_trailing_brace(first_line)).to_owned();
    // A Kotlin function's body is an unnamed `function_body` child (block or `= expression`), so
    // the first line alone would cut a wrapped parameter list and leave an expression body's
    // trailing `=`. The signature runs to the body instead.
    if let Some(body) = children(node)
        .into_iter()
        .find(|c| c.kind() == "function_body")
    {
        let head = js_trim(ctx.slice(node.start_byte(), body.start_byte()));
        return collapse_whitespace(&strip_trailing_brace(head));
    }
    first
}

/// The signature of an assignment: the text up to the body of its right-hand side, without a
/// trailing `=>` or `{`, whitespace-normalised. With no body, the first line of the text without a
/// trailing `;`, `{` or `:`.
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

/// The declared name of `node`: its `name` or `declarator` field (a nested `name` first), else the
/// name of a `type_spec` child, else the first identifier-like child. `<anonymous>` when none.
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

/// The name of a Rust `impl_item`: the base name of its `type`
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

/// The name of a Go embedded struct field: the last identifier of its type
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

/// The text of the children of `node` before the first child of type `element_type`, without `,`
/// and `;`, whitespace-normalised.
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

/// A declaration's prefix followed by the text of one element (a declarator or spec), without a
/// trailing `;`, whitespace-normalised.
pub(crate) fn declaration_signature(ctx: &Ctx, node: Node, element: Node) -> String {
    let prefix = declaration_prefix(ctx, node, element.kind());
    let text = normalize_whitespace(&strip_trailing_semicolon(ctx.text(element)));
    let joined: Vec<&str> = [prefix.as_str(), text.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    normalize_whitespace(&joined.join(" "))
}

pub(crate) use ace_core::relevance::last_qualified_segment;

/// Caps a signature at 1000 UTF-16 units for callables, 200 otherwise.
///
/// A cut can split a surrogate pair and leave a lone high surrogate, which a Rust `String` cannot
/// hold; it becomes U+FFFD (also one UTF-16 unit, so `signatureTokens` agree).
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
