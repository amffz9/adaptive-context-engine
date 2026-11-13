//! Tests for `ace_engine::ranking`. Expected scores and orders come from the Node build
//! (`node dist/cli.js search|locate|refs ... --json`) on the fixtures reproduced as in-memory
//! rows, plus the examples of `plans/rust-port/contracts/ranking.md`.

use SymbolKind::{Class, Constant, Function, Interface, Method, Namespace, Variable};
use ace_core::{FileIndex, ReferenceInfo, ReferenceKind, SymbolInfo, SymbolKind};
use ace_engine::ranking::{
    Intent, RankOptions, parse_search_intent, rank_files, rank_files_with_fallback,
    rank_references, rank_symbols, rank_symbols_with, score_file, score_symbol,
    trim_to_exact_matches,
};

// ── Row builders ──────────────────────────────────────────────────

#[derive(Clone)]
struct Sym {
    name: &'static str,
    kind: SymbolKind,
    line: u32,
    signature: &'static str,
    doc: Option<&'static str>,
    parent: Option<&'static str>,
    exported: bool,
}

fn s(name: &'static str, kind: SymbolKind, line: u32) -> Sym {
    Sym {
        name,
        kind,
        line,
        signature: "",
        doc: None,
        parent: None,
        exported: false,
    }
}

impl Sym {
    fn sig(mut self, signature: &'static str) -> Self {
        self.signature = signature;
        self
    }
    fn doc(mut self, doc: &'static str) -> Self {
        self.doc = Some(doc);
        self
    }
    fn parent(mut self, parent: &'static str) -> Self {
        self.parent = Some(parent);
        self
    }
    fn exported(mut self) -> Self {
        self.exported = true;
        self
    }
    fn build(&self) -> SymbolInfo {
        SymbolInfo {
            id: None,
            name: self.name.to_string(),
            kind: self.kind,
            line_start: self.line,
            line_end: self.line,
            doc_comment: self.doc.map(str::to_string),
            signature: if self.signature.is_empty() {
                self.name.to_string()
            } else {
                self.signature.to_string()
            },
            tokens: 1,
            signature_tokens: 1,
            children: vec![],
            exported: self.exported,
            parent: self.parent.map(str::to_string),
        }
    }
}

fn file(path: &str, symbols: &[Sym]) -> FileIndex {
    FileIndex {
        file_path: format!("/root/{path}"),
        relative_path: path.to_string(),
        file_hash: String::new(),
        total_tokens: 0,
        symbols: symbols.iter().map(Sym::build).collect(),
        imports: vec![],
        references: vec![],
        last_indexed: 0,
        parsed: true,
    }
}

fn opts() -> RankOptions {
    RankOptions {
        max: 1000,
        ..RankOptions::default()
    }
}

fn exact() -> RankOptions {
    RankOptions {
        exact: true,
        ..opts()
    }
}

fn from(path: &str) -> RankOptions {
    RankOptions {
        from: Some(path.to_string()),
        ..opts()
    }
}

/// `(path, name, score, reasons joined by +)`.
fn summary(results: &[ace_engine::ranking::SearchResult]) -> Vec<(String, String, i64, String)> {
    results
        .iter()
        .map(|r| {
            (
                r.relative_path.clone(),
                r.symbol.name.clone(),
                r.score,
                r.reasons.join("+"),
            )
        })
        .collect()
}

fn row(path: &str, name: &str, score: i64, reasons: &str) -> (String, String, i64, String) {
    (
        path.to_string(),
        name.to_string(),
        score,
        reasons.to_string(),
    )
}

// ── Intent ────────────────────────────────────────────────────────

fn intent(kinds: &[SymbolKind], name: &str, owner: Option<&str>) -> Option<Intent> {
    Some(Intent {
        kinds: kinds.to_vec(),
        name: name.to_string(),
        owner: owner.map(str::to_string),
    })
}

#[test]
fn intent_declaration_keywords() {
    assert_eq!(
        parse_search_intent("class Asset"),
        intent(&[Class], "Asset", None)
    );
    assert_eq!(
        parse_search_intent("  CLASS Asset  "),
        intent(&[Class], "Asset", None)
    );
    assert_eq!(
        parse_search_intent("function db_fetchAll"),
        intent(&[Function, Method], "db_fetchAll", None)
    );
    for keyword in ["func", "def", "fn"] {
        assert_eq!(
            parse_search_intent(&format!("{keyword} run")),
            intent(&[Function, Method], "run", None),
            "{keyword}"
        );
    }
    assert_eq!(
        parse_search_intent("const MAX"),
        intent(&[Constant, Variable], "MAX", None)
    );
    for (keyword, kind) in [
        ("interface", Interface),
        ("trait", SymbolKind::Trait),
        ("enum", SymbolKind::Enum),
        ("struct", SymbolKind::Struct),
        ("type", SymbolKind::Type),
        ("namespace", Namespace),
        ("method", Method),
    ] {
        assert_eq!(
            parse_search_intent(&format!("{keyword} Foo")),
            intent(&[kind], "Foo", None),
            "{keyword}"
        );
    }
}

#[test]
fn intent_modifiers_are_stripped_for_the_declaration_test_only() {
    assert_eq!(
        parse_search_intent("export default class Foo"),
        intent(&[Class], "Foo", None)
    );
    assert_eq!(
        parse_search_intent("Public  STATIC function run"),
        intent(&[Function, Method], "run", None)
    );
    // Modifiers alone, or a modifier that is not a keyword's partner, give no intent.
    assert_eq!(parse_search_intent("export Foo"), None);
    assert_eq!(parse_search_intent("static Foo"), None);
    // The text keeps its modifiers when no keyword follows, so it is not an identifier.
    assert_eq!(parse_search_intent("export default Foo"), None);
}

