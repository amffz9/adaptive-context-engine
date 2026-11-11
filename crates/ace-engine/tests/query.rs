//! `run_query` over hand-built candidates (contract `query.md` sections 4-5). The end-to-end
//! oracle examples run in `crates/ace-cli/tests/query.rs`. Both run with every registered deviation
//! off (`ACE_COMPAT=all`).

use ace_core::SymbolKind;
use ace_core::deviation;
use ace_core::envelope::{MatchType, QueryMatch, QueryMode};
use ace_engine::query::{QueryCandidate, QueryOptions, run_query};
use ace_store::{CandidateFile, CandidateImport, CandidateSymbol};

/// `run_query` with every registered deviation off: these cases replay the oracle's behaviour.
fn oracle_query(candidates: &[QueryCandidate], options: &QueryOptions<'_>) -> Vec<QueryMatch> {
    deviation::scoped(deviation::ALL, || run_query(candidates, options))
}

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
    let results = oracle_query(&candidates, &options("qux"));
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
    let results = oracle_query(&candidates, &opts);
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
fn seed_tokens_count_for_files_even_when_not_semantic() {
    // Q17 shape: a stopword-only query; the seed token `the` counts as a match (1/0).
    let mut seeded = candidate(
        "lib/tuner.ts",
        vec![sym(1, "scanAll", SymbolKind::Function, 2, true)],
    );
    seeded.seed_score = 70;
    seeded.reasons = vec!["seed-fts"];
    seeded.matched_tokens = vec!["the".into()];
    let results = oracle_query(&[seeded], &options("the"));
    assert_eq!(
        brief(&results),
        [
            ("lib/tuner.ts".to_string(), 260.0, "candidate"),
            ("lib/tuner.ts:scanAll".to_string(), 25.0, "candidate"),
        ]
    );
    assert_eq!(results[0].matched_on, ["candidate:the"]);
    assert!(results[0].matched_tokens.is_empty());
    assert_eq!(
        (
            results[0].matched_semantic_tokens,
            results[0].total_semantic_tokens
        ),
        (1, 0)
    );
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
    let results = oracle_query(&candidates, &options("root"));
    assert_eq!(results.len(), 4);
    let mut kinds = options("root");
    let only_classes = [SymbolKind::Class];
    kinds.kinds = &only_classes;
    kinds.symbols_only = true;
    assert!(oracle_query(&candidates, &kinds).is_empty());
    // Cutoff: a much lower fourth result is dropped unless `--max` was given.
    let mut low = candidates.clone();
    low[3].file.symbols[0].name = "other".into();
    low[3].file.symbols[0].signature = "root".into();
    let results = oracle_query(&low, &options("root"));
    assert_eq!(results.len(), 3);
    let mut explicit = options("root");
    explicit.apply_score_cutoff = false;
    assert_eq!(oracle_query(&low, &explicit).len(), 4);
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
    let results = oracle_query(&candidates, &opts);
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
    let results = oracle_query(&candidates, &options("capture"));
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
