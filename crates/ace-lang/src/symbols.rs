//! The symbol pass: declaration extractors and the recursive descent. Packet P3 (units E, G).
//! Oracle: `parser.ts:504-1135` (extractors), `1139-1451` (`extractSymbols`,
//! `attachChildSymbols`).

use std::collections::HashMap;
use std::sync::LazyLock;

use ace_core::{SymbolInfo, SymbolKind, estimate_tokens};
use regex::Regex;
use tree_sitter::Node;

use crate::cpp::{
    extract_cpp_declaration_symbols, extract_cpp_typedef_symbols, is_constant_style_name,
    is_forward_declaration, is_function_declarator, is_macro_like_name,
    is_out_of_line_ctor_or_dtor, phantom_enum_initializer, phantom_enum_signature,
    unwrap_declarator_name,
};
use crate::doc_comments::{
    extract_leading_doc_comment, extract_trailing_doc_comment, js_regex, normalize_whitespace,
};
use crate::signatures::{
    declaration_signature, extract_assignment_signature, extract_signature, get_node_name,
    statement_signature, strip_trailing_arrow,
};
use crate::tables::{
    C_TYPE_SPECIFIER_TYPES, GUARDED_BLOCK_TYPES, GUARDED_DEFINITION_KINDS,
    RECURSIVE_CONTAINER_TYPES, WRAPPER_TYPES, symbol_kind_for,
};
use crate::tree::{
    Ctx, children, end_line, field, fields, find_child, first_descendant_of_type, named_children,
    start_line,
};

/// `createSymbolInfo`.
pub(crate) fn create_symbol_info(
    ctx: &Ctx,
    name: String,
    kind: SymbolKind,
    node: Node,
    signature: String,
    exported: bool,
    parent: Option<&str>,
) -> SymbolInfo {
    let row = node.start_position().row;
    let doc_comment = extract_leading_doc_comment(&ctx.lines, row as u32 + 1)
        .or_else(|| extract_trailing_doc_comment(ctx.lines.get(row).copied()));
    plain_symbol(
        ctx,
        name,
        kind,
        node,
        signature,
        exported,
        parent,
        doc_comment,
    )
}

/// A symbol literal with an explicit doc comment (the prototype, CSS and HTML paths use only the
/// leading doc comment).
#[allow(clippy::too_many_arguments)]
fn plain_symbol(
    ctx: &Ctx,
    name: String,
    kind: SymbolKind,
    node: Node,
    signature: String,
    exported: bool,
    parent: Option<&str>,
    doc_comment: Option<String>,
) -> SymbolInfo {
    SymbolInfo {
        id: None,
        name,
        kind,
        line_start: start_line(node),
        line_end: end_line(node),
        doc_comment,
        tokens: estimate_tokens(ctx.text(node)),
        signature_tokens: estimate_tokens(&signature),
        signature,
        children: Vec::new(),
        exported,
        parent: parent.map(str::to_owned),
    }
}

fn leading_doc(ctx: &Ctx, node: Node) -> Option<String> {
    extract_leading_doc_comment(&ctx.lines, start_line(node))
}

/// `classifyAssignedKind`.
fn classify_assigned_kind(name: &str, parent: Option<&str>) -> SymbolKind {
    if is_constant_style_name(name) {
        SymbolKind::Constant
    } else if parent.is_some_and(|p| !p.is_empty()) {
        SymbolKind::Property
    } else {
        SymbolKind::Variable
    }
}

/// `extractAssignedValueSymbol`.
fn extract_assigned_value_symbol(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Option<SymbolInfo> {
    if !matches!(node.kind(), "assignment" | "assignment_expression") {
        return None;
    }
    let left =
        field(node, "left").or_else(|| find_child(node, &["identifier", "variable_name"]))?;
    if !matches!(left.kind(), "identifier" | "variable_name") {
        return None;
    }
    let name = ctx.text(left).to_owned();
    let kind = classify_assigned_kind(&name, parent);
    let signature = extract_assignment_signature(ctx, node);
    Some(create_symbol_info(
        ctx, name, kind, node, signature, exported, parent,
    ))
}

fn declaration_elements<'t>(node: Node<'t>, types: &[&str]) -> Vec<Node<'t>> {
    children(node)
        .into_iter()
        .filter(|c| types.contains(&c.kind()))
        .collect()
}

