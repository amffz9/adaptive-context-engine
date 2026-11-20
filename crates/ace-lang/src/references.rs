//! The imports-and-references pass.
//!
//! A pre-order walk with an explicit stack, carrying the parent, `in_import` and
//! `in_declaration_name` state. The parent and its type are carried down the stack (`Node::parent`
//! searches from the root in tree-sitter), node types are read from the grammar's kind table
//! (`tree.rs`), and the de-duplication key is a tuple, not a string; longer upward checks (C++
//! qualified names) still use `Node::parent`.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use ace_core::{ImportInfo, ReferenceInfo, ReferenceKind, SymbolInfo};
use tree_sitter::Node;

use crate::cpp::{is_part_of_definition_name, is_qualified_call_name};
use crate::imports::{
    extract_js_reexport_bindings, strip_string_quotes, unique_binding_names, visit_imports,
};
use crate::tables::{REFERENCE_SKIP_PARENT_TYPES, member_access_field};
use crate::tree::{
    Ctx, IS_IMPORT_NODE, IS_NAMED_DECLARATION, IS_REFERENCE_IDENTIFIER, field, fields, find_child,
    find_descendants, named_children, start_line,
};

/// The enclosing symbol of a line, cached per line: the smallest line span containing the line,
/// ties to the later symbol in array order.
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

/// True when `node` is the member side of a member access or scoped call.
/// `kind` is the node's type; `parent_kind` the type of `parent`.
fn is_member_access(
    ctx: &Ctx,
    node: Node,
    kind: &str,
    parent: Option<Node>,
    parent_kind: &str,
) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    if kind == "name" {
        return matches!(
            parent_kind,
            "member_call_expression" | "member_access_expression" | "scoped_call_expression"
        ) && field(parent, "name").map(|n| n.id()) == Some(node.id());
    }
    if ctx.kind_flags(node) & IS_REFERENCE_IDENTIFIER == 0 {
        return false;
    }
    if ctx.text(node) == "prototype" {
        return false;
    }
    if let Some(field_name) = member_access_field(parent_kind)
        && field(parent, field_name).map(|n| n.id()) == Some(node.id())
    {
        return true;
    }
    is_qualified_call_name(node, Some(parent), parent_kind)
        && !is_part_of_definition_name(node, Some(parent), parent_kind)
}

/// How the children of one node relate to declaration names, worked out once per parent (the
/// parent's type tests and field lookups are not repeated for every child).
enum ChildNames {
    /// No child is a declaration name.
    None,
    /// Every child is (`package_clause`, `package_declaration`).
    All,
    /// Children of type `identifier` are (`class_name`, `id_name`, `tag_name`).
    Identifiers,
    /// The children with these node ids are.
    Ids(Vec<usize>),
}

impl ChildNames {
    fn of(ctx: &Ctx, parent: Node, kind: &str) -> ChildNames {
        match kind {
            "package_clause" | "package_declaration" => return ChildNames::All,
            "class_name" | "id_name" | "tag_name" => return ChildNames::Identifiers,
            "type_parameter" => {
                let name =
                    field(parent, "name").or_else(|| named_children(parent).into_iter().next());
                return ChildNames::Ids(name.map(|n| n.id()).into_iter().collect());
            }
            "let_declaration" => {
                return ChildNames::Ids(
                    field(parent, "pattern")
                        .map(|n| n.id())
                        .into_iter()
                        .collect(),
                );
            }
            _ => {}
        }
        if ctx.kind_flags(parent) & IS_NAMED_DECLARATION == 0 {
            return ChildNames::None;
        }
        ChildNames::Ids(
            fields(parent, "name")
                .into_iter()
                .chain(fields(parent, "pattern"))
                .map(|n| n.id())
                .collect(),
        )
    }

    /// Whether one child is a declaration name (the inherited case is the caller's).
    fn contains(&self, ctx: &Ctx, child: Node) -> bool {
        match self {
            ChildNames::None => false,
            ChildNames::All => true,
            ChildNames::Identifiers => ctx.kind(child) == "identifier",
            ChildNames::Ids(ids) => ids.contains(&child.id()),
        }
    }
}

