//! Import records for Rust `use` and `extern crate`, C# `using`, Bash `source` / `.` and SCSS
//! `@use` / `@forward`. Each source is kept as written: a Bash path built from variables or a
//! command substitution is recorded as it stands, not resolved and not dropped.

use std::sync::LazyLock;

use ace_core::relevance::last_qualified_segment;
use ace_core::{ImportBinding, ImportBindingKind, ImportInfo, ReferenceInfo};
use regex::Regex;
use tree_sitter::Node;

use crate::doc_comments::js_regex;
use crate::imports::{binding_at, record_import, strip_string_quotes, unique_binding_names};
use crate::tree::{Ctx, children, field, fields, find_descendants, named_children, start_line};

/// One imported item: where it comes from, under which name, and where the names are written.
struct Item<'t> {
    source: String,
    imported: String,
    local: String,
    kind: ImportBindingKind,
    name_node: Node<'t>,
    local_node: Node<'t>,
}

impl<'t> Item<'t> {
    /// The item under its own name.
    fn named(source: String, imported: String, node: Node<'t>) -> Item<'t> {
        Item {
            source,
            local: imported.clone(),
            imported,
            kind: ImportBindingKind::Named,
            name_node: node,
            local_node: node,
        }
    }

    fn record(self, ctx: &Ctx, imports: &mut Vec<ImportInfo>, references: &mut Vec<ReferenceInfo>) {
        let bindings = vec![binding_at(
            ctx,
            self.name_node,
            self.imported,
            self.local,
            self.kind,
            false,
            self.local_node,
        )];
        record_import(
            imports,
            references,
            ImportInfo {
                source: self.source,
                names: unique_binding_names(&bindings),
                line: start_line(self.name_node),
                bindings: Some(bindings),
            },
        );
    }
}

/// A path's text without whitespace (`a :: b` is `a::b`).
fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

fn join_path(prefix: &str, path: &str) -> String {
    match (prefix.is_empty(), path.is_empty()) {
        (true, _) => path.to_owned(),
        (_, true) => prefix.to_owned(),
        _ => format!("{prefix}::{path}"),
    }
}

/// Rust `use` (one record per imported item: grouped lists are flattened, `self` in a list
/// imports the list's own path) and `extern crate`.
pub(crate) fn visit_rust_use(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    let mut items = Vec::new();
    match current.kind() {
        "use_declaration" => {
            if let Some(argument) = field(current, "argument") {
                collect_rust_use(ctx, argument, "", &mut items);
            }
        }
        "extern_crate_declaration" => {
            if let Some(name) = field(current, "name") {
                let mut item =
                    Item::named(ctx.text(name).to_owned(), ctx.text(name).to_owned(), name);
                if let Some(alias) = field(current, "alias") {
                    item.local = ctx.text(alias).to_owned();
                    item.local_node = alias;
                }
                items.push(item);
            }
        }
        _ => {}
    }
    for item in items {
        item.record(ctx, imports, references);
    }
}

/// The items one node of a `use` tree imports, under the path `prefix`.
fn collect_rust_use<'t>(ctx: &Ctx, node: Node<'t>, prefix: &str, items: &mut Vec<Item<'t>>) {
    match node.kind() {
        "use_list" => {
            for child in named_children(node) {
                collect_rust_use(ctx, child, prefix, items);
            }
        }
        "scoped_use_list" => {
            let path = field(node, "path").map_or(String::new(), |p| compact(ctx.text(p)));
            let prefix = join_path(prefix, &path);
            if let Some(list) = field(node, "list") {
                collect_rust_use(ctx, list, &prefix, items);
            }
        }
        "use_as_clause" => {
            let (Some(path), Some(alias)) = (field(node, "path"), field(node, "alias")) else {
                return;
            };
            if let Some(mut item) = rust_path_item(ctx, path, prefix) {
                item.local = ctx.text(alias).to_owned();
                item.local_node = alias;
                items.push(item);
            }
        }
        "use_wildcard" => {
            let star = children(node).into_iter().find(|c| c.kind() == "*");
            let text = compact(ctx.text(node));
            let path = text.strip_suffix('*').unwrap_or(&text);
            let path = path.strip_suffix("::").unwrap_or(path);
            items.push(Item {
                source: join_path(prefix, path),
                imported: "*".to_owned(),
                local: "*".to_owned(),
                kind: ImportBindingKind::Namespace,
                name_node: star.unwrap_or(node),
                local_node: star.unwrap_or(node),
            });
        }
        _ => items.extend(rust_path_item(ctx, node, prefix)),
    }
}

/// The item a plain path names (`a::b::C`, `C`, or `self` for the prefix itself).
fn rust_path_item<'t>(ctx: &Ctx, node: Node<'t>, prefix: &str) -> Option<Item<'t>> {
    let name_node = match node.kind() {
        "scoped_identifier" => field(node, "name")?,
        "identifier" | "self" | "super" | "crate" | "metavariable" => node,
        _ => return None,
    };
    let path = compact(ctx.text(node));
    if path == "self" && !prefix.is_empty() {
        let imported = last_qualified_segment(prefix).to_owned();
        return Some(Item::named(prefix.to_owned(), imported, node));
    }
    Some(Item::named(
        join_path(prefix, &path),
        ctx.text(name_node).to_owned(),
        name_node,
    ))
}