/// `extractVariableDeclarationSymbols`.
fn extract_variable_declaration_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    let declaration_kind = find_child(node, &["const", "let", "var"])
        .map(|c| c.kind())
        .unwrap_or("let");
    let kind = if declaration_kind == "const" {
        SymbolKind::Constant
    } else {
        SymbolKind::Variable
    };
    let mut symbols = Vec::new();
    for declarator in declaration_elements(node, &["variable_declarator"]) {
        let value = field(declarator, "value").or_else(|| field(declarator, "init"));
        let signature = declaration_signature(ctx, node, declarator);
        let name = get_node_name(ctx, declarator);
        let is_function = value.is_some_and(|v| {
            matches!(
                v.kind(),
                "arrow_function" | "function_expression" | "function"
            )
        });
        let symbol_kind = if is_function {
            SymbolKind::Function
        } else {
            kind
        };
        symbols.push(create_symbol_info(
            ctx,
            name,
            symbol_kind,
            declarator,
            signature,
            exported,
            parent,
        ));
    }
    symbols
}

/// `extractConstDeclarationSymbols`, `extractVarDeclarationSymbols` (Go, PHP): one symbol per element.
fn extract_element_symbols(
    ctx: &Ctx,
    node: Node,
    element_types: &[&str],
    kind: SymbolKind,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    declaration_elements(node, element_types)
        .into_iter()
        .map(|element| {
            let name = get_node_name(ctx, element);
            let signature = declaration_signature(ctx, node, element);
            create_symbol_info(ctx, name, kind, element, signature, exported, parent)
        })
        .collect()
}

/// `extractPropertyDeclarationSymbols`.
fn extract_property_declaration_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    let elements = declaration_elements(node, &["property_element"]);
    if elements.is_empty() {
        return vec![create_symbol_info(
            ctx,
            get_node_name(ctx, node),
            SymbolKind::Property,
            node,
            statement_signature(ctx, node),
            exported,
            parent,
        )];
    }
    extract_element_symbols(
        ctx,
        node,
        &["property_element"],
        SymbolKind::Property,
        exported,
        parent,
    )
}

/// `extractFieldSymbols`.
fn extract_field_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    if matches!(node.kind(), "field_definition" | "public_field_definition") {
        return vec![create_symbol_info(
            ctx,
            get_node_name(ctx, node),
            SymbolKind::Property,
            node,
            statement_signature(ctx, node),
            exported,
            parent,
        )];
    }
    if node.kind() != "field_declaration" {
        return Vec::new();
    }
    let declarators = declaration_elements(node, &["variable_declarator"]);
    if !declarators.is_empty() {
        let modifiers = find_child(node, &["modifiers"])
            .map(|m| ctx.text(m))
            .unwrap_or("");
        let kind = if modifiers.contains("static") && modifiers.contains("final") {
            SymbolKind::Constant
        } else {
            SymbolKind::Property
        };
        return extract_element_symbols(
            ctx,
            node,
            &["variable_declarator"],
            kind,
            exported,
            parent,
        );
    }

    let cpp_declarators = fields(node, "declarator");
    if cpp_declarators.len() > 1 {
        return cpp_declarators
            .into_iter()
            .map(|declarator| {
                let name = unwrap_declarator_name(ctx, declarator)
                    .unwrap_or_else(|| ctx.text(declarator).to_owned());
                let kind = if is_function_declarator(declarator) {
                    SymbolKind::Method
                } else {
                    SymbolKind::Property
                };
                let signature = declaration_signature(ctx, node, declarator);
                create_symbol_info(ctx, name, kind, node, signature, exported, parent)
            })
            .collect();
    }

    let declarator = cpp_declarators.first().copied();
    if node.has_error()
        && let Some(declarator) = declarator
        && declarator.kind() == "field_identifier"
        && is_macro_like_name(ctx.text(declarator))
    {
        return Vec::new();
    }
    let kind = if declarator.is_some_and(is_function_declarator) {
        SymbolKind::Method
    } else {
        SymbolKind::Property
    };
    vec![create_symbol_info(
        ctx,
        get_node_name(ctx, node),
        kind,
        node,
        statement_signature(ctx, node),
        exported,
        parent,
    )]
}

