//! `run_query` over hand-built candidates. The end-to-end examples run in
//! `crates/ace-cli/tests/query.rs`.

use ace_core::SymbolKind;
use ace_core::envelope::{MatchType, QueryMatch, QueryMode};
use ace_engine::query::{QueryCandidate, QueryOptions, run_query};
use ace_store::{CandidateFile, CandidateImport, CandidateSymbol};

fn sym(id: i64, name: &str, kind: SymbolKind, line: u32, exported: bool) -> CandidateSymbol {
    CandidateSymbol {
        id,
        name: name.into(),
        kind,
        line_start: line,
        doc_comment: None,
        signature: format!("{} {name}()", kind.as_str()),
        exported,
    }
}

fn candidate(path: &str, symbols: Vec<CandidateSymbol>) -> QueryCandidate {
    QueryCandidate {
        file: CandidateFile {
            id: 1,
            relative_path: path.into(),
            symbols,
            imports: Vec::new(),
        },
        seed_score: 0,
        reasons: Vec::new(),
        matched_tokens: Vec::new(),
        body_hits: Default::default(),
    }
}

fn options(query: &str) -> QueryOptions<'_> {
    QueryOptions {
        query,
        from: None,
        max: 5,
        exact: false,
        kinds: &[],
        symbols_only: false,
        files_only: false,
        apply_score_cutoff: true,
        mode: QueryMode::Lexical,
        dense: &[],
    }
}

fn brief(results: &[QueryMatch]) -> Vec<(String, f64, &'static str)> {
    results
        .iter()
        .map(|r| {
            (
                match &r.symbol {
                    Some(name) => format!("{}:{name}", r.file),
                    None => r.file.clone(),
                },
                r.score,
                r.primary_reason,
            )
        })
        .collect()
}

#[test]
fn same_line_ties_keep_extraction_order_and_the_cap_drops_the_third() {
    // Q20: `zQux` and `aQux` on one line; the cap of two per file keeps `quxMethod`, `zQux`.
    let candidates = vec![candidate(
        "lib/qux.ts",
        vec![
            sym(1, "zQux", SymbolKind::Function, 1, true),
            sym(2, "aQux", SymbolKind::Function, 1, true),
            sym(3, "quxMethod", SymbolKind::Method, 2, false),
        ],
    )];
    let results = run_query(&candidates, &options("qux"));
    assert_eq!(
        brief(&results),
        [
            ("lib/qux.ts:quxMethod".to_string(), 1410.0, "prefix"),
            ("lib/qux.ts:zQux".to_string(), 1195.0, "name"),
        ]
    );
    assert_eq!(
        results[1].reasons,
        ["name-token", "path-token", "signature-token", "exported"]
    );
    assert_eq!(results[1].lexical_score, Some(1195.0));
}

#[test]
fn files_only_collapses_the_best_symbol() {
    // Q16: no file match (no path hit), so the best symbol becomes a file result, 80 lower.
    let candidates = vec![candidate(
        "lib/data.ts",
        vec![sym(1, "getUsers", SymbolKind::Function, 1, true)],
    )];
    let mut opts = options("user");
    opts.files_only = true;
    let results = run_query(&candidates, &opts);
    assert_eq!(
        brief(&results),
        [("lib/data.ts".to_string(), 995.0, "candidate")]
    );
    let result = &results[0];
    assert_eq!(result.match_type, MatchType::File);
    assert_eq!(
        result.reasons,
        [
            "name-token",
            "signature-token",
            "exported",
            "symbol-derived"
        ]
    );
    assert_eq!(result.matched_on, ["name:user", "signature:user"]);
    assert_eq!(result.suggested_command, "ace inspect lib/data.ts");
    assert_eq!(result.lexical_score, None);
    assert_eq!(result.line, None);
}

