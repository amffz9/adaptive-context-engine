//! Import and re-export records: JavaScript/TypeScript imports and re-exports, Python
//! `import`/`from ... import`, Go and Java `import_declaration`, PHP `use`, and C/C++ `#include`;
//! the Rust, C#, Bash and SCSS forms are in `module_imports`.

use std::sync::LazyLock;

use ace_core::relevance::last_qualified_segment;
use ace_core::{ImportBinding, ImportBindingKind, ImportInfo, ReferenceInfo, ReferenceKind};
use regex::Regex;
use tree_sitter::Node;

use crate::doc_comments::js_regex;
use crate::module_imports::{
    is_scss_module_rule, visit_bash_source, visit_csharp_using, visit_rust_use,
    visit_scss_module_rule,
};

use crate::tree::{
    Ctx, Grammar, children, field, fields, find_child, find_descendants, named_children, start_line,
};

/// Strips one leading and one trailing quote, backquote included.
pub(crate) fn strip_string_quotes(text: &str) -> &str {
    let text = text.strip_prefix(['\'', '"', '`']).unwrap_or(text);
    text.strip_suffix(['\'', '"', '`']).unwrap_or(text)
}

/// Strips a leading `"` or `<` and a trailing `"` or `>`.
fn strip_include_delimiters(text: &str) -> &str {
    let text = text.strip_prefix(['"', '<']).unwrap_or(text);
    text.strip_suffix(['"', '>']).unwrap_or(text)
}

/// An import binding positioned at `node`, with the local name positioned at `local_node` when
/// that is a different node.
pub(crate) fn binding_at(
    ctx: &Ctx,
    node: Node,
    imported_name: String,
    local_name: String,
    kind: ImportBindingKind,
    type_only: bool,
    local_node: Node,
) -> ImportBinding {
    let distinct = local_node.id() != node.id();
    ImportBinding {
        imported_name,
        local_name,
        line: start_line(node),
        column: ctx.column(node),
        local_line: distinct.then(|| start_line(local_node)),
        local_column: distinct.then(|| ctx.column(local_node)),
        kind,
        type_only: type_only.then_some(true),
    }
}