/// `extractDeclarationSymbols`.
fn extract_declaration_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
    container_kind: Option<SymbolKind>,
) -> Vec<SymbolInfo> {
    match node.kind() {
        "lexical_declaration" | "variable_declaration" => {
            extract_variable_declaration_symbols(ctx, node, exported, parent)
        }
        "const_declaration" => extract_element_symbols(
            ctx,
            node,
            &["const_element", "const_spec"],
            SymbolKind::Constant,
            exported,
            parent,
        ),
        "var_declaration" => extract_element_symbols(
            ctx,
            node,
            &["var_spec"],
            SymbolKind::Variable,
            exported,
            parent,
        ),
        "declaration" => {
            extract_cpp_declaration_symbols(ctx, node, exported, parent, container_kind)
        }
        "type_definition" => extract_cpp_typedef_symbols(ctx, node, exported, parent),
        "property_declaration" => extract_property_declaration_symbols(ctx, node, exported, parent),
        "field_definition" | "public_field_definition" | "field_declaration" => {
            extract_field_symbols(ctx, node, exported, parent)
        }
        "const_item" => vec![create_symbol_info(
            ctx,
            get_node_name(ctx, node),
            SymbolKind::Constant,
            node,
            statement_signature(ctx, node),
            exported,
            parent,
        )],
        "static_item" => vec![create_symbol_info(
            ctx,
            get_node_name(ctx, node),
            SymbolKind::Variable,
            node,
            statement_signature(ctx, node),
            exported,
            parent,
        )],
        _ => Vec::new(),
    }
}

/// `getGoReceiverTypeName`.
fn go_receiver_type_name(ctx: &Ctx, node: Node) -> Option<String> {
    let receiver = field(node, "receiver")?;
    let param = named_children(receiver)
        .into_iter()
        .find(|c| c.kind() == "parameter_declaration");
    let mut type_node = param.and_then(|p| field(p, "type"));
    while let Some(current) = type_node {
        if !matches!(current.kind(), "pointer_type" | "generic_type") {
            break;
        }
        type_node = field(current, "type").or_else(|| {
            named_children(current).into_iter().find(|c| {
                matches!(
                    c.kind(),
                    "type_identifier" | "generic_type" | "pointer_type"
                )
            })
        });
    }
    let type_node = type_node?;
    if type_node.kind() == "type_identifier" {
        return Some(ctx.text(type_node).to_owned());
    }
    // `descendantsOfType` starts below the node itself.
    children(type_node)
        .into_iter()
        .find_map(|child| first_descendant_of_type(child, "type_identifier"))
        .map(|n| ctx.text(n).to_owned())
}

/// `getMemberContainer`.
fn member_container<'t>(node: Node<'t>, kind: SymbolKind) -> Option<Node<'t>> {
    if kind == SymbolKind::Type && node.kind() == "type_declaration" {
        let type_spec = find_child(node, &["type_spec"])?;
        let struct_type = find_child(type_spec, &["struct_type"])?;
        return find_child(struct_type, &["field_declaration_list"]);
    }
    if !matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Struct
            | SymbolKind::Trait
            | SymbolKind::Impl
            | SymbolKind::Type
            | SymbolKind::Namespace
            | SymbolKind::Enum
    ) {
        return None;
    }
    field(node, "body")
        .or_else(|| field(node, "block"))
        .or_else(|| {
            find_child(
                node,
                &[
                    "declaration_list",
                    "field_declaration_list",
                    "class_body",
                    "block",
                    "statement_block",
                ],
            )
        })
}

