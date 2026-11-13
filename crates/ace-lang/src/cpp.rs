//! C/C++ declarator logic: declarators, phantom enums, out-of-line constructors, declarations and
//! typedefs, qualified call names and definition-name checks.

use std::sync::LazyLock;

use ace_core::{SymbolInfo, SymbolKind};
use regex::Regex;
use tree_sitter::Node;

use crate::doc_comments::{js_regex, normalize_whitespace, remove_first};
use crate::signatures::{declaration_signature, last_qualified_segment, statement_signature};
use crate::symbols::create_symbol_info;
use crate::tables::{C_DECLARATOR_LEAF_TYPES, C_DECLARATOR_WRAPPER_TYPES, C_TYPE_SPECIFIER_TYPES};
use crate::tree::{Ctx, field, fields, named_children};

fn is_wrapper(node: Node) -> bool {
    C_DECLARATOR_WRAPPER_TYPES.contains(&node.kind())
}

/// The declarator inside a declarator node: its `declarator` field, else the first named child
/// that is a wrapper or leaf declarator.
pub(crate) fn inner_declarator(node: Node) -> Option<Node> {
    if let Some(declarator) = field(node, "declarator") {
        return Some(declarator);
    }
    named_children(node).into_iter().find(|child| {
        C_DECLARATOR_WRAPPER_TYPES.contains(&child.kind())
            || C_DECLARATOR_LEAF_TYPES.contains(&child.kind())
    })
}

/// True when the name matches `^[A-Z][A-Z0-9_]*$` and is longer than one character.
pub(crate) fn is_macro_like_name(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() > 1
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// The text of a declarator leaf. In a qualified name with a parse error, leading macro-like
/// segments are dropped and the rest joined with `::`.
fn clean_declarator_leaf_name(ctx: &Ctx, leaf: Node) -> String {
    let text = ctx.text(leaf);
    if leaf.kind() != "qualified_identifier" || !leaf.has_error() {
        return text.to_owned();
    }
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| js_regex("::|{ws}+"));
    let mut parts: Vec<&str> = SPLIT.split(text).filter(|p| !p.is_empty()).collect();
    while parts.len() > 1 && is_macro_like_name(parts[0]) {
        parts.remove(0);
    }
    parts.join("::")
}

/// The name under nested declarator wrappers, or `None` when `node` is not a wrapper or has no
/// leaf.
pub(crate) fn unwrap_declarator_name(ctx: &Ctx, node: Node) -> Option<String> {
    let mut current = node;
    loop {
        if !is_wrapper(current) {
            return None;
        }
        let inner = inner_declarator(current)?;
        if is_wrapper(inner) {
            current = inner;
        } else {
            return Some(clean_declarator_leaf_name(ctx, inner));
        }
    }
}

/// For an erroneous `declaration` of a body-less `enum` that parses as a function declarator named
/// by a macro-like name with an initializer list, the initializer list; else `None`.
pub(crate) fn phantom_enum_initializer<'t>(ctx: &Ctx, node: Node<'t>) -> Option<Node<'t>> {
    if node.kind() != "declaration" || !node.has_error() {
        return None;
    }
    let type_node = field(node, "type")?;
    if type_node.kind() != "enum_specifier" || field(type_node, "body").is_some() {
        return None;
    }
    let declarators = fields(node, "declarator");
    if declarators.len() != 1 || declarators[0].kind() != "init_declarator" {
        return None;
    }
    let init = declarators[0];
    let function = field(init, "declarator")?;
    let value = field(init, "value")?;
    if function.kind() != "function_declarator" || value.kind() != "initializer_list" {
        return None;
    }
    let function_name = field(function, "declarator")?;
    if is_macro_like_name(ctx.text(function_name)) {
        Some(value)
    } else {
        None
    }
}

/// True when `node` is a function declarator, looking through pointer, reference and array
/// declarators, and its inner declarator is not parenthesised.
pub(crate) fn is_function_declarator(node: Node) -> bool {
    let mut current = node;
    loop {
        match current.kind() {
            "pointer_declarator" | "reference_declarator" | "array_declarator" => {
                match inner_declarator(current) {
                    Some(inner) => current = inner,
                    None => return false,
                }
            }
            "function_declarator" => {
                return inner_declarator(current)
                    .is_some_and(|inner| inner.kind() != "parenthesized_declarator");
            }
            _ => return false,
        }
    }
}

/// The innermost declarator under any wrappers.
fn declarator_leaf(node: Option<Node>) -> Option<Node> {
    let mut current = node;
    while let Some(node) = current {
        if !is_wrapper(node) {
            break;
        }
        current = inner_declarator(node);
    }
    current
}

/// True for a `function_definition` whose qualified name repeats its scope as the member name,
/// such as `Foo::Foo` or `Foo::~Foo` (template arguments of the scope ignored).
pub(crate) fn is_out_of_line_ctor_or_dtor(ctx: &Ctx, node: Node) -> bool {
    if node.kind() != "function_definition" {
        return false;
    }
    let Some(leaf) = declarator_leaf(field(node, "declarator")) else {
        return false;
    };
    if leaf.kind() != "qualified_identifier" {
        return false;
    }
    let mut scope = field(leaf, "scope");
    let mut name = field(leaf, "name");
    while let Some(current) = name {
        if current.kind() != "qualified_identifier" {
            break;
        }
        scope = field(current, "scope").or(scope);
        name = field(current, "name");
    }
    let (Some(scope), Some(name)) = (scope, name) else {
        return false;
    };
    static TEMPLATE_TAIL: LazyLock<Regex> = LazyLock::new(|| js_regex("<{dot}*$"));
    let scope_name = remove_first(&TEMPLATE_TAIL, last_qualified_segment(ctx.text(scope)));
    let name_text = ctx.text(name);
    let member_name = name_text.strip_prefix('~').unwrap_or(name_text);
    !scope_name.is_empty() && scope_name == member_name
}