/// Imported then local name for each binding, de-duplicated in insertion order.
pub(crate) fn unique_binding_names(bindings: &[ImportBinding]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for binding in bindings {
        for name in [&binding.imported_name, &binding.local_name] {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    names
}

/// The text of a specifier name; a string name loses its quotes.
fn binding_name(ctx: &Ctx, node: Node) -> String {
    if node.kind() == "string" {
        strip_string_quotes(ctx.text(node)).to_owned()
    } else {
        ctx.text(node).to_owned()
    }
}

/// `/^import\s+type\b/` or `/^export\s+type\b/` on a statement's text.
fn starts_with_type_keyword(text: &str, keyword: &str) -> bool {
    static IMPORT: LazyLock<Regex> =
        LazyLock::new(|| js_regex("^import{ws}+type([^A-Za-z0-9_]|$)"));
    static EXPORT: LazyLock<Regex> =
        LazyLock::new(|| js_regex("^export{ws}+type([^A-Za-z0-9_]|$)"));
    if keyword == "import" {
        IMPORT.is_match(text)
    } else {
        EXPORT.is_match(text)
    }
}

/// A specifier carries an anonymous `type` keyword (`import { type A }`).
fn has_type_keyword(node: Node) -> bool {
    children(node)
        .iter()
        .any(|child| !child.is_named() && child.kind() == "type")
}

/// The bindings of a JavaScript/TypeScript `import` statement; a bare import is one side-effect
/// binding.
fn extract_js_import_bindings(ctx: &Ctx, current: Node) -> Vec<ImportBinding> {
    let Some(clause) = find_child(current, &["import_clause"]) else {
        return vec![binding_at(
            ctx,
            current,
            "*".into(),
            "*".into(),
            ImportBindingKind::SideEffect,
            false,
            current,
        )];
    };
    let declaration_type_only = starts_with_type_keyword(ctx.text(current), "import");
    let mut bindings = Vec::new();
    for child in children(clause) {
        match child.kind() {
            "identifier" => bindings.push(binding_at(
                ctx,
                child,
                "default".into(),
                ctx.text(child).to_owned(),
                ImportBindingKind::Default,
                declaration_type_only,
                child,
            )),
            "namespace_import" => {
                if let Some(local) = find_child(child, &["identifier"]) {
                    bindings.push(binding_at(
                        ctx,
                        local,
                        "*".into(),
                        ctx.text(local).to_owned(),
                        ImportBindingKind::Namespace,
                        declaration_type_only,
                        local,
                    ));
                }
            }
            "named_imports" => {
                for specifier in children(child) {
                    if specifier.kind() != "import_specifier" {
                        continue;
                    }
                    let Some(imported) = field(specifier, "name") else {
                        continue;
                    };
                    let local = field(specifier, "alias").unwrap_or(imported);
                    let type_only = declaration_type_only || has_type_keyword(specifier);
                    bindings.push(binding_at(
                        ctx,
                        imported,
                        binding_name(ctx, imported),
                        binding_name(ctx, local),
                        ImportBindingKind::Named,
                        type_only,
                        local,
                    ));
                }
            }
            _ => {}
        }
    }
    bindings
}

/// The bindings of a JavaScript/TypeScript `export { ... }` re-export.
pub(crate) fn extract_js_reexport_bindings(ctx: &Ctx, current: Node) -> Vec<ImportBinding> {
    let Some(clause) = find_child(current, &["export_clause"]) else {
        return Vec::new();
    };
    let declaration_type_only = starts_with_type_keyword(ctx.text(current), "export");
    let mut bindings = Vec::new();
    for specifier in children(clause) {
        if specifier.kind() != "export_specifier" {
            continue;
        }
        let Some(imported) = field(specifier, "name") else {
            continue;
        };
        let exported = field(specifier, "alias").unwrap_or(imported);
        let type_only = declaration_type_only || has_type_keyword(specifier);
        bindings.push(binding_at(
            ctx,
            imported,
            binding_name(ctx, imported),
            binding_name(ctx, exported),
            ImportBindingKind::Named,
            type_only,
            exported,
        ));
    }
    bindings
}

/// Adds import references: the imported name, then the local name when it differs, for each
/// binding, or one per name for an import without bindings.
fn add_import_references(references: &mut Vec<ReferenceInfo>, import: &ImportInfo) {
    let reference = |name: &str, line: u32, column: u32| ReferenceInfo {
        kind: ReferenceKind::Import,
        name: name.to_owned(),
        line,
        column,
        source: Some(import.source.clone()),
        context_symbol: None,
    };
    if let Some(bindings) = &import.bindings {
        for binding in bindings {
            let first = (binding.imported_name.as_str(), binding.line, binding.column);
            let second = (
                binding.local_name.as_str(),
                binding.local_line.unwrap_or(binding.line),
                binding.local_column.unwrap_or(binding.column),
            );
            references.push(reference(first.0, first.1, first.2));
            if second != first {
                references.push(reference(second.0, second.1, second.2));
            }
        }
        return;
    }
    for name in &import.names {
        references.push(reference(name, import.line, 1));
    }
}

/// Pushes an import record and its references.
pub(crate) fn record_import(
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
    import: ImportInfo,
) {
    add_import_references(references, &import);
    imports.push(import);
}

/// `namedChildren.find(child => child.type === kind)`.
fn find_named_child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    named_children(node)
        .into_iter()
        .find(|child| child.kind() == kind)
}

/// The `import_declaration` branch: Go import specs, else a Java `import a.b.C;`.
fn visit_import_declaration(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    let specs = find_descendants(current, &["import_spec"]);
    for spec in &specs {
        let Some(source_node) = children(*spec)
            .into_iter()
            .find(|child| child.kind().contains("string_literal"))
        else {
            continue;
        };
        let alias_node =
            field(*spec, "name").or_else(|| children(*spec).into_iter().find(|c| c.kind() == "."));
        let source = strip_string_quotes(ctx.text(source_node)).to_owned();
        let lookup_name = match alias_node {
            Some(alias) => ctx.text(alias).to_owned(),
            None => source.rsplit('/').next().unwrap_or(&source).to_owned(),
        };
        let location_node = alias_node
            .or_else(|| {
                named_children(source_node)
                    .into_iter()
                    .find(|child| child.kind().contains("string_literal_content"))
            })
            .unwrap_or(source_node);
        let bindings = vec![binding_at(
            ctx,
            location_node,
            lookup_name.clone(),
            lookup_name.clone(),
            ImportBindingKind::Other,
            false,
            location_node,
        )];
        record_import(
            imports,
            references,
            ImportInfo {
                source,
                names: vec![lookup_name],
                line: start_line(*spec),
                bindings: Some(bindings),
            },
        );
    }
    if !specs.is_empty() {
        return;
    }
    let Some(imported_node) = find_named_child(current, "scoped_identifier") else {
        return;
    };
    let wildcard = find_named_child(current, "asterisk");
    let name_node = wildcard
        .or_else(|| field(imported_node, "name"))
        .unwrap_or(imported_node);
    let imported_name = if wildcard.is_some() {
        "*".to_owned()
    } else {
        last_qualified_segment(ctx.text(imported_node)).to_owned()
    };
    let kind = if wildcard.is_some() {
        ImportBindingKind::Namespace
    } else {
        ImportBindingKind::Other
    };
    let bindings = vec![binding_at(
        ctx,
        name_node,
        imported_name.clone(),
        imported_name,
        kind,
        false,
        name_node,
    )];
    record_import(
        imports,
        references,
        ImportInfo {
            source: ctx.text(imported_node).to_owned(),
            names: unique_binding_names(&bindings),
            line: start_line(current),
            bindings: Some(bindings),
        },
    );
}

/// The `import` branch (Kotlin): `import java.util.List`, `import kotlin.collections.*`,
/// `import kotlin.math.PI as Pi`. The path is an `identifier` or `qualified_identifier` child, a
/// wildcard is a sibling `*` token, and an alias is the child right after an `as` token (found by
/// position, since it is a plain `identifier` like a one-segment path). The anonymous `import`
/// keyword token has this kind too and has no children, so it records nothing.
fn visit_kotlin_import(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    let kids = children(current);
    let alias_node = kids
        .iter()
        .position(|child| child.kind() == "as")
        .and_then(|index| kids.get(index + 1))
        .copied();
    let Some(path_node) = kids.iter().copied().find(|child| {
        matches!(child.kind(), "identifier" | "qualified_identifier")
            && Some(child.id()) != alias_node.map(|a| a.id())
    }) else {
        return;
    };
    let wildcard = kids.iter().copied().find(|child| child.kind() == "*");
    let imported_name = if wildcard.is_some() {
        "*".to_owned()
    } else {
        last_qualified_segment(ctx.text(path_node)).to_owned()
    };
    let local_name = alias_node
        .map(|a| ctx.text(a).to_owned())
        .unwrap_or_else(|| imported_name.clone());
    let kind = if wildcard.is_some() {
        ImportBindingKind::Namespace
    } else {
        ImportBindingKind::Other
    };
    let binding_node = wildcard.unwrap_or(path_node);
    let bindings = vec![binding_at(
        ctx,
        binding_node,
        imported_name,
        local_name.clone(),
        kind,
        false,
        alias_node.unwrap_or(binding_node),
    )];
    record_import(
        imports,
        references,
        ImportInfo {
            source: ctx.text(path_node).to_owned(),
            names: vec![local_name],
            line: start_line(current),
            bindings: Some(bindings),
        },
    );
}

/// The `namespace_use_declaration` branch (PHP `use`).
fn visit_namespace_use_declaration(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    let group_prefix = field(current, "body")
        .and_then(|_| find_named_child(current, "namespace_name"))
        .map(|n| ctx.text(n));
    for clause in find_descendants(current, &["namespace_use_clause"]) {
        let alias_node = field(clause, "alias");
        let Some(imported_node) = named_children(clause)
            .into_iter()
            .find(|child| Some(child.id()) != alias_node.map(|a| a.id()))
        else {
            continue;
        };
        // A trailing comma in a group use (`use A\{B, C,};`) leaves a clause whose name is
        // MISSING; it is no import.
        if imported_node.is_missing() || ctx.text(imported_node).is_empty() {
            continue;
        }
        let imported_leaf = if imported_node.kind() == "name" {
            imported_node
        } else {
            find_descendants(imported_node, &["name"])
                .pop()
                .unwrap_or(imported_node)
        };
        let imported_name = last_qualified_segment(ctx.text(imported_node)).to_owned();
        let local_name = alias_node
            .map(|a| ctx.text(a).to_owned())
            .unwrap_or_else(|| imported_name.clone());
        let source = match group_prefix {
            Some(prefix) => format!("{prefix}\\{}", ctx.text(imported_node)),
            None => ctx.text(imported_node).to_owned(),
        };
        let bindings = vec![binding_at(
            ctx,
            imported_leaf,
            imported_name,
            local_name,
            ImportBindingKind::Named,
            false,
            alias_node.unwrap_or(imported_leaf),
        )];
        record_import(
            imports,
            references,
            ImportInfo {
                source,
                names: unique_binding_names(&bindings),
                line: start_line(clause),
                bindings: Some(bindings),
            },
        );
    }
}

/// The import and re-export branches of `visit` for one node.
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
pub(crate) fn visit_imports(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    match current.kind() {
        "import_statement" | "import_from_statement" => {
            let source_node = field(current, "source").or_else(|| field(current, "module_name"));
            let source = source_node
                .map(|n| strip_string_quotes(ctx.text(n)).to_owned())
                .unwrap_or_default();
            if current.kind() == "import_statement"
                && source_node.is_some_and(|n| n.kind() == "string")
            {
                let bindings = extract_js_import_bindings(ctx, current);
                record_import(
                    imports,
                    references,
                    ImportInfo {
                        source,
                        names: unique_binding_names(&bindings),
                        line: start_line(current),
                        bindings: Some(bindings),
                    },
                );
            } else if current.kind() == "import_statement" {
                // The Python `import a.b as c` branch. TypeScript's `import x = require("y")` also
                // lands here and has no `name` field, so it records nothing.
                for entry in fields(current, "name") {
                    let imported_node = field(entry, "name").unwrap_or(entry);
                    let local_node = field(entry, "alias");
                    let imported_name = ctx.text(imported_node).to_owned();
                    let local_name = match local_node {
                        Some(n) => ctx.text(n).to_owned(),
                        None => imported_name.split('.').next().unwrap_or("").to_owned(),
                    };
                    let bindings = vec![binding_at(
                        ctx,
                        imported_node,
                        imported_name.clone(),
                        local_name,
                        ImportBindingKind::Other,
                        false,
                        local_node.unwrap_or(imported_node),
                    )];
                    record_import(
                        imports,
                        references,
                        ImportInfo {
                            source: imported_name,
                            names: unique_binding_names(&bindings),
                            line: start_line(entry),
                            bindings: Some(bindings),
                        },
                    );
                }
            } else {
                // `import_from_statement` (Python).
                let wildcard = find_named_child(current, "wildcard_import");
                let entries = match wildcard {
                    Some(w) => vec![w],
                    None => fields(current, "name"),
                };
                let bindings: Vec<ImportBinding> = entries
                    .into_iter()
                    .map(|entry| {
                        if entry.kind() == "wildcard_import" {
                            return binding_at(
                                ctx,
                                entry,
                                "*".into(),
                                "*".into(),
                                ImportBindingKind::Namespace,
                                false,
                                entry,
                            );
                        }
                        let imported_node = field(entry, "name").unwrap_or(entry);
                        let local_node = field(entry, "alias").unwrap_or(imported_node);
                        binding_at(
                            ctx,
                            imported_node,
                            ctx.text(imported_node).to_owned(),
                            ctx.text(local_node).to_owned(),
                            ImportBindingKind::Other,
                            false,
                            local_node,
                        )
                    })
                    .collect();
                record_import(
                    imports,
                    references,
                    ImportInfo {
                        source,
                        names: unique_binding_names(&bindings),
                        line: start_line(current),
                        bindings: Some(bindings),
                    },
                );
            }
        }
        "import_declaration" => visit_import_declaration(ctx, current, imports, references),
        "import" => visit_kotlin_import(ctx, current, imports, references),
        "namespace_use_declaration" => {
            visit_namespace_use_declaration(ctx, current, imports, references)
        }
        "export_statement" => {
            let Some(source_node) = find_child(current, &["string"]) else {
                return;
            };
            let clause = find_child(current, &["export_clause"]);
            let mut bindings = extract_js_reexport_bindings(ctx, current);
            if clause.is_none() {
                let namespace_name = find_child(current, &["namespace_export"])
                    .and_then(|ns| find_child(ns, &["identifier"]));
                bindings.push(match namespace_name {
                    Some(name) => binding_at(
                        ctx,
                        name,
                        "*".into(),
                        ctx.text(name).to_owned(),
                        ImportBindingKind::Namespace,
                        false,
                        name,
                    ),
                    None => binding_at(
                        ctx,
                        current,
                        "*".into(),
                        "*".into(),
                        ImportBindingKind::Namespace,
                        false,
                        current,
                    ),
                });
            }
            let names = if bindings.is_empty() {
                vec!["*".to_owned()]
            } else {
                unique_binding_names(&bindings)
            };
            record_import(
                imports,
                references,
                ImportInfo {
                    source: strip_string_quotes(ctx.text(source_node)).to_owned(),
                    names,
                    line: start_line(current),
                    bindings: Some(bindings),
                },
            );
        }
        "use_declaration" | "extern_crate_declaration" if ctx.grammar() == Grammar::Rust => {
            visit_rust_use(ctx, current, imports, references)
        }
        "using_directive" if ctx.grammar() == Grammar::CSharp => {
            visit_csharp_using(ctx, current, imports, references)
        }
        "command" => visit_bash_source(ctx, current, imports, references),
        _ if ctx.grammar() == Grammar::Scss && is_scss_module_rule(current) => {
            visit_scss_module_rule(ctx, current, imports, references)
        }
        "preproc_include" => {
            if let Some(path) = field(current, "path") {
                record_import(
                    imports,
                    references,
                    ImportInfo {
                        source: strip_include_delimiters(ctx.text(path)).to_owned(),
                        names: vec!["*".to_owned()],
                        line: start_line(current),
                        bindings: None,
                    },
                );
            }
        }
        _ => {}
    }
}
