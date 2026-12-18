//! Synthetic-row tests for the store.

mod common;

use ace_core::{ReferenceKind, SymbolKind};
use ace_store::{SCHEMA_VERSION, Store};
use common::{Scratch, import, record, reference, symbol, without_ids};
use std::sync::mpsc;
use std::time::Duration;

fn sample_symbols() -> Vec<ace_core::SymbolInfo> {
    // Deliberately not in line order: extraction order is what must come back.
    let mut class = symbol("Widget", SymbolKind::Class, 10);
    class.children = vec!["draw".into(), "size".into()];
    class.exported = true;
    class.doc_comment = Some("/** A widget. */".into());
    let mut draw = symbol("Widget::draw", SymbolKind::Function, 40);
    draw.parent = Some("Widget".into());
    vec![
        class,
        draw,
        symbol("helper", SymbolKind::Function, 2),
        symbol("Ünïcödé", SymbolKind::Variable, 5),
    ]
}

fn sample_imports() -> Vec<ace_core::ImportInfo> {
    let mut plain = import("./b", 1);
    plain.bindings = None;
    vec![import("./z", 3), plain]
}

fn sample_references() -> Vec<ace_core::ReferenceInfo> {
    let mut imported = reference(ReferenceKind::Import, "draw", 1, 10);
    imported.source = Some("./z".into());
    let mut member = reference(ReferenceKind::Member, "obj.draw", 9, 5);
    member.context_symbol = Some("helper".into());
    vec![
        member,
        imported,
        reference(ReferenceKind::Usage, "helper", 2, 1),
    ]
}

#[test]
fn rows_round_trip_in_insertion_order() {
    let scratch = Scratch::new("round-trip");
    let mut store = Store::open(&scratch.db()).unwrap();
    store
        .replace_file(
            &record("src/a.ts"),
            &sample_symbols(),
            &sample_imports(),
            &sample_references(),
        )
        .unwrap();

    let file = store.file_by_path("src/a.ts").unwrap().unwrap();
    assert_eq!(file.file_path, "/root/src/a.ts");
    assert_eq!(file.file_hash, "hash-src/a.ts");
    assert_eq!(file.total_tokens, 100);
    assert_eq!(file.last_indexed, 1_700_000_000_999);
    assert_eq!(without_ids(file.symbols.clone()), sample_symbols());
    assert!(file.symbols.iter().all(|s| s.id.is_some()));
    // Missing bindings are stored as `[]` and read back as a list.
    let mut imports = sample_imports();
    imports[1].bindings = Some(Vec::new());
    assert_eq!(file.imports, imports);
    assert!(
        file.references.is_empty(),
        "inspect does not read references"
    );

    let mut dumped = Vec::new();
    store.for_each_file(&mut |f| dumped.push(f)).unwrap();
    assert_eq!(dumped.len(), 1);
    assert_eq!(dumped[0].references, sample_references());
    assert_eq!(without_ids(dumped[0].symbols.clone()), sample_symbols());

    let stamps = store.all_files().unwrap();
    assert_eq!(stamps.len(), 1);
    assert_eq!(stamps[0].relative_path, "src/a.ts");
    assert_eq!(stamps[0].mtime_ms, 1_700_000_000_123.5);
    assert_eq!(stamps[0].size, 4096);
    assert!(store.file_by_path("src/missing.ts").unwrap().is_none());
}

