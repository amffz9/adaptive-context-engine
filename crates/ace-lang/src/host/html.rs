//! Reads an HTML page: its `<script>` and `<style>` blocks, and the element symbols HTML has always
//! yielded.

use tree_sitter::Node;

use super::{HostLayout, Region, RegionSort, attribute, block_region, start_tag};
use crate::registry::{LanguageId, ctx_for, extract_tree, parse_text};
use crate::tree::{Ctx, children, find_child};

/// The layout of an HTML page, or `None` when the grammar yields no tree.
pub(super) fn read(text: &str) -> Option<HostLayout> {
    let ctx = ctx_for(LanguageId::Html, text);
    let tree = parse_text(LanguageId::Html, &ctx)?;
    let root = tree.root_node();
    let mut layout = HostLayout {
        records: extract_tree(&ctx, root),
        ..HostLayout::default()
    };
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let block = match ctx.kind(node) {
            "script_element" => start_tag(node)
                .and_then(|tag| script_language(&ctx, tag))
                .map(|language| (RegionSort::Script, language)),
            "style_element" => start_tag(node)
                .and_then(|tag| style_language(&ctx, tag))
                .map(|language| (RegionSort::Style, language)),
            "attribute" => {
                if let Some(region) = event_handler(&ctx, node) {
                    layout.regions.push(region);
                }
                None
            }
            _ => {
                stack.extend(children(node).into_iter().rev());
                None
            }
        };
        if let Some(region) =
            block.and_then(|(sort, language)| block_region(&ctx, node, sort, language))
        {
            layout.regions.push(region);
        }
    }
    layout.regions.sort_by_key(|region| region.start);
    Some(layout)
}

/// The code of an event-handler attribute (`onclick="go()"`), as a JavaScript expression.
fn event_handler(ctx: &Ctx, attribute: Node) -> Option<Region> {
    let name = ctx.text(find_child(attribute, &["attribute_name"])?);
    let is_handler = name.len() > 2
        && name
            .get(..2)
            .is_some_and(|on| on.eq_ignore_ascii_case("on"))
        && name[2..].chars().all(|c| c.is_ascii_alphabetic());
    if !is_handler {
        return None;
    }
    let quoted = find_child(attribute, &["quoted_attribute_value"])?;
    let value = find_child(quoted, &["attribute_value"])?;
    if ctx.text(value).trim().is_empty() {
        return None;
    }
    Some(Region {
        sort: RegionSort::Fragment,
        language: LanguageId::JavaScript,
        start: value.start_byte() / 2,
        end: value.end_byte() / 2,
    })
}

/// Classic and module scripts are JavaScript; data blocks (JSON-LD, import maps, templates) are not
/// code.
fn script_language(ctx: &Ctx, tag: Node) -> Option<LanguageId> {
    match attribute(ctx, tag, "type")
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "module" | "text/javascript" | "application/javascript") => {
            Some(LanguageId::JavaScript)
        }
        Some(_) => None,
    }
}

fn style_language(ctx: &Ctx, tag: Node) -> Option<LanguageId> {
    match attribute(ctx, tag, "type")
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "text/css") => Some(LanguageId::Css),
        Some(_) => None,
    }
}
