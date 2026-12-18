//! The node-kind tables, shared across every grammar; a kind that a grammar does not define
//! simply never matches, so the tables are kept whole rather than split per language.

use ace_core::SymbolKind;

use crate::tree::Grammar;

/// The symbol kind a node type declares in the shared table, if any.
pub(crate) fn symbol_kind_for(node_type: &str) -> Option<SymbolKind> {
    use SymbolKind::*;
    Some(match node_type {
        "function_declaration" => Function,
        "generator_function_declaration" => Function,
        "class_declaration" => Class,
        "abstract_class_declaration" => Class,
        "method_definition" => Method,
        "interface_declaration" => Interface,
        "type_alias_declaration" => Type,
        "enum_declaration" => Enum,
        "mixin_statement" => Function,
        "function_statement" => Function,
        "function_definition" => Function,
        "class_definition" => Class,
        "internal_module" => Namespace,
        "function_item" => Function,
        "struct_item" => Struct,
        "impl_item" => Impl,
        "trait_item" => Trait,
        "trait_declaration" => Trait,
        "enum_item" => Enum,
        "mod_item" => Namespace,
        "method_declaration" => Method,
        "type_declaration" => Type,
        "class_specifier" => Class,
        "struct_specifier" => Struct,
        "union_specifier" => Struct,
        "enum_specifier" => Enum,
        "namespace_definition" => Namespace,
        "alias_declaration" => Type,
        "type_definition" => Type,
        "preproc_def" => Macro,
        "preproc_function_def" => Macro,
        "enumerator" => Constant,
        "constructor_declaration" => Method,
        "struct_declaration" => Struct,
        "namespace_declaration" => Namespace,
        "file_scoped_namespace_declaration" => Namespace,
        // Java (shared with C#'s `record_declaration`).
        "record_declaration" => Class,
        "annotation_type_declaration" => Interface,
        "compact_constructor_declaration" => Method,
        "enum_constant" => Constant,
        // Kotlin (`class_declaration` is reclassified in `extract_symbols`).
        "object_declaration" => Class,
        "companion_object" => Class,
        "secondary_constructor" => Method,
        "enum_entry" => Constant,
        // TypeScript members and overloads without a body (interfaces, abstract classes, `.d.ts`).
        "method_signature" => Method,
        "abstract_method_signature" => Method,
        "function_signature" => Function,
        "property_signature" => Property,
        _ => return None,
    })
}

/// Node kinds that are a symbol in one grammar only, which the shared `symbol_kind_for` table
/// cannot hold.
pub(crate) fn fixed_symbol_kind_for(grammar: Grammar, node_type: &str) -> Option<SymbolKind> {
    use SymbolKind::*;
    Some(match (grammar, node_type) {
        (Grammar::Java, "annotation_type_element_declaration") => Method,
        (Grammar::CSharp, "indexer_declaration") => Method,
        (Grammar::CSharp, "operator_declaration") => Method,
        (Grammar::CSharp, "destructor_declaration") => Method,
        (Grammar::Rust, "function_signature_item") => Function,
        (Grammar::Rust, "macro_definition") => Macro,
        (Grammar::Php, "enum_case") => Constant,
        (Grammar::Python, "type_alias_statement") => Type,
        _ => return None,
    })
}

/// Field names that hold a declaration's body.
pub(crate) const BODY_FIELD_NAMES: &[&str] = &[
    "body",
    "block",
    "consequence",
    "declaration_list",
    "compound_statement",
];

/// Statement types that wrap a declaration (exports, decorators).
pub(crate) const WRAPPER_TYPES: &[&str] = &[
    "export_statement",
    "export_declaration",
    "decorated_definition",
    "program",
    "source_file",
    "ambient_declaration",
    "preproc_ifdef",
    "preproc_ifndef",
    "preproc_if",
    "preproc_else",
    "preproc_elif",
    "linkage_specification",
    "enum_body_declarations",
];

/// Container node types whose children are searched for symbols too.
pub(crate) const RECURSIVE_CONTAINER_TYPES: &[&str] = &[
    "block",
    "media_statement",
    "supports_statement",
    "keyframes_statement",
    "element",
];

/// C/C++ declarator types that wrap another declarator.
pub(crate) const C_DECLARATOR_WRAPPER_TYPES: &[&str] = &[
    "pointer_declarator",
    "reference_declarator",
    "array_declarator",
    "function_declarator",
    "parenthesized_declarator",
    "init_declarator",
];

/// C/C++ declarator types that name the declared entity.
pub(crate) const C_DECLARATOR_LEAF_TYPES: &[&str] = &[
    "identifier",
    "field_identifier",
    "type_identifier",
    "qualified_identifier",
    "operator_name",
    "destructor_name",
    "template_function",
    "template_method",
];

