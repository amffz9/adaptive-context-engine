//! Reads a Svelte component: its `<script>` and `<style>` blocks, the code in its markup, and the
//! records the markup itself defines (snippets, component tags, directives).

use ace_core::text::utf16_len;
use ace_core::{ReferenceInfo, ReferenceKind, SymbolInfo, SymbolKind, estimate_tokens};
use tree_sitter::Node;

use std::collections::HashSet;

use super::{HostLayout, Region, RegionSort, attribute, block_region, start_tag};
use crate::registry::{Extraction, LanguageId, ctx_for, parse_text};
use crate::tree::{Ctx, children, end_line, find_child, start_line};

/// Directives whose name is code even when they have a value (`use:tooltip={opts}`).
const CODE_DIRECTIVES: [&str; 5] = ["use", "transition", "in", "out", "animate"];
/// Directives whose name is code only without a value (`bind:value`, `class:active`).
const SHORTHAND_DIRECTIVES: [&str; 3] = ["bind", "class", "style"];

/// The layout of a Svelte component, or `None` when the grammar yields no tree.
pub(super) fn read(text: &str) -> Option<HostLayout> {
    let ctx = ctx_for(LanguageId::Svelte, text);
    let tree = parse_text(LanguageId::Svelte, &ctx)?;
    let root = tree.root_node();
    let mut reader = Reader {
        ctx: &ctx,
        layout: HostLayout::default(),
        fragment_language: instance_language(&ctx, root),
    };
    // (node, index of the enclosing snippet's symbol)
    let mut stack: Vec<(Node, Option<usize>)> = vec![(root, None)];
    while let Some((node, snippet)) = stack.pop() {
        let inner = reader.visit(node, snippet);
        for child in children(node).into_iter().rev() {
            stack.push((child, inner));
        }
    }
    reader.layout.regions.sort_by_key(|region| region.start);
    reader.layout.scopes = reader.layout.records.symbols.clone();
    Some(reader.layout)
}

/// Markup code is in the instance script's language: TypeScript when that script is, else
/// JavaScript.
fn instance_language(ctx: &Ctx, root: Node) -> LanguageId {
    children(root)
        .into_iter()
        .filter(|node| ctx.kind(*node) == "script_element")
        .filter_map(|script| start_tag(script))
        .find(|tag| !is_module_script(ctx, *tag))
        .and_then(|tag| script_language(ctx, tag))
        .unwrap_or(LanguageId::JavaScript)
}

fn is_module_script(ctx: &Ctx, tag: Node) -> bool {
    attribute(ctx, tag, "module").is_some() || attribute(ctx, tag, "context") == Some("module")
}

/// `lang="ts"` is TypeScript, no `lang` (or `js`) JavaScript; any other `lang` is not extracted.
fn script_language(ctx: &Ctx, tag: Node) -> Option<LanguageId> {
    match attribute(ctx, tag, "lang")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("js" | "javascript") => Some(LanguageId::JavaScript),
        Some("ts" | "typescript") => Some(LanguageId::TypeScript),
        Some(_) => None,
    }
}

/// `lang="scss"` is SCSS, no `lang` (or `css`) CSS; `postcss`, `less`, `sass` are not extracted.
fn style_language(ctx: &Ctx, tag: Node) -> Option<LanguageId> {
    match attribute(ctx, tag, "lang")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("css") => Some(LanguageId::Css),
        Some("scss") => Some(LanguageId::Scss),
        Some(_) => None,
    }
}

struct Reader<'c, 's> {
    ctx: &'c Ctx<'s>,
    layout: HostLayout,
    fragment_language: LanguageId,
}

impl Reader<'_, '_> {
    /// Records what `node` holds; returns the enclosing snippet for its children.
    fn visit(&mut self, node: Node, snippet: Option<usize>) -> Option<usize> {
        match self.ctx.kind(node) {
            "script_element" => {
                let tag = start_tag(node);
                let language = tag.and_then(|tag| script_language(self.ctx, tag));
                if let Some(region) = language
                    .and_then(|language| block_region(self.ctx, node, RegionSort::Script, language))
                {
                    if tag.is_some_and(|tag| !is_module_script(self.ctx, tag)) {
                        self.erase_reactive_labels(region);
                    }
                    self.layout.regions.push(region);
                }
            }
            "style_element" => {
                let language = start_tag(node).and_then(|tag| style_language(self.ctx, tag));
                if let Some(region) = language
                    .and_then(|language| block_region(self.ctx, node, RegionSort::Style, language))
                {
                    self.layout.regions.push(region);
                }
            }
            "svelte_raw_text" => self.fragment(node),
            "tag_name" => self.component_tag(node),
            "attribute_name" => self.directive(node),
            "snippet_statement" => return self.snippet(node, snippet).or(snippet),
            _ => {}
        }
        snippet
    }