/// True when `node` is not recorded as a usage: not a reference identifier, `prototype`, a child
/// of a skip-listed parent type, part of a definition name, or inside an import or a declaration
/// name.
fn should_skip_usage_node(
    ctx: &Ctx,
    node: Node,
    parent: Option<Node>,
    parent_kind: &str,
    in_import: bool,
    in_declaration_name: bool,
) -> bool {
    if ctx.kind_flags(node) & IS_REFERENCE_IDENTIFIER == 0 {
        return true;
    }
    if ctx.text(node) == "prototype" {
        return true;
    }
    let Some(parent) = parent else {
        return false;
    };
    if REFERENCE_SKIP_PARENT_TYPES.contains(&parent_kind) {
        return true;
    }
    if is_part_of_definition_name(node, Some(parent), parent_kind) {
        return true;
    }
    in_import || in_declaration_name
}

/// A PHP class name used in `extends`, `implements`, a type hint, or as the class of `X::f()`,
/// `X::$p` or `X::C` (a `name`, or the last segment of a qualified or relative name). `self`,
/// `static` and `parent` name no class.
fn is_php_class_name(ctx: &Ctx, node: Node, kind: &str, parent: Node, parent_kind: &str) -> bool {
    if kind != "name" || node.is_missing() {
        return false;
    }
    if ["self", "static", "parent"]
        .iter()
        .any(|keyword| ctx.text(node).eq_ignore_ascii_case(keyword))
    {
        return false;
    }
    let is_class_position = |subject: Node, holder: Node, holder_kind: &str| match holder_kind {
        "base_clause" | "class_interface_clause" | "named_type" => true,
        "scoped_call_expression" | "scoped_property_access_expression" => {
            field(holder, "scope").map(|n| n.id()) == Some(subject.id())
        }
        "class_constant_access_expression" => {
            holder.named_child(0).map(|n| n.id()) == Some(subject.id())
        }
        _ => false,
    };
    match parent_kind {
        "qualified_name" | "relative_name" => parent
            .parent()
            .is_some_and(|holder| is_class_position(parent, holder, ctx.kind(holder))),
        _ => is_class_position(node, parent, parent_kind),
    }
}