#[test]
fn intent_qualifiers() {
    assert_eq!(
        parse_search_intent("Component::Select"),
        intent(&[], "Select", Some("Component"))
    );
    assert_eq!(
        parse_search_intent("Component.Select"),
        intent(&[], "Select", Some("Component"))
    );
    assert_eq!(
        parse_search_intent("Component->Select"),
        intent(&[], "Select", Some("Component"))
    );
    assert_eq!(
        parse_search_intent("COC\\UI\\Component::Select"),
        intent(&[], "Select", Some("COC\\UI\\Component"))
    );
    assert_eq!(
        parse_search_intent("App\\Models\\Asset"),
        intent(&[], "Asset", Some("App\\Models"))
    );
    assert_eq!(parse_search_intent("a.b.c"), intent(&[], "c", Some("a.b")));
    // Greedy: the owner keeps every colon but the separator's two.
    assert_eq!(parse_search_intent("a:::b"), intent(&[], "b", Some("a:")));
    // Keyword and qualifier together.
    assert_eq!(
        parse_search_intent("method Widget::draw"),
        intent(&[Method], "draw", Some("Widget"))
    );
}

#[test]
fn intent_rejections() {
    for query in [
        "",
        "   ",
        "plain",
        "class",
        "class Foo Bar",
        "class 1abc",
        "Foo::",
        "::Foo",
        ".Foo",
        "Foo::1x",
        "Foo-Bar::x y",
        "foo bar",
        // Non-ASCII owner fails the owner-path test, so no owner is taken.
        "caf\u{E9}::x",
        // `.` in the oracle's regex does not match a line terminator.
        "Foo\nBar::x",
        // Unicode keyword letters are not `[a-z]`.
        "cl\u{E4}ss Foo",
    ] {
        assert_eq!(parse_search_intent(query), None, "{query:?}");
    }
}

#[test]
fn intent_uses_javascript_whitespace() {
    // U+FEFF is trimmed and U+00A0 separates; U+0085 is neither.
    assert_eq!(
        parse_search_intent("\u{FEFF}class\u{A0}Foo\u{FEFF}"),
        intent(&[Class], "Foo", None)
    );
    assert_eq!(parse_search_intent("class\u{85}Foo"), None);
    assert_eq!(
        parse_search_intent("class \u{2003}\tFoo"),
        intent(&[Class], "Foo", None)
    );
}

// ── score_symbol ──────────────────────────────────────────────────

fn score_one(
    path: &str,
    sym: &Sym,
    others: &[Sym],
    query: &str,
    owner: Option<&str>,
    options: &RankOptions,
) -> Option<(i64, String, bool)> {
    let built: Vec<SymbolInfo> = others.iter().map(Sym::build).collect();
    score_symbol(path, &sym.build(), &built, query, owner, options)
        .map(|scored| (scored.score, scored.reasons.join("+"), scored.name_match))
}

#[test]
fn exact_export_with_path_bias() {
    // Contract example: `draw --exact`, exported, same directory as `--from`: 1000 + 25 + 20*dirs.
    let draw = s("draw", Function, 1).exported();
    let options = RankOptions {
        exact: true,
        from: Some("src/ui".into()),
        ..opts()
    };
    assert_eq!(
        score_one("src/ui/w.ts", &draw, &[], "draw", None, &options),
        Some((1065, "exact-name+exported+path-bias".into(), true))
    );
    // Without --from there is no bias.
    assert_eq!(
        score_one("src/ui/w.ts", &draw, &[], "draw", None, &exact()),
        Some((1025, "exact-name+exported".into(), true))
    );
}

#[test]
fn exact_mode_drops_everything_but_exact_names() {
    let sym = s("drawAll", Function, 1);
    assert_eq!(score_one("a.ts", &sym, &[], "draw", None, &exact()), None);
    // Exact mode never looks at signature, docs or paths.
    let doc = s("other", Function, 1)
        .sig("function draw()")
        .doc("draw things");
    assert_eq!(
        score_one("draw.ts", &doc, &[], "draw", None, &exact()),
        None
    );
}

#[test]
fn name_reasons_and_their_scores() {
    let sym = s("Widget::draw", Method, 1);
    // Full name equal: exact-name. Last segment equal: exact-qualified-segment.
    assert_eq!(
        score_one("a.cpp", &sym, &[], "widget::DRAW", None, &opts()),
        Some((1000, "exact-name".into(), true))
    );
    assert_eq!(
        score_one("a.cpp", &sym, &[], "Draw", None, &opts()),
        Some((1000, "exact-qualified-segment".into(), true))
    );
    assert_eq!(
        score_one(
            "a.ts",
            &s("drawAll", Function, 1),
            &[],
            "draw",
            None,
            &opts()
        ),
        Some((900, "prefix-name".into(), true))
    );
    // Prefix of the last qualified segment counts too.
    assert_eq!(
        score_one("a.cpp", &sym, &[], "dra", None, &opts()),
        Some((900, "prefix-name".into(), true))
    );
    assert_eq!(
        score_one(
            "a.ts",
            &s("redraw", Function, 1),
            &[],
            "draw",
            None,
            &opts()
        ),
        Some((800, "substring-name".into(), true))
    );
}

#[test]
fn signature_doc_and_path_tokens() {
    // splitBatches, `src/db.php`: signature 700 + 5, two doc tokens at 15 (Node: 735).
    let split = s("splitBatches", Function, 5)
        .sig("function splitBatches($sql)")
        .doc("Split a script into statements.");
    assert_eq!(
        score_one("src/db.php", &split, &[], "split statement", None, &opts()),
        Some((735, "signature-token+doc-token".into(), false))
    );
    // A signature hit is not added once a name reason exists.
    let name_and_sig = s("rowStatus", Function, 1).sig("function rowStatus(row)");
    assert_eq!(
        score_one("src/rows.js", &name_and_sig, &[], "rowStat", None, &opts()),
        Some((900, "prefix-name".into(), true))
    );
    // Path tokens count 10 each.
    assert_eq!(
        score_one(
            "src/Asset.php",
            &s("search", Method, 6),
            &[],
            "asset",
            None,
            &opts()
        ),
        Some((10, "path-token".into(), false))
    );
}