/// `extractPrototypeMethodSymbols`.
fn extract_prototype_method_symbols(ctx: &Ctx, node: Node, exported: bool) -> Vec<SymbolInfo> {
    if node.kind() != "assignment_expression" {
        return Vec::new();
    }
    let mut targets = Vec::new();
    let mut current = node;
    while current.kind() == "assignment_expression" {
        let (Some(left), Some(right)) = (field(current, "left"), field(current, "right")) else {
            return Vec::new();
        };
        targets.push(left);
        current = right;
    }
    if !matches!(
        current.kind(),
        "function_expression" | "function" | "arrow_function"
    ) {
        return Vec::new();
    }
    let signature = match field(current, "body") {
        Some(body) => normalize_whitespace(&strip_trailing_arrow(ace_core::text::js_trim(
            ctx.slice(node.start_byte(), body.start_byte()),
        ))),
        None => extract_assignment_signature(ctx, node),
    };
    let mut symbols = Vec::new();
    for left in targets {
        if left.kind() != "member_expression" {
            return Vec::new();
        }
        let method = field(left, "property");
        let prototype_target = field(left, "object");
        let (Some(method), Some(prototype_target)) = (method, prototype_target) else {
            return Vec::new();
        };
        if method.kind() != "property_identifier" || prototype_target.kind() != "member_expression"
        {
            return Vec::new();
        }
        let prototype_property = field(prototype_target, "property");
        let owner = field(prototype_target, "object");
        let (Some(prototype_property), Some(owner)) = (prototype_property, owner) else {
            return Vec::new();
        };
        if ctx.text(prototype_property) != "prototype" {
            return Vec::new();
        }
        symbols.push(plain_symbol(
            ctx,
            ctx.text(method).to_owned(),
            SymbolKind::Method,
            node,
            signature.clone(),
            exported,
            Some(ctx.text(owner)),
            leading_doc(ctx, node),
        ));
    }
    symbols
}

/// `extractCssSelector`.
fn css_selector(ctx: &Ctx, node: Node) -> String {
    let selector = find_child(node, &["selectors"]).unwrap_or(node);
    normalize_whitespace(ctx.text(selector))
}

/// `extractHtmlAttributeValue`.
fn html_attribute_value(ctx: &Ctx, start_tag: Node, attr_name: &str) -> Option<String> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        js_regex("^([^{ws}=]+)(?:=(?:'(?<sq>{dot}*?)'|\"(?<dq>{dot}*?)\"|(?<bare>{dot}*?)))?$")
    });
    for child in children(start_tag) {
        if child.kind() != "attribute" {
            continue;
        }
        let Some(caps) = RE.captures(ctx.text(child)) else {
            continue;
        };
        if caps.get(1).map(|m| m.as_str()) != Some(attr_name) {
            continue;
        }
        let value = caps
            .name("sq")
            .or_else(|| caps.name("dq"))
            .or_else(|| caps.name("bare"))
            .map(|m| m.as_str().to_owned())
            .unwrap_or_default();
        return Some(value);
    }
    None
}

/// `extractHtmlSymbol`.
fn extract_html_symbol(ctx: &Ctx, node: Node, parent: Option<&str>) -> Vec<SymbolInfo> {
    let Some(start_tag) = find_child(node, &["start_tag"]) else {
        return Vec::new();
    };
    let Some(tag_name) = find_child(start_tag, &["tag_name"]).map(|t| ctx.text(t)) else {
        return Vec::new();
    };
    let (kind, name) = if tag_name.contains('-') {
        (SymbolKind::Component, tag_name.to_owned())
    } else {
        match html_attribute_value(ctx, start_tag, "id") {
            Some(id) if !id.is_empty() => (SymbolKind::Element, format!("#{id}")),
            _ => return Vec::new(),
        }
    };
    let signature = normalize_whitespace(ctx.text(start_tag));
    vec![plain_symbol(
        ctx,
        name,
        kind,
        node,
        signature,
        false,
        parent,
        leading_doc(ctx, node),
    )]
}

