//! Host-format extraction: the contract's examples (plans/embedded-languages.md).

use ace_core::{ReferenceKind, SymbolKind};

use super::project::project;
use super::{HostFormat, Region, RegionSort, extract};
use crate::registry::{Extraction, LanguageId};

const FIXTURE: &str = "<script module lang=\"ts\">
  export const shared = 1;
</script>

<script lang=\"ts\">
  import Button from './Button.svelte';
  let { name }: { name: string } = $props();
  let count = $state(0);
  function save(): void { count += 1; }
</script>

<h1 class=\"title\">Hello {name.toUpperCase()}</h1>
<Button on:click={save} label=\"Go\" />
{#each items as item, i (item.id)}
  <p>{item.label}</p>
{/each}
{#if count > 1}<span>{count}</span>{:else}none{/if}
{#snippet row(entry)}<td>{entry}</td>{/snippet}
{@render row(count)}

<style lang=\"scss\">
  .title { color: red; }
</style>
";

fn svelte(text: &str) -> Extraction {
    extract(HostFormat::Svelte, text)
}

fn symbols(extraction: &Extraction) -> Vec<(String, u32)> {
    extraction
        .symbols
        .iter()
        .map(|symbol| (symbol.name.clone(), symbol.line_start))
        .collect()
}

/// `name@line:column` for every reference.
fn references(extraction: &Extraction) -> Vec<String> {
    extraction
        .references
        .iter()
        .map(|reference| format!("{}@{}:{}", reference.name, reference.line, reference.column))
        .collect()
}

fn has_reference(extraction: &Extraction, name: &str, line: u32, column: u32) -> bool {
    extraction
        .references
        .iter()
        .any(|r| r.name == name && r.line == line && r.column == column)
}

fn fragment(start: usize, end: usize) -> Region {
    Region {
        sort: RegionSort::Fragment,
        language: LanguageId::JavaScript,
        start,
        end,
    }
}

fn script(start: usize, end: usize) -> Region {
    Region {
        sort: RegionSort::Script,
        language: LanguageId::JavaScript,
        start,
        end,
    }
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

const SEMI: Option<u16> = Some(b';' as u16);

#[test]
fn projection_keeps_scripts_and_ends_each_statement() {
    let text = "<script>let a=1</script>";
    assert_eq!(
        project(&units(text), &[script(8, 15)], &[], SEMI),
        "        let a=1;        "
    );
    let text = "<script>var a = 1</script><script>(f)()</script>";
    assert_eq!(
        project(&units(text), &[script(8, 17), script(34, 39)], &[], SEMI),
        "        var a = 1;                (f)();        "
    );
}

#[test]
fn projection_parenthesises_fragments() {
    let text = "<b on:x={f}>{g}</b>";
    assert_eq!(
        project(
            &units(text),
            &[fragment(9, 10), fragment(13, 14)],
            &[],
            SEMI
        ),
        "        (f);(g);   "
    );
    assert_eq!(
        project(
            &units("{a}{b}"),
            &[fragment(1, 2), fragment(4, 5)],
            &[],
            SEMI
        ),
        "(a)(b)"
    );
    assert_eq!(
        project(&units("{#if ok}x{/if}"), &[fragment(5, 7)], &[], SEMI),
        "    (ok);     "
    );
    // `😀` is two UTF-16 units, both blank.
    assert_eq!(
        project(&units("<p>😀{h}</p>"), &[fragment(6, 7)], &[], SEMI),
        "     (h);   "
    );
    // A fragment that starts a line opens on the `{` before the line break.
    assert_eq!(
        project(&units("{\nx}"), &[fragment(2, 3)], &[], SEMI),
        "(\nx)"
    );
    assert_eq!(project(&units("a\r\nb"), &[], &[], SEMI), " \r\n ");
}

#[test]
fn fixture_symbols_come_from_scripts_styles_and_snippets_only() {
    let extraction = svelte(FIXTURE);
    let found = symbols(&extraction);
    for (name, line) in [
        ("shared", 2),
        ("{ name }", 7),
        ("count", 8),
        ("save", 9),
        ("row", 18),
        (".title", 22),
    ] {
        assert!(
            found.contains(&(name.to_string(), line)),
            "{name} at {line}: {found:?}"
        );
    }
    assert!(
        found
            .iter()
            .all(|(name, line)| !(12..=19).contains(line) || name == "row"),
        "{found:?}"
    );
    let row = extraction.symbols.iter().find(|s| s.name == "row").unwrap();
    assert_eq!(row.kind, SymbolKind::Function);
    assert_eq!(row.signature, "{#snippet row(entry)}");
    let save = extraction
        .symbols
        .iter()
        .find(|s| s.name == "save")
        .unwrap();
    assert_eq!(save.kind, SymbolKind::Function);
    assert!(
        extraction
            .symbols
            .iter()
            .any(|s| s.name == "shared" && s.exported)
    );
}

#[test]
fn fixture_imports_and_references_are_at_host_positions() {
    let extraction = svelte(FIXTURE);
    assert!(
        extraction
            .imports
            .iter()
            .any(|i| i.source == "./Button.svelte" && i.line == 6),
        "{:?}",
        extraction.imports
    );
    let all = references(&extraction);
    for (name, line, column) in [
        ("save", 13, 19),
        ("Button", 13, 2),
        ("row", 19, 10),
        ("count", 17, 6),
        ("toUpperCase", 12, 31),
        ("items", 14, 8),
        ("count", 19, 14),
    ] {
        assert!(
            has_reference(&extraction, name, line, column),
            "{name}@{line}:{column} in {all:?}"
        );
    }
    // `item, i` are bindings and `entry` in `row(entry)` a parameter: not references there.
    assert!(!has_reference(&extraction, "i", 14, 23), "{all:?}");
    assert!(!has_reference(&extraction, "entry", 18, 15), "{all:?}");
    // `{entry}` inside the snippet takes the snippet as its context.
    let entry = extraction
        .references
        .iter()
        .find(|r| r.name == "entry" && r.line == 18)
        .unwrap_or_else(|| panic!("{all:?}"));
    assert_eq!(entry.context_symbol.as_deref(), Some("row"));
}

#[test]
fn directives_name_code_and_events_do_not() {
    let extraction = svelte("<div use:tooltip={opts} bind:value class:active on:click={go}></div>");
    let all = references(&extraction);
    for name in ["tooltip", "value", "active", "opts", "go"] {
        assert!(
            extraction.references.iter().any(|r| r.name == name),
            "{name} in {all:?}"
        );
    }
    assert!(
        !extraction.references.iter().any(|r| r.name == "click"),
        "{all:?}"
    );
    assert!(has_reference(&extraction, "tooltip", 1, 10), "{all:?}");
}

#[test]
fn component_member_tags() {
    let extraction = svelte("<Foo.Bar />");
    let foo = extraction
        .references
        .iter()
        .find(|r| r.name == "Foo")
        .unwrap();
    assert_eq!((foo.kind, foo.column), (ReferenceKind::Usage, 2));
    let bar = extraction
        .references
        .iter()
        .find(|r| r.name == "Bar")
        .unwrap();
    assert_eq!((bar.kind, bar.column), (ReferenceKind::Member, 6));
}

#[test]
fn await_bindings_and_spreads() {
    let extraction = svelte("{#await load() then data}{data.x}{/await}\n<C {name} {...rest} />");
    let all = references(&extraction);
    assert!(
        extraction.references.iter().any(|r| r.name == "load"),
        "{all:?}"
    );
    assert!(has_reference(&extraction, "x", 1, 32), "{all:?}");
    assert!(!has_reference(&extraction, "data", 1, 21), "{all:?}");
    assert!(has_reference(&extraction, "name", 2, 5), "{all:?}");
    assert!(has_reference(&extraction, "rest", 2, 15), "{all:?}");
    assert!(extraction.symbols.is_empty(), "{:?}", extraction.symbols);
}

#[test]
fn const_tags_and_markup_make_no_symbols() {
    let extraction = svelte("{#each xs as x}{@const total = x * 2}{total}{/each}\n{a}\n{b}");
    assert!(extraction.symbols.is_empty(), "{:?}", extraction.symbols);
    assert!(extraction.references.iter().any(|r| r.name == "total"));
}

#[test]
fn script_languages() {
    assert!(
        svelte("<script lang=\"coffee\">x = 1</script>")
            .symbols
            .is_empty()
    );
    let js = svelte("<script>let a = 1</script>");
    assert_eq!(symbols(&js), [("a".to_string(), 1)]);
    let module = svelte("<script context=\"module\">export const k = 1</script>");
    assert_eq!(symbols(&module), [("k".to_string(), 1)]);
    // Scripts without semicolons do not run together.
    let two = svelte("<script>var a = 1</script>\n<script>(f)()</script>");
    assert_eq!(symbols(&two), [("a".to_string(), 1)]);
}

#[test]
fn empty_and_broken_files_never_fail() {
    assert_eq!(svelte(""), Extraction::default());
    let _ = svelte("<script>let a = \n<div>{#if</div>");
    let _ = extract(HostFormat::Html, "<div><script>let a");
}

#[test]
fn html_pages_extract_scripts_and_styles_and_keep_elements() {
    let page = "<div id=\"main\"><script>function go() {}</script></div>\n<style>.a { color: red; }</style>\n<script type=\"application/ld+json\">{\"b\": 1}</script>";
    let extraction = extract(HostFormat::Html, page);
    let found = symbols(&extraction);
    for name in ["#main", "go", ".a"] {
        assert!(found.iter().any(|(n, _)| n == name), "{name} in {found:?}");
    }
    assert!(
        !found.iter().any(|(n, _)| n == "b" || n == "\"b\""),
        "{found:?}"
    );
    let minified = format!("<script>{}</script>", "var q=1;".repeat(700));
    assert!(
        !symbols(&extract(HostFormat::Html, &minified))
            .iter()
            .any(|(n, _)| n == "q")
    );
}

#[test]
fn store_reads_are_references_to_the_store() {
    let extraction = svelte(
        "<script>\n  import { count } from './stores';\n  const total = $count + 1;\n  let n = $state(0);\n</script>\n<p>{$count}</p>",
    );
    let all = references(&extraction);
    assert!(has_reference(&extraction, "count", 3, 18), "{all:?}");
    assert!(has_reference(&extraction, "count", 6, 6), "{all:?}");
    assert!(has_reference(&extraction, "$state", 4, 11), "{all:?}");
}

#[test]
fn reactive_declarations_are_symbols() {
    let extraction = svelte(
        "<script>\n  let count = 0\n  $: doubled = count * 2\n  $: if (count > 3) { count = 0 }\n  const label = ok ? $ : other;\n</script>",
    );
    let found = symbols(&extraction);
    assert!(found.contains(&("doubled".to_string(), 3)), "{found:?}");
    assert!(found.contains(&("label".to_string(), 5)), "{found:?}");
    assert!(
        has_reference(&extraction, "count", 3, 16),
        "{:?}",
        references(&extraction)
    );
    // The module script has no reactive statements.
    let module = svelte("<script module>\n  $: x = 1\n</script>");
    assert!(symbols(&module).is_empty(), "{:?}", symbols(&module));
}

#[test]
fn html_event_handlers_are_code() {
    let page = "<button onclick=\"save(form)\" onmouseover=\"a(); b()\" title=\"go()\">x</button>";
    let extraction = extract(HostFormat::Html, page);
    let all = references(&extraction);
    assert!(has_reference(&extraction, "save", 1, 18), "{all:?}");
    assert!(has_reference(&extraction, "form", 1, 23), "{all:?}");
    assert!(
        extraction.references.iter().any(|r| r.name == "b"),
        "{all:?}"
    );
    assert!(
        !extraction.references.iter().any(|r| r.name == "go"),
        "{all:?}"
    );
}

#[test]
fn a_component_is_named_after_its_file() {
    let extraction = crate::registry::extract_file(
        "src/lib/Button.svelte",
        "svelte",
        "<script>let a = 1</script>\n<b>{a}</b>\n",
        &[],
    )
    .unwrap();
    let component = &extraction.symbols[0];
    assert_eq!(
        (
            component.name.as_str(),
            component.kind,
            component.line_start,
            component.line_end
        ),
        ("Button", SymbolKind::Component, 1, 2)
    );
    assert_eq!(component.signature, "<Button>");
    assert!(component.exported);
}
