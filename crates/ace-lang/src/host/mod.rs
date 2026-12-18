//! Host formats: files whose own grammar finds the regions written in other languages (a Svelte
//! component's `<script>`, `<style>` and markup expressions; an HTML page's `<script>` and
//! `<style>`). Each region language is extracted from a projection of the host text that keeps
//! every position, and the results are merged with the host's own records.
//!
//! Adding a format means one more reader that returns a [`HostLayout`]; projecting and merging do
//! not depend on the format.

mod html;
mod merge;
mod project;
mod svelte;

use ace_core::text::looks_minified_text;
use ace_core::{SymbolInfo, SymbolKind, estimate_tokens};
use tree_sitter::Node;

use crate::registry::{Dialect, Extraction, LanguageId, extract_plain};
use crate::tree::{Ctx, children, find_child};

/// The host formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostFormat {
    Svelte,
    Html,
}

/// What a region holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegionSort {
    /// The contents of a `<script>` element.
    Script,
    /// The contents of a `<style>` element.
    Style,
    /// A piece of code in Svelte markup: an expression or a block-tag argument.
    Fragment,
}

/// A span of the host text written in another language, in UTF-16 code units (end exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    sort: RegionSort,
    language: LanguageId,
    start: usize,
    end: usize,
}

/// What a reader finds in a host file: its regions in text order, the records that come from the
/// host structure itself (imports stay empty), the host symbols that enclose markup code, which
/// give markup references their context, and spans inside regions that are not the region
/// language's syntax (Svelte's `$:` label), blanked before extraction.
#[derive(Debug, Default)]
struct HostLayout {
    regions: Vec<Region>,
    records: Extraction,
    scopes: Vec<SymbolInfo>,
    erased: Vec<(usize, usize)>,
}

/// The order region languages are extracted in, which is also the merge order at equal lines.
const REGION_LANGUAGES: [LanguageId; 4] = [
    LanguageId::JavaScript,
    LanguageId::TypeScript,
    LanguageId::Css,
    LanguageId::Scss,
];

/// Extracts a host file: its own records plus every region language's records, all at host
/// positions. A file the host grammar cannot read yields an empty extraction.
pub(crate) fn extract(format: HostFormat, text: &str) -> Extraction {
    let layout = match format {
        HostFormat::Svelte => svelte::read(text),
        HostFormat::Html => html::read(text),
    };
    let Some(layout) = layout else {
        return Extraction::default();
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut parts = Vec::new();
    for language in REGION_LANGUAGES {
        let regions: Vec<Region> = layout
            .regions
            .iter()
            .filter(|region| region.language == language)
            .copied()
            .collect();
        if regions.is_empty() {
            continue;
        }
        let projected = project::project(&units, &regions, &layout.erased, statement_end(language));
        parts.push(extract_plain(
            language,
            "",
            &projected,
            &[],
            Dialect::Default,
        ));
    }
    let mut merged = merge::merge(layout.records, parts, &layout.scopes);
    if format == HostFormat::Svelte {
        svelte::resolve_store_reads(&mut merged);
    }
    merged
}

/// A Svelte component's own symbol: `Button.svelte` defines the component `Button`, exported,
/// over the whole file.
pub(crate) fn add_component_symbol(extraction: &mut Extraction, relative_path: &str, text: &str) {
    let file_name = relative_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(relative_path);
    let name = file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, _)| stem);
    if name.is_empty() {
        return;
    }
    let signature = format!("<{name}>");
    extraction.symbols.insert(
        0,
        SymbolInfo {
            id: None,
            name: name.to_string(),
            kind: SymbolKind::Component,
            line_start: 1,
            line_end: text.lines().count().max(1) as u32,
            doc_comment: None,
            tokens: estimate_tokens(text),
            signature_tokens: estimate_tokens(&signature),
            signature,
            children: Vec::new(),
            exported: true,
            parent: None,
        },
    );
}

/// What separates statements in a region language, if anything must.
fn statement_end(language: LanguageId) -> Option<u16> {
    match language {
        LanguageId::JavaScript | LanguageId::TypeScript => Some(u16::from(b';')),
        _ => None,
    }
}

/// The value of attribute `name` on a start tag: `None` when absent, `Some("")` when it has no
/// value (`<script module>`).
fn attribute<'s>(ctx: &Ctx<'s>, start_tag: Node, name: &str) -> Option<&'s str> {
    children(start_tag)
        .into_iter()
        .filter(|child| ctx.kind(*child) == "attribute")
        .find_map(|attribute| {
            let attribute_name = find_child(attribute, &["attribute_name"])?;
            if !ctx.text(attribute_name).eq_ignore_ascii_case(name) {
                return None;
            }
            let value = find_child(attribute, &["quoted_attribute_value", "attribute_value"])
                .map(|value| find_child(value, &["attribute_value"]).unwrap_or(value))
                .map_or("", |value| ctx.text(value));
            Some(value)
        })
}

/// The region of a `<script>` or `<style>` element's contents in `language`, unless it is empty or
/// looks minified or generated.
fn block_region(
    ctx: &Ctx,
    element: Node,
    sort: RegionSort,
    language: LanguageId,
) -> Option<Region> {
    let raw = find_child(element, &["raw_text"])?;
    if ctx.text(raw).trim().is_empty() || looks_minified_text(ctx.text(raw)) {
        return None;
    }
    Some(Region {
        sort,
        language,
        start: raw.start_byte() / 2,
        end: raw.end_byte() / 2,
    })
}

/// The start tag of a `<script>` or `<style>` element.
fn start_tag(element: Node) -> Option<Node> {
    find_child(element, &["start_tag"])
}

#[cfg(test)]
mod tests;