    /// The code of one `svelte_raw_text`, by where it sits.
    fn fragment(&mut self, node: Node) {
        let Some(parent) = node.parent() else {
            return;
        };
        let text = self.ctx.text(node);
        let span = match self.ctx.kind(parent) {
            // Bindings and parameters declare names; they are not code to extract.
            "then_start" | "catch_start" | "snippet_start" => None,
            "each_start" => {
                let first =
                    find_child(parent, &["svelte_raw_text"]).map(|n| n.id()) == Some(node.id());
                if first {
                    Some((0, text.len()))
                } else {
                    each_key(text)
                }
            }
            "await_start" => Some((0, await_promise_end(text))),
            _ => Some((spread_prefix(text), text.len())),
        };
        let Some((from, to)) = span else {
            return;
        };
        let code = &text[from..to];
        if code.trim().is_empty() || is_comment_only(code) {
            return;
        }
        let base = node.start_byte() / 2;
        self.layout.regions.push(Region {
            sort: RegionSort::Fragment,
            language: self.fragment_language,
            start: base + utf16_len(&text[..from]),
            end: base + utf16_len(&text[..to]),
        });
    }

    /// `<Button>` is a use of `Button`; `<Foo.Bar>` of `Foo` and its member `Bar`.
    fn component_tag(&mut self, node: Node) {
        let in_tag = node.parent().is_some_and(|parent| {
            matches!(self.ctx.kind(parent), "start_tag" | "self_closing_tag")
        });
        let name = self.ctx.text(node);
        if !in_tag || !name.starts_with(|c: char| c.is_ascii_uppercase()) {
            return;
        }
        let mut offset = 0;
        for (index, part) in name.split('.').enumerate() {
            let kind = if index == 0 {
                ReferenceKind::Usage
            } else {
                ReferenceKind::Member
            };
            self.reference(kind, part, node, offset);
            offset += utf16_len(part) + 1;
        }
    }

    /// `use:tooltip`, `transition:fade` and valueless `bind:value`, `class:active`, `style:x` name
    /// code; `on:click` names an event.
    fn directive(&mut self, node: Node) {
        if find_child(node, &["svelte_raw_text"]).is_some() {
            return; // a shorthand `{name}` attribute: its code is a fragment
        }
        let text = self.ctx.text(node);
        let Some((prefix, rest)) = text.split_once(':') else {
            return;
        };
        let name = rest.split('|').next().unwrap_or("");
        let has_value = node
            .parent()
            .is_some_and(|attribute| children(attribute).len() > 1);
        let names_code = CODE_DIRECTIVES.contains(&prefix)
            || (SHORTHAND_DIRECTIVES.contains(&prefix) && !has_value);
        if names_code && !name.is_empty() {
            self.reference(ReferenceKind::Usage, name, node, utf16_len(prefix) + 1);
        }
    }

    /// `{#snippet name(...)}` defines a function-like `name` over the whole block.
    fn snippet(&mut self, node: Node, enclosing: Option<usize>) -> Option<usize> {
        let opening = find_child(node, &["snippet_start"])?;
        let name = self
            .ctx
            .text(find_child(opening, &["snippet_name"])?)
            .to_string();
        let signature = self.ctx.text(opening).to_string();
        let symbols = &mut self.layout.records.symbols;
        let parent = enclosing.map(|index| {
            symbols[index].children.push(name.clone());
            symbols[index].name.clone()
        });
        symbols.push(SymbolInfo {
            id: None,
            name,
            kind: SymbolKind::Function,
            line_start: start_line(node),
            line_end: end_line(node),
            doc_comment: None,
            tokens: estimate_tokens(self.ctx.text(node)),
            signature_tokens: estimate_tokens(&signature),
            signature,
            children: Vec::new(),
            exported: false,
            parent,
        });
        Some(symbols.len() - 1)
    }

    /// Svelte 4's `$: doubled = count * 2` is a labelled statement to JavaScript, which declares
    /// nothing; without the label it is an assignment, which the script rules make a symbol of.
    fn erase_reactive_labels(&mut self, region: Region) {
        let text = String::from_utf16_lossy(&self.ctx.units[region.start..region.end]);
        let mut statement_start = true;
        let mut labels = Vec::new();
        scan_top_level(&text, |index, character, depth| {
            if depth == 0 && statement_start && character == '$' {
                let rest = &text[index + 1..];
                let after = rest.trim_start_matches([' ', '\t']);
                if after.starts_with(':') && !after.starts_with("::") {
                    labels.push((index, index + 1 + (rest.len() - after.len()) + 1));
                }
            }
            if character == '\n' && depth == 0 {
                statement_start = true;
            } else if !character.is_whitespace() {
                statement_start = depth == 0 && matches!(character, ';' | '}');
            }
        });
        for (from, to) in labels {
            self.layout.erased.push((
                region.start + utf16_len(&text[..from]),
                region.start + utf16_len(&text[..to]),
            ));
        }
    }

