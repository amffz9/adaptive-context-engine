//! The symbol pass: declaration extractors and the recursive descent. Packet P3 (units E, G).
//! Oracle: `parser.ts:504-1135` (extractors), `1139-1451` (`extractSymbols`,
//! `attachChildSymbols`).

use std::collections::HashMap;
use std::sync::LazyLock;

use ace_core::deviation::{self, Deviation};
use ace_core::text::js_trim;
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
    declaration_prefix, declaration_signature, extract_assignment_signature, extract_signature,
    get_node_name, go_embedded_field_name, rust_impl_type_name, statement_signature,
    strip_trailing_arrow, strip_trailing_brace, strip_trailing_semicolon,
};
use crate::tables::{
    C_TYPE_SPECIFIER_TYPES, GUARDED_BLOCK_TYPES, GUARDED_DEFINITION_KINDS, JAVA_MEMBER_BODY_TYPES,
    RECURSIVE_CONTAINER_TYPES, WRAPPER_TYPES, fixed_symbol_kind_for, symbol_kind_for,
};
use crate::tree::{
    Ctx, Grammar, children, end_line, field, fields, find_child, first_descendant_of_type,
    named_children, start_line,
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

/// `extractAssignedValueSymbol`. Under `X1-py` (item 43) a Python tuple target (`p, q = 1, 2`)
/// gives one symbol per identifier and a chained assignment (`r = s = 3`) one per target, each
/// spanning the whole statement with its signature; the oracle gives the first plain target only.
fn extract_assigned_value_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    if !matches!(node.kind(), "assignment" | "assignment_expression") {
        return Vec::new();
    }
    let Some(left) =
        field(node, "left").or_else(|| find_child(node, &["identifier", "variable_name"]))
    else {
        return Vec::new();
    };
    let python = node.kind() == "assignment"
        && ctx.grammar() == Grammar::Python
        && deviation::active(Deviation::X1Py);
    let oracle_target = matches!(left.kind(), "identifier" | "variable_name");
    let mut targets = Vec::new();
    if python {
        let mut current = node;
        loop {
            if let Some(target) = field(current, "left") {
                collect_python_targets(target, &mut targets);
            }
            match field(current, "right") {
                Some(right) if right.kind() == "assignment" => current = right,
                _ => break,
            }
        }
        if targets.len() > usize::from(oracle_target) {
            deviation::fired(Deviation::X1Py);
        }
    } else if oracle_target {
        targets.push(left);
    }
    if targets.is_empty() {
        return Vec::new();
    }
    let signature = extract_assignment_signature(ctx, node);
    targets
        .into_iter()
        .map(|target| {
            let name = ctx.text(target).to_owned();
            let kind = classify_assigned_kind(&name, parent);
            create_symbol_info(ctx, name, kind, node, signature.clone(), exported, parent)
        })
        .collect()
}

/// The identifiers a Python assignment target binds (`X1-py`): a plain identifier, or every
/// identifier of a `pattern_list` / `tuple_pattern` (nested, and `*rest`). Attribute and subscript
/// targets bind no symbol.
fn collect_python_targets<'t>(target: Node<'t>, out: &mut Vec<Node<'t>>) {
    match target.kind() {
        "identifier" => out.push(target),
        "pattern_list" | "tuple_pattern" | "list_splat_pattern" => {
            for child in named_children(target) {
                collect_python_targets(child, out);
            }
        }
        _ => {}
    }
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
    // Kotlin: `val`/`var` declarations nest their name inside a `variable_declaration` child
    // rather than exposing a `name` field. Destructuring declarations are not extracted.
    if let Some(variable) = find_child(node, &["variable_declaration"]) {
        let name = find_child(variable, &["identifier"])
            .map(|n| ctx.text(n).to_owned())
            .unwrap_or_else(|| "<anonymous>".to_owned());
        let modifiers = find_child(node, &["modifiers"])
            .map(|m| ctx.text(m))
            .unwrap_or("");
        let kind = if modifiers.contains("const") {
            SymbolKind::Constant
        } else {
            SymbolKind::Property
        };
        return vec![create_symbol_info(
            ctx,
            name,
            kind,
            node,
            statement_signature(ctx, node),
            exported,
            parent,
        )];
    }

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

