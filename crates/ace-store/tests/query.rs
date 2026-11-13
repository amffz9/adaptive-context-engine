//! Synthetic-row tests for the reads `ace query` uses (contract `query.md` section 7).

mod common;

use ace_core::relevance::escape_like_pattern;
use ace_core::{ImportInfo, SymbolKind};
use ace_store::{CandidateFile, Store};
use common::{Scratch, import, record, symbol};

fn import_with(source: &str, names: &[&str], line: u32) -> ImportInfo {
    let mut entry = import(source, line);
    entry.names = names.iter().map(|name| name.to_string()).collect();
    entry
}

/// Three files: symbols deliberately out of line order, imports out of line order.
fn sample(store: &mut Store) -> Vec<i64> {
    let mut widget = symbol("Widget", SymbolKind::Class, 9);
    widget.doc_comment = Some("/** Draws Things. */".into());
    widget.exported = true;
    let a = store
        .replace_file(
            &record("src/Capture/widget.ts"),
            &[
                widget,
                symbol("helper", SymbolKind::Function, 2),
                symbol("late", SymbolKind::Function, 9),
            ],
            &[
                import_with("./CaptureService", &["CaptureService"], 5),
                import_with("node:fs", &["readFile"], 1),
            ],
            &[],
        )
        .unwrap();
    let b = store
        .replace_file(
            &record("lib/paths.ts"),
            &[symbol("canonicalRoot", SymbolKind::Function, 1)],
            &[import_with("../src/Capture/widget", &["Widget"], 1)],
            &[],
        )
        .unwrap();
    let c = store
        .replace_file(&record("README_x.md"), &[], &[], &[])
        .unwrap();
    vec![a, b, c]
}

fn ids_like(store: &Store, token: &str, imports: bool) -> Vec<i64> {
    let pattern = format!("%{token}%");
    if imports {
        store.file_ids_by_import_like(&pattern).unwrap()
    } else {
        store.file_ids_by_path_like(&pattern).unwrap()
    }
}