#[test]
fn coverage_rule_for_name_less_matches() {
    // `alphaTwo` tokenises to [alpha, two]; one signature hit is not enough.
    let alpha = s("alphaOne", Function, 1)
        .sig("function alphaOne()")
        .exported();
    assert_eq!(
        score_one("widget.ts", &alpha, &[], "alphaTwo", None, &opts()),
        None
    );
    assert_eq!(
        score_one("widget.ts", &alpha, &[], "alphaOne", None, &opts()),
        Some((1025, "exact-name+exported".into(), true))
    );
    // `q run`: the short word `q` is not a word of `$query`, only `run` hits.
    let run = s("runQuery", Function, 2).sig("function runQuery($query)");
    assert_eq!(
        score_one("src/db.php", &run, &[], "q run", None, &opts()),
        None
    );
    // `$tQ` splits into `$t` and `q`; neither is a word of the signature.
    let paginate = s("pm_paginate", Function, 4)
        .sig("function pm_paginate($query, $bindings, $tiebreaker_column)")
        .doc("Paginate a query.");
    assert_eq!(
        score_one("src/pm.php", &paginate, &[], "$tQ", None, &opts()),
        None
    );
    // `query tracked` is two tokens: both must hit across signature, doc and path.
    let mark = s("markRow", Function, 7)
        .sig("function markRow($queryRow, $trackId)")
        .doc("Mark the query row as tracked.");
    assert_eq!(
        score_one("src/pm.php", &mark, &[], "query tracked", None, &opts()),
        Some((735, "signature-token+doc-token".into(), false))
    );
    // Three tokens need two unique hits, and one hit gives None.
    let one = s("zzz", Function, 1).sig("function zzz(alpha)");
    assert_eq!(
        score_one("a.ts", &one, &[], "alpha beta gamma", None, &opts()),
        None
    );
}

#[test]
fn owner_bonus_rules() {
    let select = s("Select", Method, 6).parent("Component");
    // Parent equals the last segment of the owner, case-insensitively.
    assert_eq!(
        score_one(
            "src/Component.php",
            &select,
            &[],
            "Select",
            Some("component"),
            &opts()
        ),
        Some((1500, "exact-name+owner".into(), true))
    );
    assert_eq!(
        score_one(
            "src/Picker.php",
            &select,
            &[],
            "Select",
            Some("Component"),
            &opts()
        ),
        Some((1500, "exact-name+owner".into(), true))
    );
    // `->` in the owner reads as `::`; the last segment is compared.
    assert_eq!(
        score_one(
            "a.php",
            &select,
            &[],
            "Select",
            Some("COC\\UI\\Component"),
            &opts()
        ),
        Some((1500, "exact-name+owner".into(), true))
    );
    assert_eq!(
        score_one(
            "a.php",
            &select,
            &[],
            "Select",
            Some("Component->X::Component"),
            &opts()
        ),
        Some((1500, "exact-name+owner".into(), true))
    );
    // A different owner gives nothing.
    assert_eq!(
        score_one("a.php", &select, &[], "Select", Some("Picker"), &opts()),
        Some((1000, "exact-name".into(), true))
    );
    // A C++ out-of-line definition carries its owner in its name.
    let draw = s("Widget::draw", Method, 1);
    assert_eq!(
        score_one("w.cpp", &draw, &[], "draw", Some("Widget"), &opts()),
        Some((1500, "exact-qualified-segment+owner".into(), true))
    );
    assert_eq!(
        score_one("w.cpp", &draw, &[], "draw", Some("Other"), &opts()),
        Some((1000, "exact-qualified-segment".into(), true))
    );
    // A parentless symbol matches the owner through a file-level namespace symbol.
    let asset = s("Asset", Class, 4);
    let namespace = s("App\\Models", Namespace, 2);
    assert_eq!(
        score_one(
            "src/Asset.php",
            &asset,
            std::slice::from_ref(&namespace),
            "Asset",
            Some("App\\Models"),
            &opts()
        ),
        Some((1510, "exact-name+path-token+owner".into(), true))
    );
    // But not when the symbol has a parent, or the namespace differs.
    assert_eq!(
        score_one(
            "src/Asset.php",
            &s("Asset", Class, 4).parent("Other"),
            std::slice::from_ref(&namespace),
            "Asset",
            Some("App\\Models"),
            &opts()
        ),
        Some((1010, "exact-name+path-token".into(), true))
    );
    assert_eq!(
        score_one(
            "src/Asset.php",
            &asset,
            &[namespace],
            "Asset",
            Some("App"),
            &opts()
        ),
        Some((1010, "exact-name+path-token".into(), true))
    );
}

// ── rank_symbols ──────────────────────────────────────────────────

fn component_files() -> Vec<FileIndex> {
    vec![
        file(
            "src/Component.php",
            &[
                s("COC\\UI", Namespace, 2),
                s("Component", Class, 4),
                s("Select", Method, 6)
                    .sig("public static function Select(string $name, array $options): string")
                    .parent("Component"),
                s("Field", Method, 7)
                    .sig("public static function Field(string $name): string")
                    .parent("Component"),
            ],
        ),
        file(
            "src/Picker.php",
            &[
                s("Picker", Class, 2),
                s("Select", Method, 4)
                    .sig("public static function Select(): string")
                    .parent("Picker"),
            ],
        ),
        file(
            "src/search.js",
            &[s("markSelected", Function, 2)
                .sig("export function markSelected(id)")
                .doc("Marks the selected row and keeps the selection in the component state.")
                .exported()],
        ),
    ]
}

#[test]
fn qualified_names_rank_the_owners_member_first() {
    // Node: Component.php:Select 1500 exact-name+owner, Picker 1000, search.js 840.
    let expected = vec![
        row("src/Component.php", "Select", 1500, "exact-name+owner"),
        row("src/Picker.php", "Select", 1000, "exact-name"),
        row(
            "src/search.js",
            "markSelected",
            840,
            "substring-name+doc-token+exported",
        ),
    ];
    for query in [
        "Component::Select",
        "Component.Select",
        "Component->Select",
        "COC\\UI\\Component::Select",
    ] {
        let results = rank_symbols(&component_files(), query, &opts());
        assert_eq!(summary(&results), expected, "{query}");
        assert!(results.iter().all(|r| r.name_match), "{query}");
    }
}