/// C# `field_declaration` / `event_field_declaration` under `X1-cs` (item 39): one property per
/// `variable_declaration > variable_declarator`, named by its `name` (the oracle gives one
/// `<anonymous>` property per field and nothing for an event). One declarator keeps the oracle's
/// statement signature; several get the shared prefix plus their own declarator.
fn extract_csharp_field_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Option<Vec<SymbolInfo>> {
    let declaration = find_child(node, &["variable_declaration"])?;
    let declarators = declaration_elements(declaration, &["variable_declarator"]);
    if declarators.is_empty() {
        return None;
    }
    let single = declarators.len() == 1;
    let outer_prefix = declaration_prefix(ctx, node, "variable_declaration");
    let symbols: Vec<SymbolInfo> = declarators
        .into_iter()
        .map(|declarator| {
            let signature = if single {
                statement_signature(ctx, node)
            } else {
                let inner = declaration_signature(ctx, declaration, declarator);
                normalize_whitespace(&format!("{outer_prefix} {inner}"))
            };
            create_symbol_info(
                ctx,
                get_node_name(ctx, declarator),
                SymbolKind::Property,
                node,
                signature,
                exported,
                parent,
            )
        })
        .collect();
    deviation::fired(Deviation::X1Cs);
    Some(symbols)
}

/// Go struct `field_declaration` under `X1-go` (item 41): one property per `name` (`a, b int`), and
/// an embedded field named by its type's last identifier (`sync.Mutex` -> `Mutex`). `None` for a
/// single named field, which the oracle path already extracts the same way.
fn extract_go_field_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Option<Vec<SymbolInfo>> {
    let name_nodes: Vec<Node> = fields(node, "name")
        .into_iter()
        .filter(|n| n.is_named())
        .collect();
    let names: Vec<String> = match name_nodes.as_slice() {
        [] => vec![go_embedded_field_name(ctx, node)?],
        [_] => return None,
        many => many.iter().map(|n| ctx.text(*n).to_owned()).collect(),
    };
    if names.len() > 1 || names[0] != get_node_name(ctx, node) {
        deviation::fired(Deviation::X1Go);
    }
    let signature = statement_signature(ctx, node);
    Some(
        names
            .into_iter()
            .map(|name| {
                create_symbol_info(
                    ctx,
                    name,
                    SymbolKind::Property,
                    node,
                    signature.clone(),
                    exported,
                    parent,
                )
            })
            .collect(),
    )
}

/// `extractFieldSymbols`.
fn extract_field_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    if ctx.grammar() == Grammar::CSharp
        && matches!(node.kind(), "field_declaration" | "event_field_declaration")
        && deviation::active(Deviation::X1Cs)
        && let Some(symbols) = extract_csharp_field_symbols(ctx, node, exported, parent)
    {
        return symbols;
    }
    if ctx.grammar() == Grammar::Go
        && node.kind() == "field_declaration"
        && deviation::active(Deviation::X1Go)
        && let Some(symbols) = extract_go_field_symbols(ctx, node, exported, parent)
    {
        return symbols;
    }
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

/// Go `var_declaration` / `const_declaration` under `X1-go` (item 41): one symbol per `name` of
/// every spec, grouped ones (`var (...)`, `const (...)`) included, each spanning its spec with the
/// signature `<keyword> <spec>`. The oracle skips a `var_spec_list`, gives a grouped const the
/// prefix `const (`, and names a multi-name spec by its first name only.
fn extract_go_spec_symbols(
    ctx: &Ctx,
    node: Node,
    keyword: &str,
    kind: SymbolKind,
    exported: bool,
    parent: Option<&str>,
) -> Vec<SymbolInfo> {
    let spec_type = if keyword == "var" {
        "var_spec"
    } else {
        "const_spec"
    };
    let mut specs = Vec::new();
    let mut grouped = find_child(node, &["("]).is_some();
    for child in children(node) {
        if child.kind() == spec_type {
            specs.push(child);
        } else if child.kind() == "var_spec_list" {
            grouped = true;
            specs.extend(declaration_elements(child, &[spec_type]));
        }
    }
    let mut symbols = Vec::new();
    for spec in specs {
        // The grammar's `name` field also covers the commas between names.
        let names: Vec<Node> = fields(spec, "name")
            .into_iter()
            .filter(|n| n.is_named())
            .collect();
        if grouped || names.len() > 1 {
            deviation::fired(Deviation::X1Go);
        }
        let signature = normalize_whitespace(&strip_trailing_semicolon(&format!(
            "{keyword} {}",
            ctx.text(spec)
        )));
        for name in names {
            symbols.push(create_symbol_info(
                ctx,
                ctx.text(name).to_owned(),
                kind,
                spec,
                signature.clone(),
                exported,
                parent,
            ));
        }
    }
    symbols
}

