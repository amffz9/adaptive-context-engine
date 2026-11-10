//! The imports-and-references pass. Packet P3 (unit H). Oracle: `parser.ts:1477-1749`
//! (classification) and `1879-2161` (`extractImportsAndReferences`).
//!
//! The oracle's `visit` recurses; this is the same pre-order walk with an explicit stack, carrying
//! the same `(parent, inImport, inDeclarationName)` state. Upward checks use `Node::parent`, as the
//! oracle's `.parent` does.

use std::collections::{HashMap, HashSet};

use ace_core::{ImportInfo, ReferenceInfo, ReferenceKind, SymbolInfo};
use tree_sitter::Node;

use crate::cpp::{is_part_of_definition_name, is_qualified_call_name};
use crate::imports::{extract_js_reexport_bindings, strip_string_quotes, unique_binding_names, visit_imports};
use crate::tables::{
    IMPORT_NODE_TYPES, NAMED_DECLARATION_TYPES, REFERENCE_IDENTIFIER_TYPES,
    REFERENCE_SKIP_PARENT_TYPES, member_access_field,
};
use crate::tree::{Ctx, children, field, fields, find_child, find_descendants, named_children, start_line};

/// `findEnclosingSymbol`, cached per line: the smallest line span containing the line, ties to
/// the later symbol in array order.
struct Enclosing<'a> {
    symbols: &'a [SymbolInfo],
    cache: HashMap<u32, Option<usize>>,
}

impl<'a> Enclosing<'a> {
    fn name(&mut self, line: u32) -> Option<String> {
        let symbols = self.symbols;
        let index = *self.cache.entry(line).or_insert_with(|| {
            let mut best: Option<usize> = None;
            for (index, symbol) in symbols.iter().enumerate() {
                if line < symbol.line_start || line > symbol.line_end {
                    continue;
                }
                match best {
                    None => best = Some(index),
                    Some(current) => {
                        let best_span =
                            symbols[current].line_end as i64 - symbols[current].line_start as i64;
                        let span = symbol.line_end as i64 - symbol.line_start as i64;
                        if span <= best_span {
                            best = Some(index);
                        }
                    }
                }
            }
            best
        });
        index.map(|i| self.symbols[i].name.clone())
    }
}

/// `memberAccessRole`: true when `node` is the member side of a member access or scoped call.
fn is_member_access(ctx: &Ctx, node: Node, parent: Option<Node>) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    if node.kind() == "name" {
        return matches!(
            parent.kind(),
            "member_call_expression" | "member_access_expression" | "scoped_call_expression"
        ) && field(parent, "name").map(|n| n.id()) == Some(node.id());
    }
    if !REFERENCE_IDENTIFIER_TYPES.contains(&node.kind()) {
        return false;
    }
    if ctx.text(node) == "prototype" {
        return false;
    }
    if let Some(field_name) = member_access_field(parent.kind())
        && field(parent, field_name).map(|n| n.id()) == Some(node.id())
    {
        return true;
    }
    is_qualified_call_name(node) && !is_part_of_definition_name(node)
}

/// `childIsDeclarationName`.
fn child_is_declaration_name(parent: Node, child: Node, inherited: bool) -> bool {
    if inherited {
        return true;
    }
    if matches!(parent.kind(), "package_clause" | "package_declaration") {
        return true;
    }
    if matches!(parent.kind(), "class_name" | "id_name" | "tag_name") {
        return child.kind() == "identifier";
    }
    if parent.kind() == "type_parameter" {
        let name = field(parent, "name").or_else(|| named_children(parent).into_iter().next());
        return name.map(|n| n.id()) == Some(child.id());
    }
    if parent.kind() == "let_declaration" {
        return field(parent, "pattern").map(|n| n.id()) == Some(child.id());
    }
    if !NAMED_DECLARATION_TYPES.contains(&parent.kind()) {
        return false;
    }
    fields(parent, "name")
        .into_iter()
        .chain(fields(parent, "pattern"))
        .any(|name| name.id() == child.id())
}