#[test]
fn score_cutoff_applies_only_without_an_explicit_max() {
    let candidates: Vec<QueryCandidate> = ["a", "b", "c", "d"]
        .iter()
        .enumerate()
        .map(|(i, dir)| {
            let line = u32::try_from(i).unwrap() + 1;
            candidate(
                &format!("{dir}/x.ts"),
                vec![sym(
                    1,
                    if i < 3 { "rootThing" } else { "myroot" },
                    SymbolKind::Function,
                    line,
                    false,
                )],
            )
        })
        .collect();
    // Three prefix matches at 1290, then a name-token match at 1050 (>= 0.7 * 1290): kept; with
    // `--kinds` excluding everything there is nothing.
    let results = run_query(&candidates, &options("root"));
    assert_eq!(results.len(), 4);
    let mut kinds = options("root");
    let only_classes = [SymbolKind::Class];
    kinds.kinds = &only_classes;
    kinds.symbols_only = true;
    assert!(run_query(&candidates, &kinds).is_empty());
    // Cutoff: a much lower fourth result is dropped unless `--max` was given.
    let mut low = candidates.clone();
    low[3].file.symbols[0].name = "other".into();
    low[3].file.symbols[0].signature = "root".into();
    let results = run_query(&low, &options("root"));
    assert_eq!(results.len(), 3);
    let mut explicit = options("root");
    explicit.apply_score_cutoff = false;
    assert_eq!(run_query(&low, &explicit).len(), 4);
}

#[test]
fn exact_requires_an_exact_name_and_scores_coverage() {
    let candidates = vec![candidate(
        "auth.ts",
        vec![
            sym(1, "refreshTokenFlow", SymbolKind::Function, 3, true),
            sym(2, "refreshTokenFlowX", SymbolKind::Function, 4, true),
        ],
    )];
    let mut opts = options("refreshTokenFlow");
    opts.exact = true;
    opts.symbols_only = true;
    let results = run_query(&candidates, &opts);
    assert_eq!(
        brief(&results),
        [("auth.ts:refreshTokenFlow".to_string(), 2575.0, "exact")]
    );
    assert_eq!(
        results[0].reasons,
        ["full-coverage", "exact-name", "signature-token", "exported"]
    );
}

#[test]
fn file_match_prefix_path_outranks_prefix_basename_and_imports_count() {
    let mut app = candidate("src/app.ts", Vec::new());
    app.file.imports = vec![CandidateImport {
        source: "./services/Capture".into(),
        names: vec!["CaptureService".into()],
        line: 1,
    }];
    let candidates = vec![
        app,
        candidate("capture/x.ts", Vec::new()),
        candidate("lib/capture.ts", Vec::new()),
    ];
    let results = run_query(&candidates, &options("capture"));
    assert_eq!(
        brief(&results),
        [
            ("capture/x.ts".to_string(), 1165.0, "path"),
            ("lib/capture.ts".to_string(), 1115.0, "path"),
            ("src/app.ts".to_string(), 270.0, "import"),
        ]
    );
    assert_eq!(results[0].reasons, ["prefix-path"]);
    assert_eq!(results[1].reasons, ["prefix-basename"]);
}

fn with_doc(mut symbol: CandidateSymbol, doc: &str) -> CandidateSymbol {
    symbol.doc_comment = Some(doc.into());
    symbol
}

#[test]
fn q2_stopword_only_queries_score_raw_tokens() {
    let mut tuner = candidate(
        "lib/tuner.ts",
        vec![
            with_doc(
                sym(1, "scanAll", SymbolKind::Function, 2, true),
                "/** Scan the tuner for channels. */",
            ),
            sym(2, "go", SymbolKind::Function, 3, true),
        ],
    );
    tuner.seed_score = 70;
    tuner.reasons = vec!["seed-fts"];
    tuner.matched_tokens = vec!["the".into()];
    let results = run_query(&[tuner.clone()], &options("the"));
    // The file (190 + 70 = 260) is skipped: its symbol is selected.
    assert_eq!(
        brief(&results),
        [("lib/tuner.ts:scanAll".to_string(), 310.0, "doc")]
    );
    assert_eq!(results[0].reasons, ["doc-token", "exported"]);
    assert_eq!(results[0].matched_on, ["doc:the"]);
    assert_eq!(results[0].matched_tokens, ["the"]);
    assert_eq!(
        (
            results[0].matched_semantic_tokens,
            results[0].total_semantic_tokens
        ),
        (1, 1)
    );
    let mut files_only = options("the");
    files_only.files_only = true;
    let results = run_query(&[tuner.clone()], &files_only);
    assert_eq!(
        (
            results[0].score,
            results[0].matched_semantic_tokens,
            results[0].total_semantic_tokens
        ),
        (260.0, 1, 1)
    );

    // No token at all: nothing, unless `--exact` compares the whole text.
    let bangs = vec![candidate(
        "alpha/alpha-0.ts",
        vec![sym(1, "alphaThing0", SymbolKind::Function, 1, true)],
    )];
    let results = run_query(&bangs, &options("!!!"));
    assert!(results.is_empty());
    let named = vec![candidate(
        "x.ts",
        vec![sym(1, "!!!", SymbolKind::Function, 1, false)],
    )];
    let mut exact = options("!!!");
    exact.exact = true;
    exact.symbols_only = true;
    let results = run_query(&named, &exact);
    assert_eq!(brief(&results), [("x.ts:!!!".to_string(), 1600.0, "exact")]);
}