#[test]
fn plain_query_has_no_owner_bonus() {
    let results = rank_symbols(&component_files(), "select", &opts());
    // Equal scores: name length, then path.
    assert_eq!(
        summary(&results),
        vec![
            row("src/Component.php", "Select", 1000, "exact-name"),
            row("src/Picker.php", "Select", 1000, "exact-name"),
            row(
                "src/search.js",
                "markSelected",
                840,
                "substring-name+doc-token+exported"
            ),
        ]
    );
}

fn asset_files() -> Vec<FileIndex> {
    vec![
        file(
            "src/Asset.php",
            &[
                s("App\\Models", Namespace, 2),
                s("Asset", Class, 4),
                s("search", Method, 6)
                    .sig("public static function search(): array")
                    .parent("Asset"),
            ],
        ),
        file(
            "src/assets.js",
            &[s("assetList", Function, 2)
                .sig("export function assetList()")
                .doc("List each asset class.")
                .exported()],
        ),
        file("src/DBMethods.php", &[s("DBMethods", SymbolKind::Trait, 2)]),
    ]
}

#[test]
fn declaration_keyword_filters_by_kind() {
    let results = rank_symbols(&asset_files(), "class Asset", &opts());
    assert_eq!(
        summary(&results),
        vec![row("src/Asset.php", "Asset", 1010, "exact-name+path-token")]
    );
    assert!(results.iter().all(|r| r.symbol.kind == Class));
}

#[test]
fn namespace_qualified_query_uses_the_namespace_symbol_as_owner() {
    // Node (`App\Models\Asset`): the namespace symbol itself also gets the bonus through its path.
    let results = rank_symbols(&asset_files(), "App\\Models\\Asset", &opts());
    assert_eq!(
        summary(&results),
        vec![
            row(
                "src/Asset.php",
                "Asset",
                1510,
                "exact-name+path-token+owner"
            ),
            row(
                "src/assets.js",
                "assetList",
                950,
                "prefix-name+doc-token+path-token+exported"
            ),
            row("src/Asset.php", "App\\Models", 510, "path-token+owner"),
            row("src/Asset.php", "search", 10, "path-token"),
        ]
    );
}

#[test]
fn plain_search_orders_by_score_then_name_length_then_path_then_line() {
    let results = rank_symbols(&asset_files(), "asset", &opts());
    assert_eq!(
        summary(&results),
        vec![
            row("src/Asset.php", "Asset", 1010, "exact-name+path-token"),
            row(
                "src/assets.js",
                "assetList",
                950,
                "prefix-name+doc-token+path-token+exported"
            ),
            row("src/Asset.php", "search", 10, "path-token"),
            row("src/Asset.php", "App\\Models", 10, "path-token"),
        ]
    );
}

#[test]
fn ties_in_name_length_path_and_line_keep_insertion_order() {
    // Same score, same name length, same path, same line: file order, then symbol order.
    let files = vec![file(
        "a.ts",
        &[
            s("foo", Function, 1).exported(),
            s("Foo", Method, 1).exported(),
            s("fOO", Variable, 1).exported(),
        ],
    )];
    let results = rank_symbols(&files, "foo", &opts());
    let kinds: Vec<SymbolKind> = results.iter().map(|r| r.symbol.kind).collect();
    assert_eq!(kinds, vec![Function, Method, Variable]);
    // Line start breaks the tie before insertion order does.
    let files = vec![file(
        "a.ts",
        &[
            s("foo", Function, 9).exported(),
            s("Foo", Method, 3).exported(),
        ],
    )];
    let results = rank_symbols(&files, "foo", &opts());
    let lines: Vec<u32> = results.iter().map(|r| r.symbol.line_start).collect();
    assert_eq!(lines, vec![3, 9]);
}

#[test]
fn path_breaks_ties_by_code_point_and_name_length_is_utf16() {
    let files = vec![
        file("b.ts", &[s("foo", Function, 1)]),
        file("B.ts", &[s("foo", Function, 1)]),
        file("a.ts", &[s("foo", Function, 1)]),
    ];
    let results = rank_symbols(&files, "foo", &opts());
    let paths: Vec<&str> = results.iter().map(|r| r.relative_path.as_str()).collect();
    assert_eq!(paths, vec!["B.ts", "a.ts", "b.ts"]);

    // An astral character counts as two UTF-16 units: `fo\u{1F600}` is 4 long, `foo` 3, so `foo`
    // ranks before it although both have three characters.
    let files = vec![file(
        "x.ts",
        &[
            s("fo\u{1F600}", Function, 1),
            s("foo", Function, 2),
            s("fo", Function, 3),
        ],
    )];
    let results = rank_symbols(&files, "fo", &opts());
    let names: Vec<&str> = results.iter().map(|r| r.symbol.name.as_str()).collect();
    assert_eq!(names, vec!["fo", "foo", "fo\u{1F600}"]);
}

#[test]
fn kinds_filter_and_max_truncation() {
    let files = asset_files();
    let only_methods = RankOptions {
        kinds: vec![Method],
        ..opts()
    };
    let results = rank_symbols(&files, "asset", &only_methods);
    assert_eq!(
        summary(&results),
        vec![row("src/Asset.php", "search", 10, "path-token")]
    );

    let two = RankOptions { max: 2, ..opts() };
    assert_eq!(rank_symbols(&files, "asset", &two).len(), 2);
    let none = RankOptions { max: 0, ..opts() };
    assert!(rank_symbols(&files, "asset", &none).is_empty());
}