/// True for a type specifier without a body.
pub(crate) fn is_forward_declaration(node: Node) -> bool {
    C_TYPE_SPECIFIER_TYPES.contains(&node.kind()) && field(node, "body").is_none()
}

/// True when the `$`-stripped name matches `^[A-Z][A-Z0-9_]*$`.
pub(crate) fn is_constant_style_name(name: &str) -> bool {
    let normalized = name.strip_prefix('$').unwrap_or(name);
    let bytes = normalized.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// One symbol per declarator of a C/C++ declaration: a function (a method in a class or struct),
/// a constant for an upper-case name, else a variable.
pub(crate) fn extract_cpp_declaration_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent_name: Option<&str>,
    container_kind: Option<SymbolKind>,
) -> Vec<SymbolInfo> {
    let is_member = matches!(
        container_kind,
        Some(SymbolKind::Class) | Some(SymbolKind::Struct)
    );
    fields(node, "declarator")
        .into_iter()
        .map(|declarator| {
            let name = unwrap_declarator_name(ctx, declarator)
                .unwrap_or_else(|| ctx.text(declarator).to_owned());
            let kind = if is_function_declarator(declarator) {
                if is_member {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                }
            } else if is_constant_style_name(&name) {
                SymbolKind::Constant
            } else {
                SymbolKind::Variable
            };
            let signature = declaration_signature(ctx, node, declarator);
            create_symbol_info(ctx, name, kind, node, signature, exported, parent_name)
        })
        .collect()
}

/// One `Type` symbol per declarator of a typedef.
pub(crate) fn extract_cpp_typedef_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent_name: Option<&str>,
) -> Vec<SymbolInfo> {
    fields(node, "declarator")
        .into_iter()
        .map(|declarator| {
            let name = unwrap_declarator_name(ctx, declarator)
                .unwrap_or_else(|| ctx.text(declarator).to_owned());
            let signature = statement_signature(ctx, node);
            create_symbol_info(
                ctx,
                name,
                SymbolKind::Type,
                node,
                signature,
                exported,
                parent_name,
            )
        })
        .collect()
}

/// The phantom-enum signature: the text from the target start up to the initializer, without a
/// trailing `=`, whitespace-normalised.
pub(crate) fn phantom_enum_signature(ctx: &Ctx, target: Node, init: Node) -> String {
    static TAIL: LazyLock<Regex> = LazyLock::new(|| js_regex("{ws}*=?{ws}*$"));
    normalize_whitespace(&remove_first(
        &TAIL,
        ctx.slice(target.start_byte(), init.start_byte()),
    ))
}

fn is_name_chain_kind(kind: &str) -> bool {
    matches!(
        kind,
        "qualified_identifier" | "template_function" | "template_method" | "destructor_name"
    )
}

/// The `name` side of a qualified identifier whose chain is a callee.
/// `parent` is `node.parent()`, which the caller already holds (computing it from the tree is
/// costly), and `parent_kind` its type.
pub(crate) fn is_qualified_call_name(node: Node, parent: Option<Node>, parent_kind: &str) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    if parent_kind != "qualified_identifier" {
        return false;
    }
    if field(parent, "name").map(|n| n.id()) != Some(node.id()) {
        return false;
    }
    let mut chain_top = parent;
    while let Some(up) = chain_top.parent() {
        if up.kind() != "qualified_identifier" {
            break;
        }
        chain_top = up;
    }
    let Some(call) = chain_top.parent() else {
        return false;
    };
    call.kind() == "call_expression"
        && field(call, "function").map(|n| n.id()) == Some(chain_top.id())
}

/// True when `node` is part of a definition name. `parent` is `node.parent()` and `parent_kind` its
/// type; the walk up only starts when the parent extends a qualified name, so for every other node
/// (all of them in JavaScript) the answer is `false` without touching the tree.
pub(crate) fn is_part_of_definition_name(
    node: Node,
    parent: Option<Node>,
    parent_kind: &str,
) -> bool {
    if parent.is_none() || !is_name_chain_kind(parent_kind) {
        return false;
    }
    let mut chain_top = node;
    let mut looped = false;
    let mut current = parent;
    while let Some(up) = current {
        if !is_name_chain_kind(up.kind()) {
            break;
        }
        chain_top = up;
        looped = true;
        current = up.parent();
    }
    let Some(current) = current else {
        return false;
    };
    if !looped {
        return false;
    }
    if is_wrapper(current) {
        return inner_declarator(current).map(|n| n.id()) == Some(chain_top.id());
    }
    if matches!(
        current.kind(),
        "function_definition" | "declaration" | "field_declaration"
    ) {
        return fields(current, "declarator")
            .iter()
            .any(|child| child.id() == chain_top.id());
    }
    false
}