/// Go `type_declaration` under `X1-go` (item 41): one type per `type_spec` / `type_alias`, a
/// grouped one (`type (...)`) spanning its spec with the signature `type <spec first line>`, and
/// each struct's fields under it. `None` (oracle path, same output) for a lone `type_spec`; the
/// oracle names a grouped declaration after its first spec with the signature `type (`, and a
/// lone alias `<anonymous>`.
fn extract_go_type_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
) -> Option<Vec<SymbolInfo>> {
    let grouped = find_child(node, &["("]).is_some();
    let specs = declaration_elements(node, &["type_spec", "type_alias"]);
    if !grouped && !specs.iter().any(|s| s.kind() == "type_alias") {
        return None;
    }
    deviation::fired(Deviation::X1Go);
    let mut symbols = Vec::new();
    for spec in specs {
        let name = field(spec, "name")
            .map(|n| ctx.text(n).to_owned())
            .unwrap_or_else(|| "<anonymous>".to_owned());
        let (span, signature) = if grouped {
            let first_line = ctx.text(spec).split('\n').next().unwrap_or("");
            let spec_signature = js_trim(&strip_trailing_brace(first_line)).to_owned();
            (spec, format!("type {spec_signature}"))
        } else {
            (node, extract_signature(ctx, node))
        };
        symbols.push(create_symbol_info(
            ctx,
            name.clone(),
            SymbolKind::Type,
            span,
            signature,
            exported,
            parent,
        ));
        if name == "<anonymous>" {
            continue;
        }
        let members = field(spec, "type")
            .filter(|t| t.kind() == "struct_type")
            .and_then(|t| find_child(t, &["field_declaration_list"]));
        if let Some(members) = members {
            symbols.extend(extract_symbols(
                ctx,
                members,
                Some(&name),
                exported,
                Some(SymbolKind::Type),
            ));
        }
    }
    Some(symbols)
}

/// `extractDeclarationSymbols`.
fn extract_declaration_symbols(
    ctx: &Ctx,
    node: Node,
    exported: bool,
    parent: Option<&str>,
    container_kind: Option<SymbolKind>,
) -> Vec<SymbolInfo> {
    if ctx.grammar() == Grammar::Go && deviation::active(Deviation::X1Go) {
        match node.kind() {
            "var_declaration" => {
                return extract_go_spec_symbols(
                    ctx,
                    node,
                    "var",
                    SymbolKind::Variable,
                    exported,
                    parent,
                );
            }
            "const_declaration" => {
                return extract_go_spec_symbols(
                    ctx,
                    node,
                    "const",
                    SymbolKind::Constant,
                    exported,
                    parent,
                );
            }
            _ => {}
        }
    }
    if node.kind() == "event_field_declaration"
        && ctx.grammar() == Grammar::CSharp
        && deviation::active(Deviation::X1Cs)
    {
        return extract_field_symbols(ctx, node, exported, parent);
    }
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

/// Kotlin's `class_declaration` covers plain classes, interfaces and `enum class` alike
/// (`classifyKotlinClassDeclaration`). An `interface` keyword is a bare unnamed child; `enum` is a
/// `class_modifier` under `modifiers`. Everything else (data, sealed, abstract, inner, annotation
/// classes) stays a class.
fn classify_kotlin_class_declaration(ctx: &Ctx, node: Node) -> SymbolKind {
    if children(node).iter().any(|c| c.kind() == "interface") {
        return SymbolKind::Interface;
    }
    let is_enum = find_child(node, &["modifiers"]).is_some_and(|modifiers| {
        children(modifiers)
            .iter()
            .any(|c| c.kind() == "class_modifier" && ctx.text(*c) == "enum")
    });
    if is_enum {
        SymbolKind::Enum
    } else {
        SymbolKind::Class
    }
}

/// `getMemberContainer`. `kotlin` adds `interface` to the container kinds (the oracle does so for
/// every grammar; the other grammars' interface bodies stay with `java_interface_body` and its
/// deviation).
fn member_container<'t>(node: Node<'t>, kind: SymbolKind, kotlin: bool) -> Option<Node<'t>> {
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
    ) && !(kotlin && kind == SymbolKind::Interface)
    {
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
                    "enum_class_body",
                    "block",
                    "statement_block",
                ],
            )
        })
}