#[test]
fn intent_kind_filter_is_intersected_with_kinds_option() {
    let files = asset_files();
    // `class Asset` with `--kinds method`: the intersection is empty, so the intent pass is
    // skipped and the plain query `class Asset` runs with the method filter.
    let methods = RankOptions {
        kinds: vec![Method],
        ..opts()
    };
    let results = rank_symbols(&files, "class Asset", &methods);
    assert!(results.iter().all(|r| r.symbol.kind == Method));
    // `class Asset` with `--kinds class,method` keeps `class`.
    let both = RankOptions {
        kinds: vec![Class, Method],
        ..opts()
    };
    let results = rank_symbols(&files, "class Asset", &both);
    assert_eq!(
        summary(&results),
        vec![row("src/Asset.php", "Asset", 1010, "exact-name+path-token")]
    );
}

#[test]
fn intent_falls_back_to_the_plain_query_without_an_exact_hit() {
    let files = vec![file(
        "src/dialog.js",
        &[s("openDialog", Function, 1)
            .sig("export function openDialog()")
            .exported()],
    )];
    // `function openDialo` finds no exact name for `openDialo`, so the whole query is ranked.
    let results = rank_symbols(&files, "function openDialo", &opts());
    // Tokens [function, open, dialo]: signature hit `function`, `open`; needs two. Node ranks
    // openDialog first.
    assert_eq!(
        results.first().map(|r| r.symbol.name.as_str()),
        Some("openDialog")
    );
    // The intent pass alone would have been prefix-name 900; the fallback has no name reason.
    assert!(results.iter().all(|r| !r.name_match));
}

#[test]
fn rank_symbols_with_loads_candidates_per_pass() {
    let files = component_files();
    let mut asked: Vec<String> = Vec::new();
    let mut load = |q: &str| -> Result<Vec<FileIndex>, ()> {
        asked.push(q.to_string());
        Ok(files.clone())
    };
    let results = rank_symbols_with(&mut load, "Component::Select", &opts());
    assert_eq!(results.map(|r| r.len()), Ok(3));
    // The exact intent hit ends the search: one load, for the intent name.
    assert_eq!(asked, vec!["Select".to_string()]);

    asked.clear();
    let mut load = |q: &str| -> Result<Vec<FileIndex>, ()> {
        asked.push(q.to_string());
        Ok(files.clone())
    };
    let _ = rank_symbols_with(&mut load, "Component::Sel", &opts());
    assert_eq!(asked, vec!["Sel".to_string(), "Component::Sel".to_string()]);

    // Loader errors propagate.
    let mut failing = |_: &str| -> Result<Vec<FileIndex>, &'static str> { Err("boom") };
    assert_eq!(
        rank_symbols_with(&mut failing, "x", &opts()).map(|r| r.len()),
        Err("boom")
    );
}

#[test]
fn name_match_follows_the_name_reasons() {
    let files = vec![file(
        "src/pm.php",
        &[s("markRow", Function, 7)
            .sig("function markRow($queryRow, $trackId)")
            .doc("Mark the query row as tracked.")],
    )];
    let results = rank_symbols(&files, "query tracked", &opts());
    assert_eq!(results.len(), 1);
    assert!(!results[0].name_match);
    let results = rank_symbols(&files, "markRo", &opts());
    assert!(results[0].name_match);
}

#[test]
fn exact_search_with_from_adds_the_path_bias() {
    // Node: `search Asset --exact --from src` gives Asset 1020 exact-name+path-bias.
    let results = rank_symbols(
        &asset_files(),
        "Asset",
        &RankOptions {
            exact: true,
            from: Some("src".into()),
            ..opts()
        },
    );
    assert_eq!(
        summary(&results),
        vec![row("src/Asset.php", "Asset", 1020, "exact-name+path-bias")]
    );
}

#[test]
fn path_only_matches_use_all_symbols_in_the_file() {
    // Node: `search src` scores every symbol in the matching files by path token alone.
    let files = vec![
        file(
            "src/widget.ts",
            &[
                s("alphaOne", Function, 1).exported(),
                s("alphaFinal", Function, 2).exported(),
            ],
        ),
        file("src/assets.js", &[s("assetList", Function, 2).exported()]),
        file(
            "src/db.php",
            &[s("runQuery", Function, 2), s("splitBatches", Function, 5)],
        ),
    ];
    let results = rank_symbols(&files, "src", &opts());
    assert_eq!(
        summary(&results),
        vec![
            row("src/widget.ts", "alphaOne", 35, "path-token+exported"),
            row("src/assets.js", "assetList", 35, "path-token+exported"),
            row("src/widget.ts", "alphaFinal", 35, "path-token+exported"),
            row("src/db.php", "runQuery", 10, "path-token"),
            row("src/db.php", "splitBatches", 10, "path-token"),
        ]
    );
}

// ── Locate ────────────────────────────────────────────────────────

fn locate_paths() -> Vec<String> {
    [
        "src/Asset.ts",
        "src/asset.test.ts",
        "src/ui/Asset.tsx",
        "src/ui/button.ts",
        "src/lib/assets.ts",
        "src/lib/util.ts",
        "docs/asset-notes.ts",
    ]
    .iter()
    .map(|p| p.to_string())
    .collect()
}

fn located(query: &str, options: &RankOptions) -> Vec<(String, i64, String)> {
    rank_files(&locate_paths(), query, options)
        .into_iter()
        .map(|r| (r.relative_path, r.score, r.reasons.join("+")))
        .collect()
}

fn lrow(path: &str, score: i64, reasons: &str) -> (String, i64, String) {
    (path.to_string(), score, reasons.to_string())
}

#[test]
fn locate_exact_basename_has_no_token_scores() {
    // Contract example: `src/Asset.ts` vs `asset.ts` is `exact-basename` 1000 (+ bias).
    let scored = score_file("src/Asset.ts", "asset.ts", &opts());
    assert_eq!(
        scored.map(|s| (s.score, s.reasons)),
        Some((1000, vec!["exact-basename".to_string()]))
    );
    let scored = score_file("src/Asset.ts", "asset.ts", &from("src"));
    assert_eq!(
        scored.map(|s| (s.score, s.reasons)),
        Some((
            1025,
            vec!["exact-basename".to_string(), "path-bias".to_string()]
        ))
    );
}