    /// A reference to `name`, `offset` UTF-16 units into `node`.
    fn reference(&mut self, kind: ReferenceKind, name: &str, node: Node, offset: usize) {
        self.layout.records.references.push(ReferenceInfo {
            kind,
            name: name.to_string(),
            line: start_line(node),
            column: self.ctx.column(node) + offset as u32,
            source: None,
            context_symbol: None,
        });
    }
}

/// `$count` reads the store `count`: a `$name` reference becomes `name` (one column on) when the
/// component declares or imports `name`. Runes (`$state`, `$props`) name nothing declared.
pub(super) fn resolve_store_reads(extraction: &mut Extraction) {
    let declared: HashSet<String> = extraction
        .symbols
        .iter()
        .map(|symbol| symbol.name.clone())
        .chain(extraction.imports.iter().flat_map(|import| {
            import.names.iter().cloned().chain(
                import
                    .bindings
                    .iter()
                    .flatten()
                    .map(|binding| binding.local_name.clone()),
            )
        }))
        .collect();
    for reference in &mut extraction.references {
        let Some(store) = reference.name.strip_prefix('$') else {
            continue;
        };
        if !store.is_empty() && !store.starts_with('$') && declared.contains(store) {
            reference.name = store.to_string();
            reference.column += 1;
        }
    }
}

/// `{...rest}`: the `...` is not part of the expression.
fn spread_prefix(text: &str) -> usize {
    let trimmed = text.trim_start();
    if trimmed.starts_with("...") {
        text.len() - trimmed.len() + 3
    } else {
        0
    }
}

/// `/* note */` or `// note` alone: nothing to extract.
fn is_comment_only(code: &str) -> bool {
    let code = code.trim();
    (code.starts_with("/*") && code.ends_with("*/") && code.matches("*/").count() == 1)
        || (code.starts_with("//") && !code.contains('\n'))
}

/// The byte range of the key in `{#each xs as item, i (key)}`'s second piece (`item, i (key)`): the
/// last top-level parenthesised group, when it ends the piece.
fn each_key(text: &str) -> Option<(usize, usize)> {
    let trimmed = text.trim_end();
    if !trimmed.ends_with(')') {
        return None;
    }
    let mut last_open = None;
    let mut close = None;
    scan_top_level(trimmed, |index, character, depth| match character {
        '(' if depth == 0 => last_open = Some(index),
        ')' if depth == 1 => close = Some(index),
        _ => {}
    });
    let (open, close) = (last_open?, close?);
    (close + 1 == trimmed.len() && open < close).then_some((open + 1, close))
}

/// Where the promise ends in `{#await P then V}` / `{#await P catch E}`: before the first top-level
/// ` then ` or ` catch `; the whole text when there is neither.
fn await_promise_end(text: &str) -> usize {
    let mut end = None;
    scan_top_level(text, |index, character, depth| {
        if end.is_none() && depth == 0 && character.is_whitespace() {
            let rest = text[index..].trim_start();
            let keyword = ["then", "catch"].into_iter().find(|word| {
                rest.strip_prefix(word)
                    .is_some_and(|after| after.is_empty() || after.starts_with(char::is_whitespace))
            });
            if keyword.is_some() {
                end = Some(index);
            }
        }
    });
    end.unwrap_or(text.len())
}

/// Calls `visit(byte index, character, depth)` for every character outside strings, template
/// literals and comments; `depth` counts the open `(`, `[` and `{` before the character.
fn scan_top_level(text: &str, mut visit: impl FnMut(usize, char, usize)) {
    let mut depth = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        match character {
            '"' | '\'' | '`' => {
                let quote = character;
                while let Some((_, inner)) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                    } else if inner == quote {
                        break;
                    }
                }
            }
            '/' if chars.peek().is_some_and(|&(_, next)| next == '/') => {
                for (_, inner) in chars.by_ref() {
                    if inner == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek().is_some_and(|&(_, next)| next == '*') => {
                chars.next();
                let mut previous = ' ';
                for (_, inner) in chars.by_ref() {
                    if previous == '*' && inner == '/' {
                        break;
                    }
                    previous = inner;
                }
            }
            '(' | '[' | '{' => {
                visit(index, character, depth);
                depth += 1;
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                visit(index, character, depth + 1);
            }
            _ => visit(index, character, depth),
        }
    }
}