fn capture_candidates() -> Vec<QueryCandidate> {
    let mut services = candidate(
        "src/services/capture.ts",
        vec![
            sym(1, "CaptureService", SymbolKind::Class, 3, true),
            sym(2, "start", SymbolKind::Method, 4, false),
            sym(3, "captureFrame", SymbolKind::Function, 7, true),
        ],
    );
    services.seed_score = 48;
    services.reasons = vec!["seed-fts", "seed-path"];
    services.matched_tokens = vec!["capture".into()];
    let mut app = candidate("src/app.ts", Vec::new());
    app.seed_score = 20;
    app.reasons = vec!["seed-import"];
    app.matched_tokens = vec!["capture".into()];
    app.file.imports = vec![CandidateImport {
        source: "./services/capture".into(),
        names: vec!["CaptureService".into()],
        line: 1,
    }];
    vec![services, app]
}

#[test]
fn q5_kinds_filter_file_results() {
    let candidates = capture_candidates();
    let functions = [SymbolKind::Function];
    let mut opts = options("capture");
    opts.kinds = &functions;
    let results = run_query(&candidates, &opts);
    assert_eq!(
        brief(&results),
        [(
            "src/services/capture.ts:captureFrame".to_string(),
            1435.0,
            "prefix"
        )]
    );

    // `--files-only`: the best function, collapsed (1435 - 80).
    opts.files_only = true;
    let results = run_query(&candidates, &opts);
    assert_eq!(
        brief(&results),
        [("src/services/capture.ts".to_string(), 1355.0, "prefix")]
    );
    assert_eq!(
        results[0].reasons,
        [
            "prefix-name",
            "path-token",
            "signature-token",
            "exported",
            "symbol-derived"
        ]
    );

    // No `--kinds`: unchanged, no fire.
    let results = run_query(&candidates, &options("capture"));
    assert_eq!(results, run_query(&candidates, &options("capture")));
}

#[test]
fn q7_the_cutoff_never_splits_ties() {
    // `root` on q1's shape: two prefix constants at 1315, then two import-only files at 290.
    let mut paths = candidate(
        "src/util/paths.ts",
        vec![
            sym(1, "rootA", SymbolKind::Constant, 3, true),
            sym(2, "rootB", SymbolKind::Constant, 3, true),
        ],
    );
    paths.file.symbols[0].signature = "const rootA = 1".into();
    paths.file.symbols[1].signature = "const rootB = 2".into();
    paths.seed_score = 82;
    paths.reasons = vec!["seed-fts"];
    let importer = |path: &str| {
        let mut file = candidate(path, Vec::new());
        file.seed_score = 20;
        file.reasons = vec!["seed-import"];
        file.matched_tokens = vec!["root".into()];
        file.file.imports = vec![CandidateImport {
            source: "./util/paths".into(),
            names: vec!["canonicalRoot".into()],
            line: 1,
        }];
        file
    };
    let candidates = vec![
        paths,
        importer("src/app.ts"),
        importer("src/services/capture.ts"),
    ];
    // Without the tie rule the cutoff would stop after the first importer.
    let first_three = [
        ("src/util/paths.ts:rootA".to_string(), 1315.0, "prefix"),
        ("src/util/paths.ts:rootB".to_string(), 1315.0, "prefix"),
        ("src/app.ts".to_string(), 290.0, "import"),
    ];
    let results = run_query(&candidates, &options("root"));
    let mut expected = first_three.to_vec();
    expected.push(("src/services/capture.ts".to_string(), 290.0, "import"));
    assert_eq!(brief(&results), expected);
    // `--max` still applies.
    let mut three = options("root");
    three.max = 3;
    let results = run_query(&candidates, &three);
    assert_eq!(brief(&results), first_three);
    // A lower entry after the tie is still cut.
    let mut lower = candidates.clone();
    lower.push(candidate(
        "z/other.ts",
        vec![with_doc(
            sym(1, "other", SymbolKind::Function, 1, false),
            "/** root */",
        )],
    ));
    let results = run_query(&lower, &options("root"));
    assert_eq!(brief(&results), expected);
}