#[test]
fn locate_exact_path_and_exact_flag() {
    let scored = score_file("src/ui/Asset.tsx", "SRC\\ui\\asset.tsx", &opts());
    assert_eq!(scored.map(|s| s.score), Some(1200));
    assert_eq!(score_file("src/Asset.ts", "asset", &exact()), None);
    assert_eq!(
        score_file("src/Asset.ts", "asset.ts", &exact()).map(|s| s.score),
        Some(1000)
    );
    assert_eq!(
        score_file("src/ui/Asset.tsx", "asset.ts", &exact()),
        None,
        "exact needs the whole basename"
    );
}

#[test]
fn locate_orders_like_node() {
    // Node: `locate asset.ts`.
    assert_eq!(
        located("asset.ts", &opts()),
        vec![
            lrow("src/Asset.ts", 1000, "exact-basename"),
            lrow(
                "src/ui/Asset.tsx",
                985,
                "prefix-basename+basename-token+segment-token+path-token"
            ),
            lrow(
                "src/asset.test.ts",
                135,
                "basename-token+segment-token+path-token"
            ),
            lrow(
                "src/lib/assets.ts",
                135,
                "basename-token+segment-token+path-token"
            ),
            lrow(
                "docs/asset-notes.ts",
                135,
                "basename-token+segment-token+path-token"
            ),
        ]
    );
}

#[test]
fn locate_prefix_basename_ties_sort_by_path_length() {
    // Node: `locate asset`: all 985; shorter paths first, then code point.
    let results = located("asset", &opts());
    let order: Vec<&str> = results.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        order,
        vec![
            "src/Asset.ts",
            "src/ui/Asset.tsx",
            "src/asset.test.ts",
            "src/lib/assets.ts",
            "docs/asset-notes.ts"
        ]
    );
    assert!(results.iter().all(|r| r.1 == 985));
}

#[test]
fn locate_path_prefix_and_segments() {
    // Node: `locate src/ui`.
    assert_eq!(
        located("src/ui", &opts()),
        vec![
            lrow(
                "src/ui/Asset.tsx",
                1010,
                "prefix-path+segment-token+path-token"
            ),
            lrow(
                "src/ui/button.ts",
                1010,
                "prefix-path+segment-token+path-token"
            ),
            lrow("src/Asset.ts", 55, "segment-token+path-token"),
            lrow("src/lib/util.ts", 55, "segment-token+path-token"),
            lrow("src/asset.test.ts", 55, "segment-token+path-token"),
            lrow("src/lib/assets.ts", 55, "segment-token+path-token"),
        ]
    );
}

#[test]
fn locate_extension_tokens_are_dropped_from_multi_token_queries() {
    // Node: `locate "asset ts"` ignores `ts`: 80+40+15 per file; `tsx` is not an extension token
    // of the query so `ui button` keeps both words.
    let results = located("asset ts", &opts());
    assert!(results.iter().all(|r| r.1 == 135));
    assert_eq!(results.len(), 5);
    assert_eq!(
        located("ui button", &opts()),
        vec![
            lrow(
                "src/ui/button.ts",
                190,
                "basename-token+segment-token+path-token"
            ),
            lrow("src/ui/Asset.tsx", 55, "segment-token+path-token"),
        ]
    );
    // A query made only of extension tokens keeps them.
    assert!(score_file("src/a.ts", "ts", &opts()).is_some());
}

#[test]
fn locate_from_adds_25_per_shared_directory() {
    // Node: `locate asset --from src/ui`.
    let results = located("asset", &from("src/ui"));
    assert_eq!(
        results,
        vec![
            lrow(
                "src/ui/Asset.tsx",
                1035,
                "prefix-basename+basename-token+segment-token+path-token+path-bias"
            ),
            lrow(
                "src/Asset.ts",
                1010,
                "prefix-basename+basename-token+segment-token+path-token+path-bias"
            ),
            lrow(
                "src/asset.test.ts",
                1010,
                "prefix-basename+basename-token+segment-token+path-token+path-bias"
            ),
            lrow(
                "src/lib/assets.ts",
                1010,
                "prefix-basename+basename-token+segment-token+path-token+path-bias"
            ),
            lrow(
                "docs/asset-notes.ts",
                985,
                "prefix-basename+basename-token+segment-token+path-token"
            ),
        ]
    );
}

#[test]
fn locate_exact_and_no_match() {
    assert_eq!(
        located("Asset.ts", &exact()),
        vec![lrow("src/Asset.ts", 1000, "exact-basename")]
    );
    assert!(located("zzz", &opts()).is_empty());
    assert_eq!(
        located("src/ui/asset.tsx", &opts())[0],
        lrow("src/ui/Asset.tsx", 1200, "exact-path")
    );
}

#[test]
fn locate_substring_scores() {
    assert_eq!(
        score_file("src/MyAsset.ts", "asset", &opts()).map(|s| (s.score, s.reasons)),
        Some((
            775 + 80 + 40 + 15,
            vec![
                "substring-basename".to_string(),
                "basename-token".to_string(),
                "segment-token".to_string(),
                "path-token".to_string()
            ]
        ))
    );
    // Substring of the path across a separator: 700 + basename `x` 80 + segments `set`, `x` 80
    // + path tokens 30.
    assert_eq!(
        score_file("lib/asset/x.ts", "set/x", &opts()).map(|s| s.score),
        Some(890)
    );
    assert_eq!(
        score_file("lib/asset/x.ts", "set/x", &opts()).map(|s| s.reasons[0].clone()),
        Some("substring-path".to_string())
    );
    assert_eq!(score_file("a.ts", "zzz", &opts()), None);
}