/// C/C++ type specifiers (`class`, `struct`, `union`, `enum`).
pub(crate) const C_TYPE_SPECIFIER_TYPES: &[&str] = &[
    "class_specifier",
    "struct_specifier",
    "union_specifier",
    "enum_specifier",
];

/// Block node types that hold the branches of a guarded `if`.
pub(crate) const GUARDED_BLOCK_TYPES: &[&str] = &["statement_block", "compound_statement", "block"];

/// Symbol kinds taken from guarded blocks.
pub(crate) const GUARDED_DEFINITION_KINDS: &[SymbolKind] = &[
    SymbolKind::Function,
    SymbolKind::Method,
    SymbolKind::Class,
    SymbolKind::Interface,
    SymbolKind::Trait,
];

/// Node types that are identifiers a reference can name.
pub(crate) const REFERENCE_IDENTIFIER_TYPES: &[&str] = &[
    "identifier",
    "property_identifier",
    "field_identifier",
    "type_identifier",
    "variable_name",
    "package_identifier",
    "namespace_identifier",
    "function_name",
];

/// The field that holds the member name for a member-access parent type, if it is one.
pub(crate) fn member_access_field(parent_type: &str) -> Option<&'static str> {
    Some(match parent_type {
        "member_expression" => "property",
        "field_expression" => "field",
        "attribute" => "attribute",
        "member_access_expression" => "name",
        "selector_expression" => "field",
        "member_call_expression" => "name",
        "scoped_call_expression" => "name",
        _ => return None,
    })
}

/// Parent types whose children are never references.
pub(crate) const REFERENCE_SKIP_PARENT_TYPES: &[&str] = &[
    "import_specifier",
    "import_clause",
    "named_imports",
    "namespace_use_clause",
    "export_specifier",
    "shorthand_property_identifier_pattern",
    "shorthand_property_identifier",
    "property_identifier",
    "declaration",
    "function_declarator",
    "pointer_declarator",
    "reference_declarator",
    "array_declarator",
    "init_declarator",
    "class_specifier",
    "struct_specifier",
    "union_specifier",
    "enum_specifier",
    "namespace_definition",
    "alias_declaration",
    "type_definition",
    "enumerator",
    "preproc_def",
    "preproc_function_def",
    "type_parameter_declaration",
    "template_parameter_list",
    "destructor_name",
    "operator_name",
];

/// Declaration types whose `name` children are declaration names, not usages.
pub(crate) const NAMED_DECLARATION_TYPES: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "function_definition",
    "class_declaration",
    "class_definition",
    "record_declaration",
    "method_definition",
    "method_declaration",
    "interface_declaration",
    "type_alias_declaration",
    "enum_declaration",
    "type_declaration",
    "type_spec",
    "variable_declarator",
    "const_declaration",
    "var_declaration",
    "property_declaration",
    "field_definition",
    "public_field_definition",
    "field_declaration",
    "formal_parameter",
    "required_parameter",
    "optional_parameter",
    "parameter",
    "parameter_declaration",
    "optional_parameter_declaration",
    "mod_item",
    "struct_item",
    "enum_item",
    "union_item",
    "trait_item",
    "trait_declaration",
    "function_item",
    "type_item",
    "const_item",
    "static_item",
    "macro_definition",
    "associated_type",
    "function_signature_item",
    "enum_variant",
    "enum_constant",
    "enum_member_declaration",
    "namespace_declaration",
    "file_scoped_namespace_declaration",
    "mixin_statement",
    "function_statement",
    "abstract_class_declaration",
    "method_signature",
    "abstract_method_signature",
    "function_signature",
    "property_signature",
];

/// Node types that are imports.
pub(crate) const IMPORT_NODE_TYPES: &[&str] = &[
    "import_statement",
    "import_from_statement",
    "import_declaration",
    "namespace_use_declaration",
];

/// Node types that are imports in one grammar only (PHP's `use_declaration` is a trait use, not an
/// import).
pub(crate) fn is_grammar_import_node(grammar: Grammar, node_type: &str) -> bool {
    match grammar {
        Grammar::Rust => matches!(node_type, "use_declaration" | "extern_crate_declaration"),
        Grammar::CSharp => node_type == "using_directive",
        Grammar::Scss => matches!(node_type, "use_statement" | "forward_statement"),
        _ => false,
    }
}

/// The signature cap in UTF-16 units: 1000 for callables, classes and interfaces, else 200.
pub(crate) fn signature_cap(kind: SymbolKind) -> usize {
    match kind {
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Class | SymbolKind::Interface => {
            1000
        }
        _ => 200,
    }
}
