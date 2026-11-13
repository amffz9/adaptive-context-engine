//! Statement-preparation checks (need the private prepared-statement log).

use super::*;
use ace_core::SymbolKind;

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ace-store-unit-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn record(path: &str) -> FileRecord {
    FileRecord {
        file_path: format!("/r/{path}"),
        relative_path: path.into(),
        file_hash: "h".into(),
        total_tokens: 1,
        mtime_ms: 1.0,
        size: 1,
        last_indexed: 1,
        parsed: true,
        body: None,
    }
}

fn symbol(name: &str) -> SymbolInfo {
    SymbolInfo {
        id: None,
        name: name.into(),
        kind: SymbolKind::Function,
        line_start: 1,
        line_end: 1,
        doc_comment: None,
        signature: name.into(),
        tokens: 1,
        signature_tokens: 1,
        children: vec![],
        exported: false,
        parent: None,
    }
}

#[test]
fn warm_open_and_one_read_prepare_only_what_they_use() {
    let dir = scratch("prepared");
    let path = dir.join("ace.db");
    {
        let mut store = Store::open(&path).unwrap();
        store
            .replace_file(&record("a.ts"), &[symbol("a")], &[], &[])
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.prepared_statements(), BTreeSet::from([sql::GET_META]));
    store.file_by_path("a.ts").unwrap().unwrap();
    assert_eq!(
        store.prepared_statements(),
        BTreeSet::from([
            sql::GET_META,
            sql::FILE_BY_RELATIVE_PATH,
            sql::SYMBOLS_BY_FILE,
            sql::IMPORTS_BY_FILE
        ])
    );

    let store = Store::open(&path).unwrap();
    store.stats().unwrap();
    assert_eq!(
        store.prepared_statements(),
        BTreeSet::from([sql::GET_META, sql::STATS_TOTALS, sql::ALL_RELATIVE_PATHS])
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn fts_query_quotes_tokens() {
    assert_eq!(
        fts_query(&["a".into(), "b\"c".into()]),
        "\"a\" OR \"b\"\"c\""
    );
    assert_eq!(fts_query(&[]), "");
}