#[test]
fn locate_max_and_fallback() {
    let two = RankOptions { max: 2, ..opts() };
    assert_eq!(rank_files(&locate_paths(), "asset", &two).len(), 2);

    // Candidates that score nothing fall back to the wider list, unless the search is exact.
    let narrow = vec!["src/lib/util.ts".to_string()];
    let mut calls = 0;
    let results = rank_files_with_fallback(
        &narrow,
        &mut || {
            calls += 1;
            locate_paths()
        },
        "asset",
        &opts(),
    );
    assert_eq!(calls, 1);
    assert_eq!(results.len(), 5);
    let mut calls = 0;
    let results = rank_files_with_fallback(
        &narrow,
        &mut || {
            calls += 1;
            locate_paths()
        },
        "asset.ts",
        &exact(),
    );
    assert_eq!(calls, 0);
    assert!(results.is_empty());
    // A scored candidate list never calls the fallback.
    let mut calls = 0;
    let results = rank_files_with_fallback(
        &locate_paths(),
        &mut || {
            calls += 1;
            Vec::new()
        },
        "asset",
        &opts(),
    );
    assert_eq!(calls, 0);
    assert_eq!(results.len(), 5);
}

// ── References ────────────────────────────────────────────────────

fn reference(kind: ReferenceKind, name: &str, line: u32, column: u32) -> ReferenceInfo {
    ReferenceInfo {
        kind,
        name: name.to_string(),
        line,
        column,
        source: None,
        context_symbol: None,
    }
}

fn with_source(mut r: ReferenceInfo, source: &str) -> ReferenceInfo {
    r.source = Some(source.to_string());
    r
}

fn with_context(mut r: ReferenceInfo, context: &str) -> ReferenceInfo {
    r.context_symbol = Some(context.to_string());
    r
}

#[test]
fn import_rows_at_the_same_position_order_by_name() {
    // `import zed from "./zed"` gives two import rows at 1:8: `zed` (by name) and `default`
    // (only through its source). Node (refs-order test): default before zed.
    let refs = vec![
        (
            1,
            "p/a.ts".to_string(),
            with_source(reference(ReferenceKind::Import, "zed", 1, 8), "./zed"),
        ),
        (
            2,
            "p/a.ts".to_string(),
            with_source(reference(ReferenceKind::Import, "default", 1, 8), "./zed"),
        ),
        (
            3,
            "p/a.ts".to_string(),
            reference(ReferenceKind::Usage, "zed", 2, 1),
        ),
    ];
    let grouped = rank_references(&[], &refs, "zed", &opts());
    let imports: Vec<(&str, u32, u32, &str)> = grouped
        .imports
        .iter()
        .map(|e| {
            (
                e.relative_path.as_str(),
                e.reference.line,
                e.reference.column,
                e.reference.name.as_str(),
            )
        })
        .collect();
    assert_eq!(
        imports,
        vec![("p/a.ts", 1, 8, "default"), ("p/a.ts", 1, 8, "zed")]
    );
    assert_eq!(grouped.usages.len(), 1);
    // Scores: `default` matches only by source, so it scores 0 plus the (absent) bias.
    assert_eq!(grouped.imports[0].score, 0);
    assert_eq!(grouped.imports[1].score, 100);
    // The reverse input order gives the same output.
    let mut reversed = refs.clone();
    reversed.reverse();
    assert_eq!(rank_references(&[], &reversed, "zed", &opts()), grouped);
}

#[test]
fn reference_ties_break_by_kind_name_source_then_context() {
    let at = |id: i64, r: ReferenceInfo| (id, "a.ts".to_string(), r);
    let refs = vec![
        at(
            1,
            with_context(
                with_source(reference(ReferenceKind::Usage, "x", 1, 1), "s2"),
                "c1",
            ),
        ),
        at(
            2,
            with_context(
                with_source(reference(ReferenceKind::Usage, "x", 1, 1), "s1"),
                "c2",
            ),
        ),
        at(
            3,
            with_context(
                with_source(reference(ReferenceKind::Usage, "x", 1, 1), "s1"),
                "c1",
            ),
        ),
        at(4, reference(ReferenceKind::Usage, "x", 1, 1)),
        at(5, reference(ReferenceKind::Usage, "X", 1, 1)),
    ];
    let grouped = rank_references(&[], &refs, "x", &opts());
    let ids: Vec<(String, Option<String>, Option<String>)> = grouped
        .usages
        .iter()
        .map(|e| {
            (
                e.reference.name.clone(),
                e.reference.source.clone(),
                e.reference.context_symbol.clone(),
            )
        })
        .collect();
    let s = |v: &str| Some(v.to_string());
    assert_eq!(
        ids,
        vec![
            ("X".to_string(), None, None),
            ("x".to_string(), None, None),
            ("x".to_string(), s("s1"), s("c1")),
            ("x".to_string(), s("s1"), s("c2")),
            ("x".to_string(), s("s2"), s("c1")),
        ]
    );
}

#[test]
fn references_are_ordered_by_path_line_and_column_not_score() {
    let refs = vec![
        (
            1,
            "b.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 1, 1),
        ),
        (
            2,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "drawAll", 9, 1),
        ),
        (
            3,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 9, 5),
        ),
        (
            4,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 2, 7),
        ),
        (
            5,
            "B.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 1, 1),
        ),
    ];
    let grouped = rank_references(&[], &refs, "draw", &opts());
    let order: Vec<i64> = grouped
        .usages
        .iter()
        .map(|e| {
            match (
                e.relative_path.as_str(),
                e.reference.line,
                e.reference.column,
            ) {
                ("B.ts", 1, 1) => 5,
                ("a.ts", 2, 7) => 4,
                ("a.ts", 9, 1) => 2,
                ("a.ts", 9, 5) => 3,
                ("b.ts", 1, 1) => 1,
                other => panic!("{other:?}"),
            }
        })
        .collect();
    assert_eq!(order, vec![5, 4, 2, 3, 1]);
}