/// A usage or member name with no letter, digit, `_` or `$` (SCSS's `-`).
fn has_no_name_character(name: &str) -> bool {
    !name
        .chars()
        .any(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// Python module- and class-level assignment targets that produced a symbol, as `(line, name)`;
/// built on first use.
struct AssignedSymbols<'a> {
    symbols: &'a [SymbolInfo],
    set: Option<HashSet<(u32, &'a str)>>,
}

impl AssignedSymbols<'_> {
    fn contains(&mut self, line: u32, name: &str) -> bool {
        let symbols = self.symbols;
        self.set
            .get_or_insert_with(|| {
                symbols
                    .iter()
                    .map(|s| (s.line_start, s.name.as_str()))
                    .collect()
            })
            .contains(&(line, name))
    }
}

/// True when `node` (an identifier) names a declaration, not a use: a parameter name in any grammar
/// (function, method, lambda, closure, `catch`, and JavaScript destructuring parameters), a Python
/// keyword argument's name, a Python assignment target at module or class level that produced a
/// symbol, a Go `var`/`const` spec name, or Java's `var` type.
fn is_declaration_name(
    ctx: &Ctx,
    node: Node,
    kind: &str,
    parent: Node,
    parent_kind: &str,
    assigned: &mut AssignedSymbols,
) -> bool {
    let is_field = |holder: Node, name: &str, subject: Node| {
        field(holder, name).map(|n| n.id()) == Some(subject.id())
    };
    match parent_kind {
        // Python.
        "parameters" | "lambda_parameters" | "typed_parameter" => kind == "identifier",
        "default_parameter" | "typed_default_parameter" | "keyword_argument" => {
            is_field(parent, "name", node)
        }
        "list_splat_pattern" | "dictionary_splat_pattern" => parent.parent().is_some_and(|g| {
            matches!(
                ctx.kind(g),
                "parameters" | "lambda_parameters" | "typed_parameter"
            )
        }),
        "assignment" => {
            is_field(parent, "left", node) && assigned.contains(start_line(node), ctx.text(node))
        }
        "pattern_list" | "tuple_pattern" => {
            parent
                .parent()
                .is_some_and(|g| ctx.kind(g) == "assignment" && is_field(g, "left", parent))
                && assigned.contains(start_line(node), ctx.text(node))
        }
        // Go (`variadic_parameter_declaration` in C++ has no `name` field).
        "var_spec" | "const_spec" => fields(parent, "name").iter().any(|n| n.id() == node.id()),
        "variadic_parameter_declaration" => is_field(parent, "name", node),
        // JavaScript (TypeScript's parameter patterns are already declaration names).
        "formal_parameters" => kind == "identifier",
        "array_pattern" | "object_pattern" | "pair_pattern" | "assignment_pattern"
        | "rest_pattern" => kind == "identifier" && is_js_parameter_pattern(ctx, node, parent),
        "arrow_function" => is_field(parent, "parameter", node),
        // JavaScript `catch (e)`, PHP `catch (E $e)`, C# `catch (E e)`.
        "catch_clause" => is_field(parent, "parameter", node) || is_field(parent, "name", node),
        "catch_declaration" => is_field(parent, "name", node),
        // C++ (Go's `parameter_declaration` names a `name` field, already skipped).
        "parameter_declaration" | "optional_parameter_declaration" => {
            kind == "identifier" && is_field(parent, "declarator", node)
        }
        "variadic_declarator" => parent
            .parent()
            .is_some_and(|g| ctx.kind(g) == "variadic_parameter_declaration"),
        // Rust closures; C# `params T[] name` (the grammar puts its name on the list).
        "closure_parameters" => kind == "identifier",
        "parameter_list" => is_field(parent, "name", node),
        // PHP.
        "simple_parameter" | "variadic_parameter" | "property_promotion_parameter" => {
            is_field(parent, "name", node)
        }
        // Java (only Java's `lambda_expression` takes a bare identifier as its parameters) and C#
        // (`x => x`, an `implicit_parameter`).
        "local_variable_declaration"
        | "enhanced_for_statement"
        | "formal_parameter"
        | "resource" => {
            kind == "type_identifier" && ctx.text(node) == "var" && is_field(parent, "type", node)
        }
        "catch_formal_parameter" => is_field(parent, "name", node),
        "inferred_parameters" => kind == "identifier",
        "lambda_expression" => {
            matches!(kind, "identifier" | "implicit_parameter")
                && is_field(parent, "parameters", node)
        }
        _ => false,
    }
}

/// A JavaScript identifier bound by a destructuring pattern of a parameter list, an arrow
/// function's parameter or a `catch` parameter (not a default value or an object key).
fn is_js_parameter_pattern(ctx: &Ctx, node: Node, parent: Node) -> bool {
    let (mut child, mut holder) = (node, parent);
    loop {
        let holds = |name: &str| field(holder, name).map(|n| n.id()) == Some(child.id());
        match ctx.kind(holder) {
            "formal_parameters" => return true,
            "arrow_function" | "catch_clause" => return holds("parameter"),
            "array_pattern" | "object_pattern" | "rest_pattern" => {}
            "assignment_pattern" if holds("left") => {}
            "pair_pattern" if holds("value") => {}
            _ => return false,
        }
        let Some(next) = holder.parent() else {
            return false;
        };
        (child, holder) = (holder, next);
    }
}

/// One node waiting on the walk's stack, with the state carried down from its ancestors.
struct Frame<'tree> {
    node: Node<'tree>,
    parent: Option<Node<'tree>>,
    /// The parent's node type (`""` for the root).
    parent_kind: &'static str,
    /// Inside an import or re-export statement.
    in_import: bool,
    /// Part of a declaration's own name, so not a reference.
    in_declaration_name: bool,
}