/// Under `X1-java` (item 38): a Java interface's or annotation type's body, which the oracle's
/// `getMemberContainer` does not return (`Interface` is not a container kind).
fn java_interface_body<'t>(ctx: &Ctx, node: Node<'t>, kind: SymbolKind) -> Option<Node<'t>> {
    if kind != SymbolKind::Interface
        || ctx.grammar() != Grammar::Java
        || !deviation::active(Deviation::X1Java)
    {
        return None;
    }
    field(node, "body").filter(|body| JAVA_MEMBER_BODY_TYPES.contains(&body.kind()))
}

/// The name a symbol kind added by a deviation takes (`fixed_symbol_kind_for`): C# indexers
/// `this`, operators `operator <op>`, destructors `~<name>`; a Python type alias its `left` name.
fn fixed_symbol_name(ctx: &Ctx, node: Node, name: String) -> String {
    match node.kind() {
        "indexer_declaration" => "this".to_owned(),
        "operator_declaration" => match field(node, "operator") {
            Some(op) => format!("operator {}", ctx.text(op)),
            None => name,
        },
        "destructor_declaration" => format!("~{name}"),
        "type_alias_statement" => field(node, "left")
            .map(|left| {
                let ident = first_descendant_of_type(left, "identifier").unwrap_or(left);
                ctx.text(ident).to_owned()
            })
            .unwrap_or(name),
        _ => name,
    }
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

/// `guardedBlocks`. With `elif` set (`X1-py`, item 43) a Python `elif_clause` is searched too;
/// each block says whether it was reached through one (the oracle skips them).
fn guarded_blocks(node: Node, elif: bool) -> Vec<(Node, bool)> {
    let mut blocks = Vec::new();
    collect_guarded_blocks(node, elif, false, &mut blocks);
    blocks
}

fn collect_guarded_blocks<'t>(
    node: Node<'t>,
    elif: bool,
    via_elif: bool,
    blocks: &mut Vec<(Node<'t>, bool)>,
) {
    for child in named_children(node) {
        if GUARDED_BLOCK_TYPES.contains(&child.kind()) {
            blocks.push((child, via_elif));
        } else if matches!(
            child.kind(),
            "else_clause" | "else_if_clause" | "if_statement"
        ) {
            collect_guarded_blocks(child, elif, via_elif, blocks);
        } else if elif && child.kind() == "elif_clause" {
            collect_guarded_blocks(child, elif, true, blocks);
        }
    }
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
            let elif = ctx.grammar() == Grammar::Python && deviation::active(Deviation::X1Py);
            for (block, via_elif) in guarded_blocks(child, elif) {
                let before = symbols.len();
                symbols.extend(
                    extract_symbols(ctx, block, parent_name, exported, container_kind)
                        .into_iter()
                        .filter(|s| GUARDED_DEFINITION_KINDS.contains(&s.kind)),
                );
                if via_elif && symbols.len() > before {
                    deviation::fired(Deviation::X1Py);
                }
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
        let mut fixed_kind = None;
        if kind.is_none()
            && let Some((fixed, d)) = fixed_symbol_kind_for(ctx.grammar(), target.kind())
            && deviation::active(d)
        {
            kind = Some(fixed);
            fixed_kind = Some(d);
        }

        if target.kind() == "function_definition"
            && (matches!(
                container_kind,
                Some(SymbolKind::Class) | Some(SymbolKind::Struct)
            ) || is_out_of_line_ctor_or_dtor(ctx, target))
        {
            kind = Some(SymbolKind::Method);
        }

        if ctx.grammar() == Grammar::Kotlin {
            // One node type covers class/interface/enum class; `fun` inside a class, interface or
            // enum body is a method, not a free function.
            if target.kind() == "class_declaration" {
                kind = Some(classify_kotlin_class_declaration(ctx, target));
            }
            if target.kind() == "function_declaration"
                && matches!(
                    container_kind,
                    Some(SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum)
                )
            {
                kind = Some(SymbolKind::Method);
            }
        }

        if target.kind() == "at_rule"
            && matches!(ctx.grammar(), Grammar::Css | Grammar::Scss)
            && deviation::active(Deviation::X1Css)
        {
            // Item 45: rules inside `@layer`, `@container` and other block at-rules.
            if let Some(block) = find_child(target, &["block"]) {
                let nested = extract_symbols(ctx, block, parent_name, exported, container_kind);
                if !nested.is_empty() {
                    deviation::fired(Deviation::X1Css);
                }
                symbols.extend(nested);
            }
            continue;
        }

        if target.kind() == "declaration"
            && node.kind() == "stylesheet"
            && ctx.grammar() == Grammar::Scss
            && deviation::active(Deviation::X1Scss)
            && let Some(property) = find_child(target, &["property_name"])
            && ctx.text(property).starts_with('$')
        {
            // Item 44: a top-level `$variable: value;`.
            deviation::fired(Deviation::X1Scss);
            symbols.push(create_symbol_info(
                ctx,
                ctx.text(property).to_owned(),
                SymbolKind::Variable,
                target,
                statement_signature(ctx, target),
                exported,
                parent_name,
            ));
            continue;
        }

        if target.kind() == "type_declaration"
            && ctx.grammar() == Grammar::Go
            && deviation::active(Deviation::X1Go)
            && let Some(types) = extract_go_type_symbols(ctx, target, exported, parent_name)
        {
            symbols.extend(types);
            continue;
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
            let assigned = extract_assigned_value_symbols(ctx, expression, exported, parent_name);
            if !assigned.is_empty() {
                symbols.extend(assigned);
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
            let mut name = match namespace_name_node {
                Some(n) if matches!(n.kind(), "qualified_name" | "nested_identifier") => {
                    normalize_whitespace(ctx.text(n))
                }
                // Kotlin: an unnamed `companion object { ... }` is the class's "Companion" member at
                // runtime; an unnamed `constructor(...)` (secondary constructor) conventionally
                // shares its class's name.
                _ if target.kind() == "companion_object" && field(target, "name").is_none() => {
                    "Companion".to_owned()
                }
                _ if target.kind() == "secondary_constructor" => parent_name
                    .map(str::to_owned)
                    .unwrap_or_else(|| "<anonymous>".to_owned()),
                _ => get_node_name(ctx, target),
            };
            if let Some(d) = fixed_kind {
                deviation::fired(d);
                name = fixed_symbol_name(ctx, target, name);
            }
            if target.kind() == "impl_item"
                && ctx.grammar() == Grammar::Rust
                && deviation::active(Deviation::X1Rs)
                && let Some(type_name) = rust_impl_type_name(ctx, target)
                && type_name != name
            {
                // Item 40: `impl Shape for Circle` is `Circle`, `impl<T> Wrapper<T>` `Wrapper`.
                deviation::fired(Deviation::X1Rs);
                name = type_name;
            }
            let signature = if target.kind() == "enumerator" {
                normalize_whitespace(ctx.text(target))
            } else if fixed_kind.is_some() && target.kind() == "macro_definition" {
                format!("macro_rules! {name}")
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

            if let Some(body) = member_container(target, kind, ctx.grammar() == Grammar::Kotlin)
                && name != "<anonymous>"
            {
                symbols.extend(extract_symbols(
                    ctx,
                    body,
                    Some(&name),
                    exported,
                    Some(kind),
                ));
            } else if let Some(body) = java_interface_body(ctx, target, kind)
                && name != "<anonymous>"
            {
                let members = extract_symbols(ctx, body, Some(&name), exported, Some(kind));
                if !members.is_empty() {
                    deviation::fired(Deviation::X1Java);
                }
                symbols.extend(members);
            }
            continue;
        }

        if target.kind() == "enum_body_declarations"
            && ctx.grammar() == Grammar::Java
            && deviation::active(Deviation::X1Java)
        {
            // Item 38: the members after an enum's constants.
            let members = extract_symbols(ctx, target, parent_name, exported, container_kind);
            if !members.is_empty() {
                deviation::fired(Deviation::X1Java);
            }
            symbols.extend(members);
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