#[test]
fn reference_scores() {
    let refs = vec![
        (
            1,
            "src/ui/a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 1, 1),
        ),
        (
            2,
            "src/ui/a.ts".to_string(),
            reference(ReferenceKind::Usage, "drawAll", 2, 1),
        ),
        (
            3,
            "src/ui/a.ts".to_string(),
            reference(ReferenceKind::Usage, "redraw", 3, 1),
        ),
        (
            4,
            "src/ui/a.ts".to_string(),
            reference(ReferenceKind::Member, "Widget::draw", 4, 1),
        ),
        (
            5,
            "lib/a.ts".to_string(),
            reference(ReferenceKind::Export, "DRAW", 5, 1),
        ),
    ];
    let grouped = rank_references(&[], &refs, "draw", &from("src/ui"));
    let scores: Vec<i64> = grouped.usages.iter().map(|e| e.score).collect();
    // exact 100 + 2*10, prefix 80 + 20, substring 60 + 20.
    assert_eq!(scores, vec![120, 100, 80]);
    assert_eq!(
        grouped.members[0].score, 120,
        "last qualified segment is exact"
    );
    assert_eq!(grouped.exports[0].score, 100);
    // Integer scores.
    let none = rank_references(&[], &refs, "draw", &opts());
    assert_eq!(
        none.usages.iter().map(|e| e.score).collect::<Vec<_>>(),
        vec![100, 80, 60]
    );
}

#[test]
fn reference_filtering_groups_and_exact_mode() {
    let refs = vec![
        (
            1,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 1, 1),
        ),
        (
            2,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "drawAll", 2, 1),
        ),
        (
            3,
            "a.ts".to_string(),
            with_source(reference(ReferenceKind::Import, "thing", 3, 1), "./Draw"),
        ),
        (
            4,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "other", 4, 1),
        ),
        // Same row seen again through the source query: merged by row id.
        (
            1,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 1, 1),
        ),
        (
            6,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "Widget.draw", 6, 1),
        ),
    ];
    let grouped = rank_references(&[], &refs, "draw", &opts());
    assert_eq!(grouped.usages.len(), 3);
    assert_eq!(grouped.imports.len(), 1, "matched through its source");
    assert!(grouped.exports.is_empty() && grouped.members.is_empty());

    // --exact keeps names equal to the query (full or last segment); the source still matches.
    let strict = rank_references(&[], &refs, "draw", &exact());
    let names: Vec<&str> = strict
        .usages
        .iter()
        .map(|e| e.reference.name.as_str())
        .collect();
    assert_eq!(names, vec!["draw", "Widget.draw"]);
    assert_eq!(strict.imports.len(), 1);
}

#[test]
fn definitions_filter_and_order() {
    let sym = |name: &'static str, line: u32| s(name, Function, line).build();
    let symbols = vec![
        ("b.ts".to_string(), sym("draw", 3)),
        ("a.ts".to_string(), sym("drawAll", 9)),
        ("a.ts".to_string(), sym("draw", 2)),
        ("a.ts".to_string(), sym("zzz", 1)),
        ("a.ts".to_string(), sym("Widget::draw", 2)),
    ];
    let grouped = rank_references(&symbols, &[], "draw", &opts());
    let order: Vec<(&str, &str)> = grouped
        .definitions
        .iter()
        .map(|d| (d.relative_path.as_str(), d.symbol.name.as_str()))
        .collect();
    // Ties on path and line keep the per-file order (`draw` before `Widget::draw`).
    assert_eq!(
        order,
        vec![
            ("a.ts", "draw"),
            ("a.ts", "Widget::draw"),
            ("a.ts", "drawAll"),
            ("b.ts", "draw")
        ]
    );
    let strict = rank_references(&symbols, &[], "draw", &exact());
    assert_eq!(strict.definitions.len(), 3);
}

#[test]
fn reference_options_max_and_kinds_are_ignored() {
    let refs = vec![
        (
            1,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 1, 1),
        ),
        (
            2,
            "a.ts".to_string(),
            reference(ReferenceKind::Usage, "draw", 2, 1),
        ),
    ];
    let options = RankOptions {
        max: 1,
        kinds: vec![Class],
        ..opts()
    };
    assert_eq!(
        rank_references(&[], &refs, "draw", &options).usages.len(),
        2
    );
}

// ── S1: exact-name hits hide weak matches ─────────────────────────

fn s1_files() -> Vec<FileIndex> {
    vec![file(
        "src/env.ts",
        &[
            s("CommandEnvelope", Interface, 1).exported(),
            s("commandOutcome", Function, 2).sig("commandOutcome(x: CommandEnvelope): string"),
            s("CommandEnvelopeBuilder", Class, 3),
            s("maxPositionals", Function, 4).sig("maxPositionals(command: string): number"),
            s("wrap", Function, 5).sig("wrap(): CommandEnvelope"),
        ],
    )]
}

#[test]
fn s1_keeps_the_exact_hit_and_drops_token_and_prefix_matches() {
    let mut results = rank_symbols(&s1_files(), "CommandEnvelope", &opts());
    let full = results.len();
    assert!(full >= 3, "{results:?}");
    let dropped = trim_to_exact_matches(&mut results);
    assert_eq!(dropped, full - 1);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].symbol.name, "CommandEnvelope");
}

#[test]
fn s1_keeps_every_exact_variant_and_changes_nothing_without_one() {
    let files = vec![
        file("a/x.ts", &[s("run", Function, 1)]),
        file("b/x.ts", &[s("Run", Function, 1).exported()]),
        file("c/y.ts", &[s("runner", Function, 1)]),
    ];
    let mut results = rank_symbols(&files, "run", &opts());
    trim_to_exact_matches(&mut results);
    let names: Vec<&str> = results.iter().map(|r| r.symbol.name.as_str()).collect();
    assert_eq!(names, ["Run", "run"]);

    let mut none = rank_symbols(&files, "runn", &opts());
    let before = none.clone();
    assert_eq!(trim_to_exact_matches(&mut none), 0);
    assert_eq!(none, before);
    assert_eq!(trim_to_exact_matches(&mut Vec::new()), 0);
}