#[test]
fn symbol_seed_reads_file_and_text() {
    let scratch = Scratch::new("seed");
    let mut store = Store::open(&scratch.db()).unwrap();
    let ids = sample(&mut store);
    let file = store.file_by_id(ids[0]).unwrap().unwrap();
    let widget_id = file.symbols[0].id.unwrap();
    let seed = store.query_symbol_seed(widget_id).unwrap().unwrap();
    assert_eq!(seed.file_id, ids[0]);
    assert_eq!(seed.name, "Widget");
    assert_eq!(seed.signature, "class Widget()");
    assert_eq!(seed.doc_comment.as_deref(), Some("/** Draws Things. */"));
    let helper = store
        .query_symbol_seed(file.symbols[1].id.unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(helper.doc_comment, None);
    assert_eq!(store.query_symbol_seed(9_999).unwrap(), None);
}

#[test]
fn path_and_import_like_are_case_insensitive_substrings() {
    let scratch = Scratch::new("like");
    let mut store = Store::open(&scratch.db()).unwrap();
    let ids = sample(&mut store);
    assert_eq!(ids_like(&store, "capture", false), vec![ids[0]]);
    assert_eq!(ids_like(&store, "ts", false), vec![ids[0], ids[1]]);
    // No ESCAPE: `_` is a wildcard, as in the oracle.
    assert_eq!(ids_like(&store, "e_x", false), vec![ids[2]]);
    // Import source or the stored names JSON text, one row per file.
    assert_eq!(ids_like(&store, "captureservice", true), vec![ids[0]]);
    assert_eq!(ids_like(&store, "widget", true), vec![ids[1]]);
    assert_eq!(ids_like(&store, "readfile", true), vec![ids[0]]);
    // `names` is matched as JSON text, brackets and quotes included.
    assert_eq!(ids_like(&store, "[\"w", true), vec![ids[1]]);
    assert!(ids_like(&store, "nothing", true).is_empty());
}

#[test]
fn symbol_name_like_is_escaped_case_insensitive_and_distinct() {
    // The read behind deviation `Q1`'s name seeds (the statement `search` uses).
    let scratch = Scratch::new("names");
    let mut store = Store::open(&scratch.db()).unwrap();
    let ids = sample(&mut store);
    let like = |text: &str| {
        store
            .file_ids_by_symbol_name_like(&format!("%{}%", escape_like_pattern(text)))
            .unwrap()
    };
    // Two matching symbols in one file give one id.
    assert_eq!(like("e"), vec![ids[0]]);
    assert_eq!(like("widget"), vec![ids[0]]);
    assert_eq!(like("ROOT"), vec![ids[1]]);
    assert_eq!(like("canonicalRoot"), vec![ids[1]]);
    // Escaped: `_` and `%` are literal.
    assert!(like("can_nical").is_empty());
    assert!(like("%").is_empty());
    assert!(like("nothing").is_empty());
}

#[test]
fn token_scans_equal_the_like_statements() {
    let scratch = Scratch::new("tokens");
    let mut store = Store::open(&scratch.db()).unwrap();
    sample(&mut store);
    let tokens: Vec<String> = [
        "capture", "ts", "widget", "e_x", "src", "readfile", "fs", "Widget", "%", "zz", "$",
    ]
    .iter()
    .map(|t| t.to_string())
    .collect();
    let paths = store.file_ids_by_path_tokens(&tokens).unwrap();
    let imports = store.file_ids_by_import_tokens(&tokens).unwrap();
    for (index, token) in tokens.iter().enumerate() {
        assert_eq!(paths[index], ids_like(&store, token, false), "path {token}");
        assert_eq!(
            imports[index],
            ids_like(&store, token, true),
            "import {token}"
        );
    }
    assert!(store.file_ids_by_path_tokens(&[]).unwrap().is_empty());
}

#[test]
fn file_by_id_keeps_row_id_order_without_references() {
    let scratch = Scratch::new("by-id");
    let mut store = Store::open(&scratch.db()).unwrap();
    let ids = sample(&mut store);
    let file = store.file_by_id(ids[0]).unwrap().unwrap();
    let names: Vec<&str> = file.symbols.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Widget", "helper", "late"]);
    let sources: Vec<&str> = file.imports.iter().map(|i| i.source.as_str()).collect();
    assert_eq!(sources, ["./CaptureService", "node:fs"]);
    assert!(file.references.is_empty());
    assert_eq!(store.file_by_id(12_345).unwrap(), None);
}

fn summary(file: &CandidateFile) -> (String, Vec<String>, Vec<String>) {
    (
        file.relative_path.clone(),
        file.symbols.iter().map(|s| s.name.clone()).collect(),
        file.imports.iter().map(|i| i.source.clone()).collect(),
    )
}

#[test]
fn candidate_files_follow_the_requested_order_in_row_id_order() {
    let scratch = Scratch::new("candidates");
    let mut store = Store::open(&scratch.db()).unwrap();
    let ids = sample(&mut store);
    let files = store.candidate_files(&[ids[1], 777, ids[0]]).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].id, ids[1]);
    assert_eq!(
        summary(&files[1]),
        (
            "src/Capture/widget.ts".to_string(),
            vec!["Widget".into(), "helper".into(), "late".into()],
            vec!["./CaptureService".into(), "node:fs".into()]
        )
    );
    // The same rows as the full read.
    let full = store.file_by_id(ids[0]).unwrap().unwrap();
    for (light, full) in files[1].symbols.iter().zip(&full.symbols) {
        assert_eq!(Some(light.id), full.id);
        assert_eq!(light.kind, full.kind);
        assert_eq!(light.line_start, full.line_start);
        assert_eq!(light.signature, full.signature);
        assert_eq!(light.doc_comment, full.doc_comment);
        assert_eq!(light.exported, full.exported);
    }
    assert_eq!(
        files[1].imports[0].names,
        vec!["CaptureService".to_string()]
    );
    assert!(store.candidate_files(&[]).unwrap().is_empty());
}

#[test]
fn all_candidate_files_match_get_all_files_order() {
    let scratch = Scratch::new("all");
    let mut store = Store::open(&scratch.db()).unwrap();
    sample(&mut store);
    let light: Vec<_> = store
        .all_candidate_files()
        .unwrap()
        .iter()
        .map(summary)
        .collect();
    let full: Vec<_> = store
        .all_files_without_references()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file.relative_path.clone(),
                file.symbols
                    .iter()
                    .map(|s| s.name.clone())
                    .collect::<Vec<_>>(),
                file.imports
                    .iter()
                    .map(|i| i.source.clone())
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(light, full);
    // `ORDER BY fileId, lineStart` (ties by row id), `ORDER BY fileId, line`.
    assert_eq!(light[0].1, ["helper", "Widget", "late"]);
    assert_eq!(light[0].2, ["node:fs", "./CaptureService"]);
}

#[test]
fn embedding_status_without_vectors() {
    let scratch = Scratch::new("embed");
    let mut store = Store::open(&scratch.db()).unwrap();
    let status = store.embedding_status().unwrap();
    assert_eq!(
        (status.model, status.dim, status.embedded, status.total),
        (None, None, 0, 0)
    );
    sample(&mut store);
    assert_eq!(store.embedding_status().unwrap().total, 4);
}