/// `shouldSkipUsageNode`.
fn should_skip_usage_node(
    ctx: &Ctx,
    node: Node,
    parent: Option<Node>,
    in_import: bool,
    in_declaration_name: bool,
) -> bool {
    if !REFERENCE_IDENTIFIER_TYPES.contains(&node.kind()) {
        return true;
    }
    if ctx.text(node) == "prototype" {
        return true;
    }
    let Some(parent) = parent else {
        return false;
    };
    if REFERENCE_SKIP_PARENT_TYPES.contains(&parent.kind()) {
        return true;
    }
    if is_part_of_definition_name(node) {
        return true;
    }
    in_import || in_declaration_name
}

/// `extractImportsAndReferences`.
pub(crate) fn extract_imports_and_references(
    ctx: &Ctx,
    root: Node,
    symbols: &[SymbolInfo],
) -> (Vec<ImportInfo>, Vec<ReferenceInfo>) {
    let mut imports: Vec<ImportInfo> = Vec::new();
    let mut references: Vec<ReferenceInfo> = Vec::new();
    let mut enclosing = Enclosing {
        symbols,
        cache: HashMap::new(),
    };

    // (node, parent, inImport, inDeclarationName)
    let mut stack: Vec<(Node, Option<Node>, bool, bool)> = vec![(root, None, false, false)];
    while let Some((current, parent, in_import, in_declaration_name)) = stack.pop() {
        let current_type = current.kind();
        let source_reexport = current_type == "export_statement"
            && (field(current, "source").is_some() || find_child(current, &["string"]).is_some());
        let child_in_import =
            in_import || IMPORT_NODE_TYPES.contains(&current_type) || source_reexport;

        visit_imports(ctx, current, &mut imports, &mut references);

        if matches!(current_type, "export_statement" | "export_declaration") {
            let source_node =
                field(current, "source").or_else(|| find_child(current, &["string"]));
            let source = source_node.map(|n| strip_string_quotes(ctx.text(n)).to_owned());
            let bindings = extract_js_reexport_bindings(ctx, current);
            let mut export_names: Vec<String> = if bindings.is_empty() {
                find_descendants(current, &["identifier", "property_identifier"])
                    .into_iter()
                    .map(|n| ctx.text(n).to_owned())
                    .filter(|name| !name.is_empty())
                    .collect()
            } else {
                unique_binding_names(&bindings)
            };
            if export_names.is_empty() {
                export_names.push("*".to_owned());
            }
            let line = start_line(current);
            let column = ctx.column(current);
            for name in export_names {
                references.push(ReferenceInfo {
                    kind: ReferenceKind::Export,
                    name,
                    line,
                    column,
                    source: source.clone(),
                    context_symbol: None,
                });
            }
        }

        let php_call = parent.is_some_and(|p| {
            p.kind() == "function_call_expression"
                && field(p, "function").map(|n| n.id()) == Some(current.id())
        }) && matches!(current_type, "name" | "qualified_name" | "relative_name");
        let member = !child_in_import
            && !in_declaration_name
            && is_member_access(ctx, current, parent);
        if php_call
            || member
            || !should_skip_usage_node(ctx, current, parent, child_in_import, in_declaration_name)
        {
            let line = start_line(current);
            let column = ctx.column(current);
            references.push(ReferenceInfo {
                kind: if member {
                    ReferenceKind::Member
                } else {
                    ReferenceKind::Usage
                },
                name: ctx.text(current).to_owned(),
                line,
                column,
                source: None,
                context_symbol: enclosing.name(line),
            });
        }

        let kids = children(current);
        for child in kids.into_iter().rev() {
            let declaration_name = child_is_declaration_name(current, child, in_declaration_name);
            stack.push((child, Some(current), child_in_import, declaration_name));
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    references.retain(|reference| {
        let kind = match reference.kind {
            ReferenceKind::Import => "import",
            ReferenceKind::Export => "export",
            ReferenceKind::Usage => "usage",
            ReferenceKind::Member => "member",
        };
        let key = format!(
            "{}:{}:{}:{}:{}:{}",
            kind,
            reference.name,
            reference.line,
            reference.column,
            reference.source.as_deref().unwrap_or(""),
            reference.context_symbol.as_deref().unwrap_or("")
        );
        seen.insert(key)
    });
    (imports, references)
}