/// C# `using` (with `global` and `static`): a namespace or type whose members come into scope,
/// or `using Alias = Target;`.
pub(crate) fn visit_csharp_using(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    let alias = field(current, "name");
    let Some(target) = named_children(current)
        .into_iter()
        .rfind(|child| Some(child.id()) != alias.map(|a| a.id()))
    else {
        return;
    };
    let source = compact(ctx.text(target));
    let item = match alias {
        Some(alias) => {
            let leaf = csharp_name_leaf(target);
            Item {
                source,
                imported: ctx.text(leaf).to_owned(),
                local: ctx.text(alias).to_owned(),
                kind: ImportBindingKind::Named,
                name_node: leaf,
                local_node: alias,
            }
        }
        None => Item {
            source,
            imported: "*".to_owned(),
            local: "*".to_owned(),
            kind: ImportBindingKind::Namespace,
            name_node: target,
            local_node: target,
        },
    };
    item.record(ctx, imports, references);
}

/// The last simple name of a C# name: `Repo` in `App.Data.Repo<int>`.
fn csharp_name_leaf(node: Node) -> Node {
    let mut current = node;
    loop {
        let next = match current.kind() {
            "qualified_name" | "alias_qualified_name" => field(current, "name"),
            "generic_name" => named_children(current)
                .into_iter()
                .find(|c| c.kind() == "identifier"),
            _ => None,
        };
        match next {
            Some(next) => current = next,
            None => return current,
        }
    }
}

/// Bash `source path` and `. path`: the path as written, quotes removed.
pub(crate) fn visit_bash_source(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    let Some(name) = field(current, "name") else {
        return;
    };
    if name.kind() != "command_name" || !matches!(ctx.text(name), "source" | ".") {
        return;
    }
    let Some(path) = fields(current, "argument").into_iter().next() else {
        return;
    };
    let source = match path.kind() {
        "string" | "raw_string" => strip_string_quotes(ctx.text(path)),
        _ => ctx.text(path),
    };
    record_import(
        imports,
        references,
        ImportInfo {
            source: source.to_owned(),
            names: vec!["*".to_owned()],
            line: start_line(current),
            bindings: None,
        },
    );
}

/// Whether a node is an SCSS `@use` or `@forward` rule: the rule's own node, or the error node
/// the grammar makes of one with a clause it does not know (`@use "x" with (...)`).
pub(crate) fn is_scss_module_rule(current: Node) -> bool {
    match current.kind() {
        "use_statement" | "forward_statement" => true,
        "ERROR" => current
            .child(0)
            .is_some_and(|first| matches!(first.kind(), "@use" | "@forward")),
        _ => false,
    }
}

/// SCSS `@use url [as name|*] [with (...)]` and `@forward url [as prefix-*] [show|hide ...]`,
/// read from the rule's text since the grammar has no nodes for the clauses. A `@use` binds its
/// namespace (`as`, else the URL's last segment without `_` and extension); a `@forward` passes
/// on everything, or the `show` list.
pub(crate) fn visit_scss_module_rule(
    ctx: &Ctx,
    current: Node,
    imports: &mut Vec<ImportInfo>,
    references: &mut Vec<ReferenceInfo>,
) {
    static RULE: LazyLock<Regex> =
        LazyLock::new(|| js_regex(r#"^@(use|forward)\s+(?:"([^"]*)"|'([^']*)')\s*([^;]*)"#));
    static AS: LazyLock<Regex> = LazyLock::new(|| js_regex(r"(?:^|\s)as\s+(\*|[A-Za-z0-9_-]+\*?)"));
    static SHOW: LazyLock<Regex> = LazyLock::new(|| js_regex(r"(?:^|\s)show\s+(.+)$"));
    let Some(captures) = RULE.captures(ctx.text(current)) else {
        return;
    };
    let forward = &captures[1] == "forward";
    let url = captures
        .get(2)
        .or_else(|| captures.get(3))
        .map_or("", |m| m.as_str());
    let clauses = captures.get(4).map_or("", |m| m.as_str());
    let alias = AS.captures(clauses).map(|c| c[1].to_owned());
    let node = find_descendants(current, &["string_value"])
        .into_iter()
        .next()
        .unwrap_or(current);
    let mut bindings: Vec<ImportBinding> = Vec::new();
    let shown = forward
        .then(|| SHOW.captures(clauses))
        .flatten()
        .map(|c| c[1].to_owned());
    match shown {
        Some(list) => {
            for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                bindings.push(binding_at(
                    ctx,
                    node,
                    name.to_owned(),
                    name.to_owned(),
                    ImportBindingKind::Named,
                    false,
                    node,
                ));
            }
        }
        None => {
            let local = match (forward, alias) {
                (_, Some(alias)) => alias,
                (true, None) => "*".to_owned(),
                (false, None) => scss_namespace(url),
            };
            bindings.push(binding_at(
                ctx,
                node,
                "*".to_owned(),
                local,
                ImportBindingKind::Namespace,
                false,
                node,
            ));
        }
    }
    record_import(
        imports,
        references,
        ImportInfo {
            source: url.to_owned(),
            names: unique_binding_names(&bindings),
            line: start_line(current),
            bindings: Some(bindings),
        },
    );
}

/// The namespace `@use` gives a URL: its last segment, without a leading `_` or an extension
/// (`sass:math` is `math`, `src/_corners.scss` is `corners`).
fn scss_namespace(url: &str) -> String {
    let last = url.rsplit(['/', ':']).next().unwrap_or(url);
    let last = last.strip_prefix('_').unwrap_or(last);
    let last = [".scss", ".sass", ".css"]
        .iter()
        .find_map(|ext| last.strip_suffix(ext))
        .unwrap_or(last);
    last.to_owned()
}