/// `guardedBlocks`.
fn guarded_blocks(node: Node) -> Vec<Node> {
    let mut blocks = Vec::new();
    for child in named_children(node) {
        if GUARDED_BLOCK_TYPES.contains(&child.kind()) {
            blocks.push(child);
        } else if matches!(
            child.kind(),
            "else_clause" | "else_if_clause" | "if_statement"
        ) {
            blocks.extend(guarded_blocks(child));
        }
    }
    blocks
}

/// `extractSymbols`.
pub(crate) fn extract_symbols(
    ctx: &Ctx,
    node: Node,
    parent_name: Option<&str>,
    is_exported: bool,
    container_kind: Option<SymbolKind>,
) -> Vec<SymbolInfo> {
    let mut symbols = Vec::new();
    let mut effective_parent: Option<String> = parent_name.map(str::to_owned);

    for child in children(node) {
        let mut exported = is_exported;
        let mut target = child;
        let parent_owned = effective_parent.clone();
        let parent_name = parent_owned.as_deref();

        if matches!(child.kind(), "export_statement" | "export_declaration") {
            exported = true;
            let decl = children(child).into_iter().find(|c| {
                !WRAPPER_TYPES.contains(&c.kind()) && c.kind() != "export" && c.kind() != "default"
            });
            match decl {
                Some(decl) => target = decl,
                None => continue,
            }
        }

        if child.kind() == "if_statement" {
            for block in guarded_blocks(child) {
                symbols.extend(
                    extract_symbols(ctx, block, parent_name, exported, container_kind)
                        .into_iter()
                        .filter(|s| GUARDED_DEFINITION_KINDS.contains(&s.kind)),
                );
            }
            continue;
        }

        if child.kind() == "decorated_definition"
            && let Some(inner) = find_child(child, &["function_definition", "class_definition"])
        {
            target = inner;
        }

        if child.kind() == "template_declaration"
            && let Some(inner) = find_child(
                child,
                &[
                    "function_definition",
                    "class_specifier",
                    "struct_specifier",
                    "union_specifier",
                    "declaration",
                    "alias_declaration",
                ],
            )
        {
            target = inner;
        }

        if matches!(target.kind(), "declaration" | "field_declaration")
            && let Some(type_node) = field(target, "type")
            && fields(target, "declarator").is_empty()
            && C_TYPE_SPECIFIER_TYPES.contains(&type_node.kind())
            && field(type_node, "body").is_some()
        {
            target = type_node;
        }

        if is_forward_declaration(target) {
            continue;
        }

        if let Some(phantom) = phantom_enum_initializer(ctx, target)
            && let Some(enum_node) = field(target, "type")
        {
            let enum_name = get_node_name(ctx, enum_node);
            let signature = phantom_enum_signature(ctx, target, phantom);
            symbols.push(create_symbol_info(
                ctx,
                enum_name.clone(),
                SymbolKind::Enum,
                target,
                signature,
                exported,
                parent_name,
            ));
            if enum_name != "<anonymous>" {
                for entry in named_children(phantom) {
                    let name_node = if entry.kind() == "assignment_expression" {
                        field(entry, "left")
                    } else {
                        Some(entry)
                    };
                    let Some(name_node) = name_node else { continue };
                    if name_node.kind() != "identifier" {
                        continue;
                    }
                    symbols.push(create_symbol_info(
                        ctx,
                        ctx.text(name_node).to_owned(),
                        SymbolKind::Constant,
                        entry,
                        normalize_whitespace(ctx.text(entry)),
                        exported,
                        Some(&enum_name),
                    ));
                }
            }
            continue;
        }

        let mut kind = symbol_kind_for(target.kind());

        if target.kind() == "function_definition"
            && (matches!(
                container_kind,
                Some(SymbolKind::Class) | Some(SymbolKind::Struct)
            ) || is_out_of_line_ctor_or_dtor(ctx, target))
        {
            kind = Some(SymbolKind::Method);
        }

        if target.kind() == "rule_set" {
            let name = css_selector(ctx, target);
            symbols.push(plain_symbol(
                ctx,
                name.clone(),
                SymbolKind::Selector,
                target,
                name,
                exported,
                parent_name,
                leading_doc(ctx, target),
            ));
            symbols.extend(extract_symbols(ctx, target, parent_name, exported, None));
            continue;
        }

        if target.kind() == "element" {
            symbols.extend(extract_html_symbol(ctx, target, parent_name));
            symbols.extend(extract_symbols(ctx, target, parent_name, exported, None));
            continue;
        }

        if target.kind() == "expression_statement"
            && let Some(expression) = children(target).into_iter().find(|c| c.kind() != ";")
        {
            let prototype_methods = extract_prototype_method_symbols(ctx, expression, exported);
            if !prototype_methods.is_empty() {
                symbols.extend(prototype_methods);
                continue;
            }
            if let Some(assigned) =
                extract_assigned_value_symbol(ctx, expression, exported, parent_name)
            {
                symbols.push(assigned);
                continue;
            }
            if expression.kind() == "internal_module" {
                target = expression;
                kind = Some(SymbolKind::Namespace);
            }
        }

        if target.kind() == "module" {
            let name_node = field(target, "name");
            if name_node.is_some_and(|n| n.kind() == "string") {
                continue;
            }
            if name_node.is_some() {
                kind = Some(SymbolKind::Namespace);
            } else {
                symbols.extend(extract_symbols(
                    ctx,
                    target,
                    parent_name,
                    exported,
                    container_kind,
                ));
                continue;
            }
        }

        if target.kind() == "mod_item" && field(target, "body").is_none() {
            continue;
        }

        let declaration_symbols =
            extract_declaration_symbols(ctx, target, exported, parent_name, container_kind);
        if !declaration_symbols.is_empty() {
            symbols.extend(declaration_symbols);
            continue;
        }

        if let Some(kind) = kind {
            let namespace_name_node = if kind == SymbolKind::Namespace {
                field(target, "name")
            } else {
                None
            };
            let name = match namespace_name_node {
                Some(n) if matches!(n.kind(), "qualified_name" | "nested_identifier") => {
                    normalize_whitespace(ctx.text(n))
                }
                _ => get_node_name(ctx, target),
            };
            let signature = if target.kind() == "enumerator" {
                normalize_whitespace(ctx.text(target))
            } else {
                extract_signature(ctx, target)
            };
            let receiver;
            let owner = if target.kind() == "method_declaration" {
                receiver = go_receiver_type_name(ctx, target);
                receiver.as_deref().or(parent_name)
            } else {
                parent_name
            };
            symbols.push(create_symbol_info(
                ctx,
                name.clone(),
                kind,
                target,
                signature,
                exported,
                owner,
            ));

            if target.kind() == "file_scoped_namespace_declaration" && name != "<anonymous>" {
                effective_parent = Some(name);
                continue;
            }

            if let Some(body) = member_container(target, kind)
                && name != "<anonymous>"
            {
                symbols.extend(extract_symbols(
                    ctx,
                    body,
                    Some(&name),
                    exported,
                    Some(kind),
                ));
            }
            continue;
        }

        if WRAPPER_TYPES.contains(&target.kind())
            || RECURSIVE_CONTAINER_TYPES.contains(&target.kind())
        {
            symbols.extend(extract_symbols(
                ctx,
                target,
                parent_name,
                exported,
                container_kind,
            ));
        }
    }

    symbols
}

/// `attachChildSymbols`: first symbol of each name owns; children appended once, in order.
pub(crate) fn attach_child_symbols(symbols: &mut [SymbolInfo]) {
    let mut owners: HashMap<String, usize> = HashMap::new();
    for (index, symbol) in symbols.iter().enumerate() {
        owners.entry(symbol.name.clone()).or_insert(index);
    }
    for index in 0..symbols.len() {
        let Some(parent) = symbols[index].parent.clone() else {
            continue;
        };
        if parent.is_empty() {
            continue;
        }
        let Some(&owner) = owners.get(&parent) else {
            continue;
        };
        if owner == index {
            continue;
        }
        let name = symbols[index].name.clone();
        if !symbols[owner].children.contains(&name) {
            symbols[owner].children.push(name);
        }
    }
}