/// Extracts the import records and references of a parsed file.
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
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
    let mut assigned = AssignedSymbols { symbols, set: None };

    let mut stack: Vec<Frame<'_>> = vec![Frame {
        node: root,
        parent: None,
        parent_kind: "",
        in_import: false,
        in_declaration_name: false,
    }];
    // One cursor and one child buffer for the whole walk.
    let mut cursor = root.walk();
    let mut kids: Vec<Node> = Vec::new();
    while let Some(Frame {
        node: current,
        parent,
        parent_kind,
        in_import,
        in_declaration_name,
    }) = stack.pop()
    {
        let current_type = ctx.kind(current);
        let source_reexport = current_type == "export_statement"
            && (field(current, "source").is_some() || find_child(current, &["string"]).is_some());
        let child_in_import =
            in_import || ctx.kind_flags(current) & IS_IMPORT_NODE != 0 || source_reexport;

        visit_imports(ctx, current, &mut imports, &mut references);

        if matches!(current_type, "export_statement" | "export_declaration") {
            let source_node = field(current, "source").or_else(|| find_child(current, &["string"]));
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
            parent_kind == "function_call_expression"
                && field(p, "function").map(|n| n.id()) == Some(current.id())
        }) && matches!(current_type, "name" | "qualified_name" | "relative_name");
        let member = !child_in_import
            && !in_declaration_name
            && is_member_access(ctx, current, current_type, parent, parent_kind);
        let mut record = php_call
            || member
            || !should_skip_usage_node(
                ctx,
                current,
                parent,
                parent_kind,
                child_in_import,
                in_declaration_name,
            );
        if !record
            && !child_in_import
            && !in_declaration_name
            && let Some(p) = parent
            && is_php_class_name(ctx, current, current_type, p, parent_kind)
        {
            record = true;
        }
        if record
            && !php_call
            && !member
            && let Some(p) = parent
            && is_declaration_name(ctx, current, current_type, p, parent_kind, &mut assigned)
        {
            record = false;
        }
        if record && has_no_name_character(ctx.text(current)) {
            record = false;
        }
        if record {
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

        kids.clear();
        kids.extend(current.children(&mut cursor));
        if kids.is_empty() {
            continue;
        }
        let names = if in_declaration_name {
            ChildNames::None
        } else {
            ChildNames::of(ctx, current, current_type)
        };
        for child in kids.iter().rev() {
            let declaration_name = in_declaration_name || names.contains(ctx, *child);
            stack.push(Frame {
                node: *child,
                parent: Some(current),
                parent_kind: current_type,
                in_import: child_in_import,
                in_declaration_name: declaration_name,
            });
        }
    }

    // The de-duplication key, `kind:name:line:column:source:contextSymbol`, compared as a
    // tuple (no per-reference string) with a cheap hash; the first occurrence of each key stays.
    let keep: Vec<bool> = {
        let mut seen: HashSet<DedupKey<'_>, BuildHasherDefault<FxHasher>> =
            HashSet::with_capacity_and_hasher(references.len(), BuildHasherDefault::default());
        references
            .iter()
            .map(|reference| {
                seen.insert((
                    reference.kind as u8,
                    reference.name.as_str(),
                    reference.line,
                    reference.column,
                    reference.source.as_deref().unwrap_or(""),
                    reference.context_symbol.as_deref().unwrap_or(""),
                ))
            })
            .collect()
    };
    let mut index = 0;
    references.retain(|_| {
        index += 1;
        keep[index - 1]
    });
    (imports, references)
}

/// `(kind, name, line, column, source, contextSymbol)`.
type DedupKey<'a> = (u8, &'a str, u32, u32, &'a str, &'a str);

/// A small multiplicative hasher (the one `rustc` uses) for the de-duplication set: the keys are
/// short and not attacker-chosen, and SipHash was a measurable share of extraction.
#[derive(Default)]
struct FxHasher(u64);

impl FxHasher {
    const SEED: u64 = 0x517c_c1b7_2722_0a95;

    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::SEED);
    }
}

impl Hasher for FxHasher {
    #[expect(
        clippy::expect_used,
        reason = "chunks_exact(8) yields only 8-byte slices"
    )]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().expect("8 bytes")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word) ^ ((rest.len() as u64) << 56));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}