#[test]
fn replacing_twice_keeps_extraction_order() {
    let scratch = Scratch::new("replace-twice");
    let mut store = Store::open(&scratch.db()).unwrap();
    store
        .replace_file(&record("a.ts"), &sample_symbols(), &[], &[])
        .unwrap();
    store
        .replace_file(
            &record("b.ts"),
            &[symbol("other", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();

    let mut second = sample_symbols();
    second.reverse();
    second.push(symbol("late", SymbolKind::Constant, 1));
    store
        .replace_file(&record("a.ts"), &second, &[], &sample_references())
        .unwrap();
    let mut third = second.clone();
    third.swap(0, 3);
    let mut refs = sample_references();
    refs.reverse();
    store
        .replace_file(&record("a.ts"), &third, &sample_imports(), &refs)
        .unwrap();

    let file = store.file_by_path("a.ts").unwrap().unwrap();
    assert_eq!(without_ids(file.symbols), third);
    let mut dumped = Vec::new();
    store.for_each_file(&mut |f| dumped.push(f)).unwrap();
    assert_eq!(
        dumped
            .iter()
            .map(|f| f.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["a.ts", "b.ts"]
    );
    assert_eq!(dumped[0].references, refs);
    assert_eq!(store.all_files().unwrap().len(), 2);
    assert_eq!(store.stats().unwrap().symbols, third.len() as u64 + 1);
}

#[test]
fn incremental_writes_meta_and_stats() {
    let scratch = Scratch::new("incremental");
    let mut store = Store::open(&scratch.db()).unwrap();
    assert_eq!(
        store.get_meta("version").unwrap().as_deref(),
        Some(SCHEMA_VERSION)
    );
    assert_eq!(store.get_meta("macroRules").unwrap(), None);
    store.set_meta("macroRules", "[]").unwrap();
    store.set_meta("macroRules", "[\"X\"]").unwrap();
    assert_eq!(
        store.get_meta("macroRules").unwrap().as_deref(),
        Some("[\"X\"]")
    );

    store
        .transaction(|store| {
            store.replace_file(
                &record("z/b.ts"),
                &[symbol("b", SymbolKind::Function, 1)],
                &[],
                &[],
            )?;
            store.replace_file(&record("a.ts"), &sample_symbols(), &[], &[])?;
            store.replace_file(&record("c.cpp"), &[], &[], &[])?;
            Ok(())
        })
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.files, 3);
    assert_eq!(stats.symbols, 5);
    assert_eq!(stats.total_tokens, 300);
    assert_eq!(stats.signature_tokens, 15);
    assert_eq!(stats.relative_paths, ["z/b.ts", "a.ts", "c.cpp"]);

    // A failed transaction leaves nothing behind.
    let failed: Result<(), _> = store.transaction(|store| {
        store.replace_file(&record("d.ts"), &[], &[], &[])?;
        Err(ace_store::StoreError::Other("stop".into()))
    });
    assert!(failed.is_err());
    assert!(store.file_by_path("d.ts").unwrap().is_none());

    let id = store
        .all_files()
        .unwrap()
        .iter()
        .find(|f| f.relative_path == "a.ts")
        .unwrap()
        .id;
    store.touch_file(id, 5.25, 77).unwrap();
    let stamp = store
        .all_files()
        .unwrap()
        .into_iter()
        .find(|f| f.id == id)
        .unwrap();
    assert_eq!(
        (stamp.mtime_ms, stamp.size, stamp.file_hash.as_str()),
        (5.25, 77, "hash-a.ts")
    );
    assert_eq!(
        without_ids(store.file_by_path("a.ts").unwrap().unwrap().symbols),
        sample_symbols()
    );

    store.delete_file("a.ts").unwrap();
    assert!(store.file_by_path("a.ts").unwrap().is_none());
    assert_eq!(store.stats().unwrap().symbols, 1);
    assert!(
        store
            .fts_symbol_matches("\"widget\"", 500)
            .unwrap()
            .is_empty(),
        "cascade cleared FTS"
    );
    assert_eq!(store.fts_symbol_matches("\"b\"", 500).unwrap().len(), 1);

    store.delete_all_files().unwrap();
    assert_eq!(store.stats().unwrap(), ace_store::StoreStats::default());
    assert_eq!(
        store.get_meta("macroRules").unwrap().as_deref(),
        Some("[\"X\"]")
    );
}

#[test]
fn bulk_build_creates_indexes_triggers_and_fts() {
    let scratch = Scratch::new("bulk");
    let mut store = Store::open(&scratch.db()).unwrap();
    store
        .replace_file(
            &record("old.ts"),
            &[symbol("oldThing", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();
    {
        let mut bulk = store.begin_bulk().unwrap();
        bulk.add_file(
            &record("a.ts"),
            &sample_symbols(),
            &sample_imports(),
            &sample_references(),
        )
        .unwrap();
        bulk.add_file(
            &record("b.ts"),
            &[symbol("other", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();
        bulk.finish().unwrap();
    }
    assert!(store.file_by_path("old.ts").unwrap().is_none());
    assert_eq!(store.stats().unwrap().files, 2);
    assert_eq!(
        store.fts_symbol_matches("\"widget\"", 500).unwrap().len(),
        2
    );
    assert!(
        store
            .fts_symbol_matches("\"oldthing\"", 500)
            .unwrap()
            .is_empty()
    );

    let raw = rusqlite::Connection::open(scratch.db()).unwrap();
    let names: Vec<String> = raw
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('index', 'trigger') AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        names,
        [
            "body_file_ad",
            "body_sym_ad",
            "idx_files_relPath",
            "idx_imp_fileId",
            "idx_rn_baseName",
            "idx_rn_name",
            "idx_sym_baseName",
            "idx_sym_fileId",
            "idx_sym_name",
            "sym_ad",
            "sym_ai",
            "sym_au",
            "vgen_content_ad",
            "vgen_content_au",
            "vgen_links_ad",
            "vgen_links_ai",
            "vgen_links_au"
        ]
    );
    // The WAL was truncated after the build.
    let wal = scratch.dir.join("ace.db-wal");
    assert_eq!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0);

    // Triggers are live again for incremental updates.
    store
        .replace_file(
            &record("a.ts"),
            &[symbol("fresh", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(
        store.fts_symbol_matches("\"widget\"", 500).unwrap().len(),
        0
    );
    assert_eq!(store.fts_symbol_matches("\"fresh\"", 500).unwrap().len(), 1);
}

#[test]
fn bulk_build_dropped_before_finish_leaves_previous_state() {
    let scratch = Scratch::new("bulk-drop");
    let mut store = Store::open(&scratch.db()).unwrap();
    store
        .replace_file(
            &record("keep.ts"),
            &sample_symbols(),
            &[],
            &sample_references(),
        )
        .unwrap();

    // A reader on another connection during the build sees the committed state only.
    let reader = Store::open(&scratch.db()).unwrap();
    {
        let mut bulk = store.begin_bulk().unwrap();
        bulk.add_file(
            &record("new.ts"),
            &[symbol("newThing", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();
        assert!(reader.file_by_path("keep.ts").unwrap().is_some());
        assert!(reader.file_by_path("new.ts").unwrap().is_none());
        // dropped here without finish
    }
    let check = |store: &Store| {
        assert!(store.file_by_path("new.ts").unwrap().is_none());
        let kept = store.file_by_path("keep.ts").unwrap().unwrap();
        assert_eq!(without_ids(kept.symbols), sample_symbols());
        assert_eq!(
            store.fts_symbol_matches("\"widget\"", 500).unwrap().len(),
            2
        );
    };
    check(&store);
    // Indexes and triggers were restored by the rollback: an incremental write still feeds FTS.
    store
        .replace_file(
            &record("more.ts"),
            &[symbol("moreThing", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(
        store
            .fts_symbol_matches("\"morething\"", 500)
            .unwrap()
            .len(),
        1
    );
    store.delete_file("more.ts").unwrap();

    // A crash mid-build: the process ends with the transaction open.
    let mut bulk = store.begin_bulk().unwrap();
    bulk.add_file(
        &record("new.ts"),
        &[symbol("newThing", SymbolKind::Function, 1)],
        &[],
        &[],
    )
    .unwrap();
    std::mem::forget(bulk);
    drop(store);
    let reopened = Store::open(&scratch.db()).unwrap();
    check(&reopened);
    check(&reader);
}

#[test]
fn second_writer_waits_then_proceeds_from_committed_state() {
    let scratch = Scratch::new("lock");
    let path = scratch.db();
    Store::open(&path).unwrap();
    let (held_tx, held_rx) = mpsc::channel();
    let first_path = path.clone();
    let first = std::thread::spawn(move || {
        let mut store = Store::open(&first_path).unwrap();
        let lock = store
            .lock_writer(&mut |_: &ace_store::LockWaitReport| panic!("first writer must not wait"))
            .unwrap();
        held_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        store
            .replace_file(&record("first.ts"), &[], &[], &[])
            .unwrap();
        drop(lock);
    });
    held_rx.recv().unwrap();
    let mut store = Store::open(&path).unwrap();
    let mut reports = Vec::new();
    let lock = store
        .lock_writer(&mut |report: &ace_store::LockWaitReport| reports.push(report.clone()))
        .unwrap();
    assert_eq!(
        reports.len(),
        1,
        "one report within the first 5 s: {reports:?}"
    );
    assert_eq!(
        reports[0].waited,
        Duration::ZERO,
        "the first report comes at once"
    );
    assert!(
        store.file_by_path("first.ts").unwrap().is_some(),
        "validates from committed state"
    );
    store
        .replace_file(&record("second.ts"), &[], &[], &[])
        .unwrap();
    drop(lock);
    first.join().unwrap();
    assert_eq!(store.all_files().unwrap().len(), 2);

    // Released on drop: a third writer does not wait.
    let _lock = store
        .lock_writer(&mut |_: &ace_store::LockWaitReport| panic!("lock was not released"))
        .unwrap();
}

#[test]
fn same_line_ties_keep_insertion_order() {
    let scratch = Scratch::new("ties");
    let mut store = Store::open(&scratch.db()).unwrap();
    // Three symbols on one line, inserted out of name order, plus one earlier line inserted last.
    let symbols = vec![
        symbol("zeta", SymbolKind::Variable, 4),
        symbol("alpha", SymbolKind::Variable, 4),
        symbol("mid", SymbolKind::Variable, 4),
        symbol("first", SymbolKind::Variable, 1),
    ];
    store
        .replace_file(
            &record("t.ts"),
            &[symbol("pad", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .unwrap();
    store
        .replace_file(&record("t.ts"), &symbols, &[], &[])
        .unwrap();
    store
        .replace_file(
            &record("u.ts"),
            &[symbol("zeta", SymbolKind::Variable, 4)],
            &[],
            &[],
        )
        .unwrap();

    let names =
        |list: &[ace_core::SymbolInfo]| list.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    // Per-file reads: extraction order.
    let file = store.file_by_path("t.ts").unwrap().unwrap();
    assert_eq!(names(&file.symbols), ["zeta", "alpha", "mid", "first"]);
    let candidates = store.search_candidates("zeta", &["zeta".into()]).unwrap();
    let t = candidates
        .iter()
        .find(|f| f.relative_path == "t.ts")
        .unwrap();
    assert_eq!(names(&t.symbols), ["zeta", "alpha", "mid", "first"]);
    // The every-file fallback is `ORDER BY fileId, lineStart` with row-id ties.
    let fallback = store.search_candidates("\u{e9}", &[]).unwrap();
    assert_eq!(fallback.len(), 2);
    assert_eq!(
        names(&fallback[0].symbols),
        ["first", "zeta", "alpha", "mid"]
    );
    // refs definitions: row-id order (the caller's stable sort by path and line keeps it).
    let hits = store.reference_candidates("a", false).unwrap();
    let defs: Vec<_> = hits
        .symbols
        .iter()
        .map(|h| (h.relative_path.as_str(), h.symbol.name.as_str()))
        .collect();
    assert_eq!(
        defs,
        [("t.ts", "zeta"), ("t.ts", "alpha"), ("u.ts", "zeta")]
    );
}

#[test]
fn like_folds_ascii_only_and_locate_has_no_escape() {
    let scratch = Scratch::new("like");
    let mut store = Store::open(&scratch.db()).unwrap();
    store
        .replace_file(
            &record("src/abc.ts"),
            &[
                symbol("\u{c9}T\u{c9}", SymbolKind::Constant, 1),
                symbol("abc", SymbolKind::Function, 2),
            ],
            &[],
            &[],
        )
        .unwrap();
    store
        .replace_file(
            &record("src/a_c.ts"),
            &[
                symbol("\u{e9}t\u{e9}", SymbolKind::Constant, 1),
                symbol("a_c", SymbolKind::Function, 2),
                symbol("HandleX", SymbolKind::Function, 3),
            ],
            &[],
            &[],
        )
        .unwrap();
    store
        .replace_file(&record("Docs/Read.ts"), &[], &[], &[])
        .unwrap();

    // `É` lower-cases to `é` in Rust, but NOCASE does not fold `É`: only the lower-case row matches.
    let hits = store.reference_candidates("\u{c9}T\u{c9}", true).unwrap();
    assert_eq!(
        hits.symbols
            .iter()
            .map(|h| h.symbol.name.as_str())
            .collect::<Vec<_>>(),
        ["\u{e9}t\u{e9}"]
    );
    // ASCII folds: `HANDLEX` finds `HandleX`, exactly and as a substring.
    assert_eq!(
        store
            .reference_candidates("HANDLEX", true)
            .unwrap()
            .symbols
            .len(),
        1
    );
    assert_eq!(
        store
            .reference_candidates("ndlE", false)
            .unwrap()
            .symbols
            .len(),
        1
    );
    // Fuzzy refs and search escape `_`: `a_c` does not match `abc`.
    let fuzzy = store.reference_candidates("a_c", false).unwrap();
    assert_eq!(
        fuzzy
            .symbols
            .iter()
            .map(|h| h.symbol.name.as_str())
            .collect::<Vec<_>>(),
        ["a_c"]
    );

    // Locate's first LIKE has no ESCAPE: `_` is a wildcard and matches `abc` too.
    let paths = store.locate_candidates("A_C", &[]).unwrap();
    assert_eq!(paths, ["src/abc.ts", "src/a_c.ts"]);
    // `\` becomes `/`, and case folds for ASCII.
    assert_eq!(
        store.locate_candidates("DOCS\\read", &[]).unwrap(),
        ["Docs/Read.ts"]
    );
    // Token LIKEs follow, without duplicates.
    assert_eq!(
        store
            .locate_candidates("zzz", &["read".into(), "abc".into(), "docs".into()])
            .unwrap(),
        ["Docs/Read.ts", "src/abc.ts"]
    );
    assert!(store.locate_candidates("nothing", &[]).unwrap().is_empty());
}

#[test]
fn reference_rows_merge_by_identity() {
    let scratch = Scratch::new("refs");
    let mut store = Store::open(&scratch.db()).unwrap();
    let mut both = reference(ReferenceKind::Import, "parse", 1, 10);
    both.source = Some("./parse".into());
    let mut source_only = reference(ReferenceKind::Import, "default", 2, 8);
    source_only.source = Some("./Parse".into());
    let qualified = reference(ReferenceKind::Usage, "util.Parse", 5, 3);
    store
        .replace_file(
            &record("a.ts"),
            &[],
            &[],
            &[source_only.clone(), both.clone(), qualified.clone()],
        )
        .unwrap();
    // An identical row in another file is a different row.
    store
        .replace_file(&record("b.ts"), &[], &[], &[both.clone()])
        .unwrap();

    let fuzzy = store.reference_candidates("parse", false).unwrap();
    let got: Vec<_> = fuzzy
        .references
        .iter()
        .map(|h| (h.relative_path.as_str(), h.reference.name.as_str()))
        .collect();
    // Name matches first (row-id order), then source-only matches.
    assert_eq!(
        got,
        [
            ("a.ts", "parse"),
            ("a.ts", "util.Parse"),
            ("b.ts", "parse"),
            ("a.ts", "default")
        ]
    );
    let ids: std::collections::HashSet<_> = fuzzy.references.iter().map(|h| h.row_id).collect();
    assert_eq!(ids.len(), 4);

    // Exact: name or baseName `= q COLLATE NOCASE`, then source `= q COLLATE NOCASE` (`./parse` is not `parse`).
    let exact = store.reference_candidates("Parse", true).unwrap();
    let got: Vec<_> = exact
        .references
        .iter()
        .map(|h| (h.relative_path.as_str(), h.reference.name.as_str()))
        .collect();
    assert_eq!(
        got,
        [("a.ts", "parse"), ("a.ts", "util.Parse"), ("b.ts", "parse")]
    );
    let by_source = store.reference_candidates("./PARSE", true).unwrap();
    assert_eq!(by_source.references.len(), 3);
}

#[test]
fn list_directory_keeps_exact_prefixes_in_code_point_order() {
    let scratch = Scratch::new("ls");
    let mut store = Store::open(&scratch.db()).unwrap();
    for path in [
        "src/z.ts",
        "src/sub/b.ts",
        "srcx/c.ts",
        "Src/d.ts",
        "src/B.ts",
        "s_c/e.ts",
        "../out.ts",
        "top.ts",
    ] {
        store
            .replace_file(
                &record(path),
                &[symbol("s", SymbolKind::Function, 1)],
                &[],
                &[],
            )
            .unwrap();
    }
    let paths = |prefix: &str| {
        store
            .list_directory(prefix)
            .unwrap()
            .into_iter()
            .map(|f| f.relative_path)
            .collect::<Vec<_>>()
    };
    assert_eq!(paths("src"), ["src/B.ts", "src/sub/b.ts", "src/z.ts"]);
    assert_eq!(paths("s_c"), ["s_c/e.ts"]);
    assert_eq!(paths("src/sub"), ["src/sub/b.ts"]);
    assert_eq!(
        paths(""),
        [
            "Src/d.ts",
            "s_c/e.ts",
            "src/B.ts",
            "src/sub/b.ts",
            "src/z.ts",
            "srcx/c.ts",
            "top.ts"
        ]
    );
    assert_eq!(store.list_directory("src").unwrap()[0].symbols.len(), 1);
}

#[test]
fn row_schema_index_is_replaced_by_the_blob_layout() {
    let scratch = Scratch::new("row-schema");
    {
        let mut store = Store::open(&scratch.db()).unwrap();
        store
            .replace_file(&record("a.ts"), &[], &[], &sample_references())
            .unwrap();
    }
    {
        // What schema `ace-rs-1` left: a per-reference table with its indexes.
        let raw = rusqlite::Connection::open(scratch.db()).unwrap();
        raw.execute_batch(
            "CREATE TABLE refs (id INTEGER PRIMARY KEY, fileId INTEGER, name TEXT);
             CREATE INDEX idx_ref_name ON refs(name COLLATE NOCASE);
             UPDATE meta SET value = 'ace-rs-1' WHERE key = 'version';",
        )
        .unwrap();
    }
    let mut store = Store::open(&scratch.db()).unwrap();
    assert_eq!(store.stats().unwrap().files, 0);
    store
        .replace_file(&record("a.ts"), &[], &[], &sample_references())
        .unwrap();
    let mut dumped = Vec::new();
    store.for_each_file(&mut |file| dumped.push(file)).unwrap();
    assert_eq!(dumped[0].references, sample_references());
    drop(store);
    let raw = rusqlite::Connection::open(scratch.db()).unwrap();
    let leftovers: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('refs', 'idx_ref_name')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftovers, 0);
}

#[test]
fn schema_mismatch_recreates_and_garbage_is_replaced() {
    let scratch = Scratch::new("schema");
    {
        let mut store = Store::open(&scratch.db()).unwrap();
        store
            .replace_file(&record("a.ts"), &sample_symbols(), &[], &[])
            .unwrap();
        store.set_meta("version", "old").unwrap();
    }
    let store = Store::open(&scratch.db()).unwrap();
    assert_eq!(store.stats().unwrap().files, 0);
    assert_eq!(
        store.get_meta("version").unwrap().as_deref(),
        Some(SCHEMA_VERSION)
    );
    drop(store);

    let garbage = Scratch::new("garbage");
    std::fs::write(garbage.db(), vec![b'x'; 8192]).unwrap();
    let mut store = Store::open(&garbage.db()).unwrap();
    store.replace_file(&record("a.ts"), &[], &[], &[]).unwrap();
    assert_eq!(store.stats().unwrap().files, 1);
}

/// A schema version that cannot be read is an error, never a reason to drop every table.
#[test]
fn an_unreadable_schema_version_fails_the_open_and_keeps_the_rows() {
    let scratch = Scratch::new("unreadable-version");
    {
        let mut store = Store::open(&scratch.db()).unwrap();
        store
            .replace_file(&record("a.ts"), &sample_symbols(), &[], &[])
            .unwrap();
    }
    let raw = rusqlite::Connection::open(scratch.db()).unwrap();
    // `meta` still exists, but reading it fails (malformed JSON at run time).
    raw.execute_batch(
        "ALTER TABLE meta RENAME TO meta_kept;
         CREATE VIEW meta AS SELECT key, CASE WHEN key = 'version'
           THEN json('not json') ELSE value END AS value FROM meta_kept;",
    )
    .unwrap();
    let error = Store::open(&scratch.db()).expect_err("the read error propagates");
    assert!(error.to_string().contains("malformed JSON"), "{error}");
    let files: i64 = raw
        .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))
        .unwrap();
    assert_eq!(files, 1, "nothing was dropped");
}

#[test]
fn a_stored_ace_rs_3_index_without_the_parsed_column_gains_it() {
    let scratch = Scratch::new("parsed-column");
    {
        let mut store = Store::open(&scratch.db()).unwrap();
        store.replace_file(&record("a.ts"), &[], &[], &[]).unwrap();
    }
    {
        let conn = rusqlite::Connection::open(scratch.db()).unwrap();
        conn.execute_batch("ALTER TABLE files DROP COLUMN parsed")
            .unwrap();
    }
    let store = Store::open(&scratch.db()).unwrap();
    assert_eq!(
        store.get_meta("version").unwrap().as_deref(),
        Some(SCHEMA_VERSION)
    );
    assert_eq!(store.all_files().unwrap().len(), 1, "the old row is kept");
    assert_eq!(store.stats().unwrap().raw_files, 0);
}

fn body_of(symbols: &[&str], file: &str) -> ace_core::body::FileBody {
    ace_core::body::FileBody {
        file: file.into(),
        symbols: symbols.iter().map(|s| (*s).into()).collect(),
    }
}

/// Body rows are searchable by symbol id (positive) and file id (negative), are replaced with the
/// file and go with it.
#[test]
fn body_rows_follow_their_file() {
    let scratch = Scratch::new("body-rows");
    let mut store = Store::open(&scratch.db()).unwrap();
    let symbols = vec![
        symbol("alpha", SymbolKind::Function, 1),
        symbol("beta", SymbolKind::Function, 5),
    ];
    let mut rec = record("src/a.ts");
    rec.body = Some(body_of(&["pelican nest", ""], "topline heron"));
    let file_id = store.replace_file(&rec, &symbols, &[], &[]).unwrap();
    let hits = |store: &Store, word: &str| store.body_matches(&format!("\"{word}\""), 10).unwrap();
    let file = store.file_by_path("src/a.ts").unwrap().unwrap();
    let alpha = file.symbols[0].id.unwrap();
    assert_eq!(hits(&store, "pelican"), [(alpha, file_id)]);
    assert_eq!(hits(&store, "heron"), [(-file_id, file_id)]);
    assert!(hits(&store, "absent").is_empty());

    // Replaced with the file: the old words are gone, the new ones found.
    rec.body = Some(body_of(&["", "otter"], ""));
    let file_id = store.replace_file(&rec, &symbols, &[], &[]).unwrap();
    assert!(hits(&store, "pelican").is_empty());
    assert!(hits(&store, "heron").is_empty());
    let beta = store.file_by_path("src/a.ts").unwrap().unwrap().symbols[1]
        .id
        .unwrap();
    assert_eq!(hits(&store, "otter"), [(beta, file_id)]);

    store.delete_file("src/a.ts").unwrap();
    assert!(hits(&store, "otter").is_empty());
}

/// An index made before `body_fts` existed (same schema version) gains the table and its
/// triggers on open, without losing anything else.
#[test]
fn an_index_without_the_body_table_gains_it_in_place() {
    let scratch = Scratch::new("body-upgrade");
    {
        let mut store = Store::open(&scratch.db()).unwrap();
        store
            .replace_file(&record("src/a.ts"), &sample_symbols(), &[], &[])
            .unwrap();
        store.set_meta("keptKey", "kept").unwrap();
    }
    {
        let raw = rusqlite::Connection::open(scratch.db()).unwrap();
        raw.execute_batch(
            "DROP TRIGGER body_sym_ad; DROP TRIGGER body_file_ad; DROP TABLE body_fts;",
        )
        .unwrap();
    }
    let mut store = Store::open(&scratch.db()).unwrap();
    assert_eq!(store.get_meta("keptKey").unwrap().as_deref(), Some("kept"));
    assert_eq!(
        store.get_meta("version").unwrap().as_deref(),
        Some(SCHEMA_VERSION)
    );
    assert!(store.file_by_path("src/a.ts").unwrap().is_some());
    let mut rec = record("src/b.ts");
    rec.body = Some(body_of(&["gull"], ""));
    store
        .replace_file(&rec, &[symbol("b", SymbolKind::Function, 1)], &[], &[])
        .unwrap();
    assert_eq!(store.body_matches("\"gull\"", 10).unwrap().len(), 1);
    store.delete_file("src/b.ts").unwrap();
    assert!(store.body_matches("\"gull\"", 10).unwrap().is_empty());
}
