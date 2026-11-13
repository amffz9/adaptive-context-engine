//! Tests for `ace_engine::inspect_render`. Expected strings come from the Node build
//! (`node dist/cli.js inspect <file> --level Lx --root <dir>`) on the fixtures reproduced below.

use RetrievalLevel::{L0, L1, L2, L3};
use ace_core::deviation::{self, Deviation};
use ace_core::{FileIndex, ImportInfo, RetrievalLevel, SymbolInfo, SymbolKind};
use ace_engine::inspect_render::{estimated_tokens, render as render_active};

/// The recorded oracle expectations below run with every deviation off (`ACE_COMPAT=all`).
fn render(
    level: RetrievalLevel,
    file: &FileIndex,
    source: &str,
    symbols: &[String],
    kinds: &[SymbolKind],
) -> String {
    deviation::scoped(deviation::ALL, || {
        render_active(level, file, source, symbols, kinds)
    })
}

/// Only `I1` active: L0 and L1 entries carry the line the symbol starts on.
fn render_i1(
    level: RetrievalLevel,
    file: &FileIndex,
    source: &str,
    symbols: &[String],
    kinds: &[SymbolKind],
) -> String {
    deviation::scoped(deviation::ALL & !Deviation::I1.bit(), || {
        render_active(level, file, source, symbols, kinds)
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "a test fixture builder with one parameter per field"
)]
fn sym(
    name: &str,
    kind: SymbolKind,
    lines: (u32, u32),
    signature: &str,
    parent: Option<&str>,
    children: &[&str],
    exported: bool,
    doc: Option<&str>,
) -> SymbolInfo {
    SymbolInfo {
        id: None,
        name: name.to_string(),
        kind,
        line_start: lines.0,
        line_end: lines.1,
        doc_comment: doc.map(str::to_string),
        signature: signature.to_string(),
        tokens: 1,
        signature_tokens: 1,
        children: children.iter().map(|c| c.to_string()).collect(),
        exported,
        parent: parent.map(str::to_string),
    }
}

fn file(rel: &str, tokens: u32, symbols: Vec<SymbolInfo>, imports: &[&str]) -> FileIndex {
    FileIndex {
        file_path: format!("/tmp/{rel}"),
        relative_path: rel.to_string(),
        file_hash: String::new(),
        total_tokens: tokens,
        symbols,
        imports: imports
            .iter()
            .map(|source| ImportInfo {
                source: source.to_string(),
                names: vec![],
                line: 1,
                bindings: None,
            })
            .collect(),
        references: vec![],
        last_indexed: 0,
        parsed: true,
    }
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

const APP_TS: &str = "import { a } from \"./a\";\nimport b from \"b\";\n\n/** Greets people. */\nexport class Greeter {\n  name: string;\n  greet(who: string): string {\n    return \"hi \" + who;\n  }\n}\n\nexport function helper(x: number): number {\n  return x + 1;\n}\n";

fn app_ts() -> FileIndex {
    use SymbolKind::*;
    file(
        "app.ts",
        66,
        vec![
            sym(
                "Greeter",
                Class,
                (5, 10),
                "class Greeter",
                None,
                &["name", "greet"],
                true,
                Some("/** Greets people. */"),
            ),
            sym(
                "name",
                Property,
                (6, 6),
                "name: string",
                Some("Greeter"),
                &[],
                false,
                None,
            ),
            sym(
                "greet",
                Method,
                (7, 9),
                "greet(who: string): string",
                Some("Greeter"),
                &[],
                true,
                None,
            ),
            sym(
                "helper",
                Function,
                (12, 14),
                "function helper(x: number): number",
                None,
                &[],
                true,
                None,
            ),
        ],
        &["./a", "b"],
    )
}

const BUILTINS_JS: &str = "Array.prototype.sum = function () { return 1; };\nfunction local() {}\nlocal.prototype.run = function () {};\n";

fn builtins_js() -> FileIndex {
    use SymbolKind::*;
    file(
        "builtins.js",
        31,
        vec![
            sym(
                "sum",
                Method,
                (1, 1),
                "Array.prototype.sum = function ()",
                Some("Array"),
                &[],
                false,
                None,
            ),
            sym(
                "local",
                Function,
                (2, 2),
                "function local()",
                None,
                &["run"],
                false,
                None,
            ),
            sym(
                "run",
                Method,
                (3, 3),
                "local.prototype.run = function ()",
                Some("local"),
                &[],
                false,
                None,
            ),
        ],
        &[],
    )
}

const W_CPP: &str = "namespace ui {\nclass Widget {\n public:\n  void draw();\n};\n}\nvoid Widget::draw() {\n  int x = 1;\n}\nvoid Other::go() {}\n";

fn w_cpp() -> FileIndex {
    use SymbolKind::*;
    file(
        "w.cpp",
        34,
        vec![
            sym(
                "ui",
                Namespace,
                (1, 6),
                "namespace ui",
                None,
                &["Widget"],
                false,
                None,
            ),
            sym(
                "Widget",
                Class,
                (2, 5),
                "class Widget",
                Some("ui"),
                &["draw"],
                false,
                None,
            ),
            sym(
                "draw",
                Method,
                (4, 4),
                "void draw()",
                Some("Widget"),
                &[],
                false,
                None,
            ),
            sym(
                "Widget::draw",
                Function,
                (7, 9),
                "void Widget::draw()",
                None,
                &[],
                false,
                None,
            ),
            sym(
                "Other::go",
                Function,
                (10, 10),
                "void Other::go()",
                None,
                &[],
                false,
                None,
            ),
        ],
        &[],
    )
}

// ---- L0 ----

#[test]
fn l0_ts_default() {
    assert_eq!(
        render(L0, &app_ts(), APP_TS, &[], &[]),
        "app.ts  (~66 tokens, 4 symbols)\n\nSymbols:\n  class Greeter [exported] -> { name, greet }\n  function helper [exported]\n\nImports: ./a, b"
    );
}

#[test]
fn l0_kinds_filter_shows_children_only_for_parentless() {
    assert_eq!(
        render(
            L0,
            &app_ts(),
            APP_TS,
            &[],
            &[SymbolKind::Method, SymbolKind::Class]
        ),
        "app.ts  (~66 tokens, 4 symbols)\n\nSymbols:\n  class Greeter [exported] -> { name, greet }\n  method Greeter.greet [exported]\n\nImports: ./a, b"
    );
    assert_eq!(
        render(L0, &app_ts(), APP_TS, &[], &[SymbolKind::Function]),
        "app.ts  (~66 tokens, 4 symbols)\n\nSymbols:\n  function helper [exported]\n\nImports: ./a, b"
    );
}

#[test]
fn l0_unresolved_owner_section_and_prototype_name() {
    assert_eq!(
        render(L0, &builtins_js(), BUILTINS_JS, &[], &[]),
        "builtins.js  (~31 tokens, 3 symbols)\n\nSymbols:\n  function local -> { run }\n\nSymbols with owners not defined in this file:\n  method Array.prototype.sum"
    );
}

#[test]
fn l0_kinds_mix_of_local_and_non_local_parents() {
    assert_eq!(
        render(L0, &builtins_js(), BUILTINS_JS, &[], &[SymbolKind::Method]),
        "builtins.js  (~31 tokens, 3 symbols)\n\nSymbols:\n  method Array.prototype.sum\n  method local.run"
    );
}

#[test]
fn l0_cpp_uses_double_colon_and_nested_containers() {
    assert_eq!(
        render(L0, &w_cpp(), W_CPP, &[], &[]),
        "w.cpp  (~34 tokens, 5 symbols)\n\nSymbols:\n  namespace ui -> { Widget }\n  class ui::Widget -> { draw }\n  function Widget::draw\n  function Other::go"
    );
    assert_eq!(
        render(
            L0,
            &w_cpp(),
            W_CPP,
            &[],
            &[SymbolKind::Class, SymbolKind::Function]
        ),
        "w.cpp  (~34 tokens, 5 symbols)\n\nSymbols:\n  class ui::Widget\n  function Widget::draw\n  function Other::go"
    );
}

#[test]
fn l0_non_local_parent_separator_by_extension_and_kind() {
    use SymbolKind::*;
    let cpp = file(
        "a.hpp",
        5,
        vec![sym(
            "go",
            Method,
            (1, 1),
            "void go()",
            Some("Other"),
            &[],
            false,
            None,
        )],
        &[],
    );
    assert_eq!(
        render(L0, &cpp, "", &[], &[]),
        "a.hpp  (~5 tokens, 1 symbols)\n\nSymbols:\n\nSymbols with owners not defined in this file:\n  method Other::go"
    );
    let ts = file(
        "a.ts",
        5,
        vec![
            sym("go", Method, (1, 1), "go()", Some("Other"), &[], true, None),
            sym(
                "x",
                Property,
                (2, 2),
                "x: number",
                Some("Other"),
                &[],
                false,
                None,
            ),
        ],
        &[],
    );
    assert_eq!(
        render(L0, &ts, "", &[], &[]),
        "a.ts  (~5 tokens, 2 symbols)\n\nSymbols:\n\nSymbols with owners not defined in this file:\n  method Other.prototype.go [exported]\n  property Other.x"
    );
}

#[test]
fn l0_dotted_parent_prototype_name() {
    use SymbolKind::*;
    let f = file(
        "w.js",
        5,
        vec![sym(
            "mount",
            Method,
            (1, 1),
            "x",
            Some("Namespace.Widget"),
            &[],
            false,
            None,
        )],
        &[],
    );
    assert!(render(L0, &f, "", &[], &[]).ends_with("  method Namespace.Widget.prototype.mount"));
}

#[test]
fn l0_empty_file_keeps_trailing_newline() {
    let f = file("empty.ts", 0, vec![], &[]);
    assert_eq!(
        render(L0, &f, "", &[], &[]),
        "empty.ts  (~0 tokens, 0 symbols)\n"
    );
}

#[test]
fn l0_imports_only_and_duplicates_kept() {
    let f = file("i.ts", 3, vec![], &["a", "a", "b"]);
    assert_eq!(
        render(L0, &f, "", &[], &[]),
        "i.ts  (~3 tokens, 0 symbols)\n\n\nImports: a, a, b"
    );
}

// ---- L1 ----

#[test]
fn l1_ts_default_renders_members() {
    assert_eq!(
        render(L1, &app_ts(), APP_TS, &[], &[]),
        "app.ts  (~66 tokens full)\n\nexport class Greeter\n  name: string\n  greet(who: string): string\n\nexport function helper(x: number): number"
    );
}

#[test]
fn l1_symbol_filter_is_flat_and_exported_prefixed() {
    assert_eq!(
        render(L1, &app_ts(), APP_TS, &names(&["greet"]), &[]),
        "app.ts  (~66 tokens full)\n\nexport greet(who: string): string"
    );
    assert_eq!(
        render(L1, &app_ts(), APP_TS, &names(&["HELPER"]), &[]),
        "app.ts  (~66 tokens full)\n\nexport function helper(x: number): number"
    );
}

#[test]
fn l1_unresolved_owner_note() {
    assert_eq!(
        render(L1, &builtins_js(), BUILTINS_JS, &[], &[]),
        "builtins.js  (~31 tokens full)\n\nArray.prototype.sum = function () [owner not defined in this file: Array]\n\nfunction local()\n  local.prototype.run = function ()"
    );
    assert_eq!(
        render(L1, &builtins_js(), BUILTINS_JS, &[], &[SymbolKind::Method]),
        "builtins.js  (~31 tokens full)\n\nArray.prototype.sum = function () [owner not defined in this file: Array]\n\nlocal.prototype.run = function ()"
    );
}

#[test]
fn l1_nested_containers_indent_two_spaces_per_depth() {
    assert_eq!(
        render(L1, &w_cpp(), W_CPP, &[], &[]),
        "w.cpp  (~34 tokens full)\n\nnamespace ui\n  class Widget\n    void draw()\n\nvoid Widget::draw()\n\nvoid Other::go()"
    );
    assert_eq!(
        render(L1, &w_cpp(), W_CPP, &names(&["widget"]), &[]),
        "w.cpp  (~34 tokens full)\n\nclass Widget"
    );
}

#[test]
fn l1_empty_file_is_trimmed() {
    let f = file("empty.ts", 0, vec![], &[]);
    assert_eq!(render(L1, &f, "", &[], &[]), "empty.ts  (~0 tokens full)");
}

#[test]
fn l1_trim_end_is_javascript_trim_end() {
    use SymbolKind::*;
    let f = file(
        "a.ts",
        1,
        vec![sym(
            "f",
            Function,
            (1, 1),
            "function f()\u{FEFF}\u{A0}",
            None,
            &[],
            false,
            None,
        )],
        &[],
    );
    assert_eq!(
        render(L1, &f, "", &[], &[]),
        "a.ts  (~1 tokens full)\n\nfunction f()"
    );
    let g = file(
        "a.ts",
        1,
        vec![sym(
            "f",
            Function,
            (1, 1),
            "function f()\u{85}",
            None,
            &[],
            false,
            None,
        )],
        &[],
    );
    assert_eq!(
        render(L1, &g, "", &[], &[]),
        "a.ts  (~1 tokens full)\n\nfunction f()\u{85}"
    );
}

#[test]
fn l1_member_cycle_terminates() {
    use SymbolKind::*;
    // T owns A, A owns B, B claims A as a child again; each name is expanded once.
    let f = file(
        "c.ts",
        1,
        vec![
            sym("T", Class, (1, 9), "class T", None, &["A"], false, None),
            sym(
                "A",
                Class,
                (2, 8),
                "class A",
                Some("T"),
                &["B"],
                false,
                None,
            ),
            sym(
                "B",
                Class,
                (3, 7),
                "class B",
                Some("A"),
                &["A"],
                false,
                None,
            ),
            sym(
                "T",
                Class,
                (4, 6),
                "class T2",
                Some("B"),
                &["B"],
                false,
                None,
            ),
        ],
        &[],
    );
    let out = render(L1, &f, "", &[], &[]);
    assert_eq!(
        out,
        "c.ts  (~1 tokens full)\n\nclass T\n  class A\n    class B\n      class T2"
    );
}

// ---- L2 ----

#[test]
fn l2_without_symbols_prints_usage() {
    assert_eq!(
        render(L2, &app_ts(), APP_TS, &[], &[]),
        "app.ts  (L2 requires symbol names)\n\nUsage: ace inspect app.ts --level L2 --symbols name1,name2\n   or: ace inspect app.ts --level L2 --symbol name1 --symbol name2\nTip: use ace inspect app.ts --level L1 to browse signatures first.\nTip: quote shell-special names like '$foo' or '&--primary'."
    );
}

#[test]
fn l2_doc_comment_precedes_source() {
    assert_eq!(
        render(L2, &app_ts(), APP_TS, &names(&["greeter"]), &[]),
        "app.ts  (targeted read: greeter)\n\n// class Greeter L5-10\n/** Greets people. */\nexport class Greeter {\n  name: string;\n  greet(who: string): string {\n    return \"hi \" + who;\n  }\n}"
    );
}

#[test]
fn l2_repeated_symbols_in_file_order() {
    assert_eq!(
        render(L2, &app_ts(), APP_TS, &names(&["helper", "greet"]), &[]),
        "app.ts  (targeted read: helper, greet)\n\n// method greet L7-9\n  greet(who: string): string {\n    return \"hi \" + who;\n  }\n\n// function helper L12-14\nexport function helper(x: number): number {\n  return x + 1;\n}"
    );
}

#[test]
fn l2_matches_last_qualified_segment() {
    assert_eq!(
        render(L2, &w_cpp(), W_CPP, &names(&["draw"]), &[]),
        "w.cpp  (targeted read: draw)\n\n// method draw L4-4\n  void draw();\n\n// function Widget::draw L7-9\nvoid Widget::draw() {\n  int x = 1;\n}"
    );
}

#[test]
fn l2_no_match_lists_available_symbols() {
    assert_eq!(
        render(L2, &app_ts(), APP_TS, &names(&["nope"]), &[]),
        "app.ts  (targeted read: nope)\n\nNo symbols matched [nope]. Available symbols:\n  class Greeter (L5-10)\n  function helper (L12-14)"
    );
    assert_eq!(
        render(
            L2,
            &app_ts(),
            APP_TS,
            &names(&["nope"]),
            &[SymbolKind::Method]
        ),
        "app.ts  (targeted read: nope)\n\nNo symbols matched [nope]. Available symbols:\n  method Greeter.greet (L7-9)"
    );
    assert_eq!(
        render(L2, &builtins_js(), BUILTINS_JS, &names(&["zzz"]), &[]),
        "builtins.js  (targeted read: zzz)\n\nNo symbols matched [zzz]. Available symbols:\n  method Array.prototype.sum (L1-1) [owner not defined in this file: Array]\n  function local (L2-2)"
    );
    assert_eq!(
        render(L2, &w_cpp(), W_CPP, &names(&["zzz"]), &[]),
        "w.cpp  (targeted read: zzz)\n\nNo symbols matched [zzz]. Available symbols:\n  namespace ui (L1-6)\n  function Widget::draw (L7-9)\n  function Other::go (L10-10)"
    );
}

#[test]
fn l2_no_match_in_empty_file_keeps_header_line_only() {
    let f = file("empty.ts", 0, vec![], &[]);
    assert_eq!(
        render(L2, &f, "", &names(&["x"]), &[]),
        "empty.ts  (targeted read: x)\n\nNo symbols matched [x]. Available symbols:"
    );
}

#[test]
fn l2_kind_filter_applies_to_matches() {
    // `greet` matches a method only; asking for functions leaves no match.
    let out = render(
        L2,
        &app_ts(),
        APP_TS,
        &names(&["greet"]),
        &[SymbolKind::Function],
    );
    assert!(
        out.contains("No symbols matched [greet]. Available symbols:\n  function helper (L12-14)")
    );
}

#[test]
fn l2_splits_on_newline_only_and_keeps_carriage_returns() {
    use SymbolKind::*;
    let f = file(
        "a.ts",
        1,
        vec![sym(
            "f",
            Function,
            (2, 3),
            "function f()",
            None,
            &[],
            false,
            None,
        )],
        &[],
    );
    let src = "one\r\ntwo\r\nthree\u{2028}x\nfour\n";
    assert_eq!(
        render(L2, &f, src, &names(&["f"]), &[]),
        "a.ts  (targeted read: f)\n\n// function f L2-3\ntwo\r\nthree\u{2028}x"
    );
}

#[test]
fn l2_trims_trailing_javascript_whitespace() {
    use SymbolKind::*;
    let f = file(
        "a.ts",
        1,
        vec![sym(
            "f",
            Function,
            (1, 1),
            "function f()",
            None,
            &[],
            false,
            None,
        )],
        &[],
    );
    assert_eq!(
        render(L2, &f, "x\u{FEFF}\n", &names(&["f"]), &[]),
        "a.ts  (targeted read: f)\n\n// function f L1-1\nx"
    );
}

// ---- L3 ----

#[test]
fn l3_header_and_full_source() {
    assert_eq!(
        render(L3, &app_ts(), APP_TS, &[], &[]),
        format!("app.ts  (~66 tokens)\n\n{APP_TS}")
    );
}

#[test]
fn l3_source_is_not_trimmed_and_empty_file_keeps_blank_line() {
    let f = file("empty.ts", 0, vec![], &[]);
    assert_eq!(render(L3, &f, "", &[], &[]), "empty.ts  (~0 tokens)\n\n");
    assert_eq!(
        render(L3, &f, "x \n\n\u{FEFF}", &[], &[]),
        "empty.ts  (~0 tokens)\n\nx \n\n\u{FEFF}"
    );
}

// ---- tokens ----

#[test]
fn estimated_tokens_uses_utf16_length() {
    assert_eq!(estimated_tokens(""), 0);
    assert_eq!(estimated_tokens("abcdefg"), 2);
    // U+1F600 is two UTF-16 units: 7 units, ceil(7 / 3.5) = 2; four of them: 8 units, 3 tokens.
    assert_eq!(estimated_tokens("\u{1F600}\u{1F600}\u{1F600}\u{1F600}"), 3);
}

// ---- I1: line numbers at L0 and L1 ----

#[test]
fn i1_l0_entries_and_members_carry_their_line() {
    assert_eq!(
        render_i1(L0, &app_ts(), APP_TS, &[], &[]),
        "app.ts  (~66 tokens, 4 symbols)

Symbols:
  L5 class Greeter [exported] -> { L6 name, L7 greet }
  L12 function helper [exported]

Imports: ./a, b"
    );
}

#[test]
fn i1_l1_top_level_and_nested_entries_carry_their_line() {
    assert_eq!(
        render_i1(L1, &app_ts(), APP_TS, &[], &[]),
        "app.ts  (~66 tokens full)

L5 export class Greeter
  L6 name: string
  L7 greet(who: string): string

L12 export function helper(x: number): number"
    );
    assert_eq!(
        render_i1(L1, &w_cpp(), W_CPP, &[], &[]),
        "w.cpp  (~34 tokens full)

L1 namespace ui
  L2 class Widget
    L4 void draw()

L7 void Widget::draw()

L10 void Other::go()"
    );
}

#[test]
fn i1_filtered_l1_is_flat_with_lines_and_l2_is_unchanged() {
    assert_eq!(
        render_i1(L1, &app_ts(), APP_TS, &names(&["helper"]), &[]),
        "app.ts  (~66 tokens full)

L12 export function helper(x: number): number"
    );
    assert_eq!(
        render_i1(L2, &app_ts(), APP_TS, &names(&["helper"]), &[]),
        render(L2, &app_ts(), APP_TS, &names(&["helper"]), &[])
    );
}