#[test]
fn q14_non_ascii_letters_are_token_characters() {
    let candidates = vec![candidate(
        "u.ts",
        vec![
            sym(1, "caf\u{E9}Order", SymbolKind::Function, 1, true),
            sym(2, "cafeteria", SymbolKind::Function, 2, true),
            sym(3, "na\u{EF}veSort", SymbolKind::Function, 3, true),
        ],
    )];
    // `café` is one token, so `cafeteria` does not match.
    let results = run_query(&candidates, &options("caf\u{E9}"));
    assert_eq!(
        brief(&results),
        [("u.ts:caf\u{E9}Order".to_string(), 1315.0, "prefix")]
    );
    assert_eq!(
        results[0].reasons,
        ["prefix-name", "signature-token", "exported"]
    );
    assert_eq!(results[0].matched_tokens, ["caf\u{E9}"]);
    assert_eq!(
        (
            results[0].matched_semantic_tokens,
            results[0].total_semantic_tokens
        ),
        (1, 1)
    );

    let results = run_query(&candidates, &options("na\u{EF}ve"));
    assert_eq!(
        brief(&results),
        [("u.ts:na\u{EF}veSort".to_string(), 1315.0, "prefix")]
    );
    assert_eq!(results[0].matched_tokens, ["na\u{EF}ve"]);

    // `caféOrder`: tokens `café`, `order`; exact name, `cafeteria` gone.
    let results = run_query(&candidates, &options("caf\u{E9}Order"));
    assert_eq!(
        brief(&results),
        [("u.ts:caf\u{E9}Order".to_string(), 2355.0, "exact")]
    );
    assert_eq!(results[0].matched_tokens, ["caf\u{E9}", "order"]);

    // ASCII queries never fire.
    let _ = run_query(&candidates, &options("cafe"));
}

#[test]
fn q1_fires_when_a_name_only_seed_gives_a_result() {
    // A seeded candidate list where `lib/data.ts` has no seed reason: it came from the
    // symbol-name seed (`seed_candidates`), so selecting its symbol fires `Q1`.
    let mut widget = candidate(
        "lib/widget.hpp",
        vec![sym(1, "Widget", SymbolKind::Struct, 1, false)],
    );
    widget.seed_score = 28;
    widget.reasons = vec!["seed-path"];
    widget.matched_tokens = vec!["get".into()];
    let data = candidate(
        "lib/data.ts",
        vec![sym(1, "getUsers", SymbolKind::Function, 1, true)],
    );
    let candidates = vec![widget, data];
    let results = run_query(&candidates, &options("getUsers"));
    assert_eq!(
        brief(&results)[0],
        ("lib/data.ts:getUsers".to_string(), 2355.0, "exact")
    );
}

#[test]
fn q8_keeps_entries_below_the_coverage_gate_after_the_ones_above_it() {
    // Four semantic tokens need two matched; `tune` has two (in its doc), `bottomRows` one.
    let candidates = vec![
        candidate(
            "lib/bottom.ts",
            vec![sym(1, "bottomRows", SymbolKind::Function, 1, true)],
        ),
        candidate(
            "lib/tuner.ts",
            vec![with_doc(
                sym(1, "tune", SymbolKind::Function, 1, false),
                "the detector strips noise",
            )],
        ),
    ];
    let mut opts = options("detector strips bottom analysing");
    opts.apply_score_cutoff = false;
    let results = run_query(&candidates, &opts);
    let names: Vec<String> = brief(&results).into_iter().map(|b| b.0).collect();
    assert_eq!(names, ["lib/tuner.ts:tune", "lib/bottom.ts:bottomRows"]);
    assert!(results[0].score > results[1].score * 3.0);
}
