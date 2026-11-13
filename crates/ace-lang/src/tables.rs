//! The oracle's shared node-kind tables (`parser.ts`), kept verbatim. Packet P3 (unit B).
//!
//! The oracle shares one set of tables across every grammar; a kind that a grammar does not
//! define simply never matches, so the tables are kept whole rather than split per language.

use ace_core::SymbolKind;
use ace_core::deviation::Deviation;

use crate::tree::Grammar;

/// `symbolKindMap` (`parser.ts:78`).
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
        "class_body_declaration" => Method,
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
        // Kotlin (`class_declaration` is reclassified in `extract_symbols`).
        "object_declaration" => Class,
        "companion_object" => Class,
        "secondary_constructor" => Method,
        "enum_entry" => Constant,
        _ => return None,
    })
}

/// Node kinds `symbol_kind_for` misses that registered deviations map to a symbol kind, per
/// grammar, with the deviation that gates them (`defect-fixes-design.md` items 38, 39, 40, 42,
/// 43). The caller checks `deviation::active` and fires.
pub(crate) fn fixed_symbol_kind_for(
    grammar: Grammar,
    node_type: &str,
) -> Option<(SymbolKind, Deviation)> {
    use SymbolKind::*;
    Some(match (grammar, node_type) {
        (Grammar::Java, "record_declaration") => (Class, Deviation::X1Java),
        (Grammar::Java, "annotation_type_declaration") => (Interface, Deviation::X1Java),
        (Grammar::Java, "annotation_type_element_declaration") => (Method, Deviation::X1Java),
        (Grammar::Java, "enum_constant") => (Constant, Deviation::X1Java),
        (Grammar::CSharp, "record_declaration") => (Class, Deviation::X1Cs),
        (Grammar::CSharp, "indexer_declaration") => (Method, Deviation::X1Cs),
        (Grammar::CSharp, "operator_declaration") => (Method, Deviation::X1Cs),
        (Grammar::CSharp, "destructor_declaration") => (Method, Deviation::X1Cs),
        (Grammar::Rust, "function_signature_item") => (Function, Deviation::X1Rs),
        (Grammar::Rust, "macro_definition") => (Macro, Deviation::X1Rs),
        (Grammar::Php, "enum_case") => (Constant, Deviation::X1Php),
        (Grammar::Python, "type_alias_statement") => (Type, Deviation::X1Py),
        _ => return None,
    })
}

/// Java member bodies the oracle's `getMemberContainer` and recursion miss (item 38, `X1-java`):
/// an interface's or annotation type's body is a member container, and an enum body's
/// declarations section is recursed into.
pub(crate) const JAVA_MEMBER_BODY_TYPES: &[&str] = &[
    "interface_body",
    "enum_body",
    "enum_body_declarations",
    "annotation_type_body",
];

/// `bodyFieldNames`.
pub(crate) const BODY_FIELD_NAMES: &[&str] = &[
    "body",
    "block",
    "consequence",
    "declaration_list",
    "compound_statement",
];

/// `wrapperTypes`.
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
];

/// `recursiveContainerTypes`.
pub(crate) const RECURSIVE_CONTAINER_TYPES: &[&str] = &[
    "block",
    "media_statement",
    "supports_statement",
    "keyframes_statement",
    "element",
];

/// `cDeclaratorWrapperTypes`.
pub(crate) const C_DECLARATOR_WRAPPER_TYPES: &[&str] = &[
    "pointer_declarator",
    "reference_declarator",
    "array_declarator",
    "function_declarator",
    "parenthesized_declarator",
    "init_declarator",
];

/// `cDeclaratorLeafTypes`.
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

/// `cTypeSpecifierTypes`.
pub(crate) const C_TYPE_SPECIFIER_TYPES: &[&str] = &[
    "class_specifier",
    "struct_specifier",
    "union_specifier",
    "enum_specifier",
];

/// `guardedBlockTypes`.
pub(crate) const GUARDED_BLOCK_TYPES: &[&str] = &["statement_block", "compound_statement", "block"];

/// `guardedDefinitionKinds`.
pub(crate) const GUARDED_DEFINITION_KINDS: &[SymbolKind] = &[
    SymbolKind::Function,
    SymbolKind::Method,
    SymbolKind::Class,
    SymbolKind::Interface,
    SymbolKind::Trait,
];

/// `referenceIdentifierTypes`.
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

/// `memberAccessFields`.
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

/// `referenceSkipParentTypes`.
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

/// `namedDeclarationTypes`.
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
];

/// `importNodeTypes`.
pub(crate) const IMPORT_NODE_TYPES: &[&str] = &[
    "import_statement",
    "import_from_statement",
    "import_declaration",
    "namespace_use_declaration",
];

/// `CALLABLE_SIGNATURE_MAX_CHARS` / `VALUE_SIGNATURE_MAX_CHARS` / `callableKinds`.
pub(crate) fn signature_cap(kind: SymbolKind) -> usize {
    match kind {
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Class | SymbolKind::Interface => {
            1000
        }
        _ => 200,
    }
}
