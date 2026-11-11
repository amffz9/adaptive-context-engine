//! Store halves of `tests/index-store-vectors.test.mjs` and the store checks of contract
//! `plans/rust-port/contracts/embeddings.md` section 4 (schema `ace-rs-3`, relink on insert,
//! the operations of 4.3, the exact scan of 4.4).
//!
//! `embed_project` lives in `ace-engine` (section 6.4); this file drives the store operations
//! with a small local copy of that flow and a spy embedder written here (ace-store does not
//! depend on ace-embed). The spy's vectors are deterministic token hashes, not the contract's
//! fake: these tests check the store, not vector values.

mod common;

use ace_core::embedding::build_embed_text;
use ace_core::{SymbolInfo, SymbolKind};
use ace_store::vectors::{
    PendingSymbol, TextHash, VectorGroup, VectorMatrix, embed_text_hash, nearest, vector_to_blob,
};
use ace_store::{FileRecord, SCHEMA_VERSION, Store};
use common::{Scratch, record, symbol};
use rusqlite::Connection;

// ── spy embedder ──

struct Spy {
    model: String,
    dim: usize,
    max_chars: usize,
    calls: Vec<Vec<String>>,
    /// Runs once, before the first batch is embedded (the "changed meanwhile" test).
    before_first_batch: Option<Box<dyn FnOnce()>>,
}

impl Spy {
    fn new(dim: usize) -> Spy {
        Spy::named("fake", dim)
    }

    fn named(model: &str, dim: usize) -> Spy {
        Spy {
            model: model.into(),
            dim,
            max_chars: 800,
            calls: Vec::new(),
            before_first_batch: None,
        }
    }

    fn texts_embedded(&self) -> usize {
        self.calls.iter().map(Vec::len).sum()
    }

    fn embed_one(&self, text: &str) -> Vec<f32> {
        spy_vector(text, self.dim)
    }

    fn embed_documents(&mut self, texts: &[String]) -> Vec<Vec<f32>> {
        if let Some(hook) = self.before_first_batch.take() {
            hook();
        }
        self.calls.push(texts.to_vec());
        texts.iter().map(|t| self.embed_one(t)).collect()
    }
}

/// A unit vector from the text's lower-cased `[a-z0-9_]` tokens, each hashed into `dim` signed
/// components (a random projection of the token bag).
fn spy_vector(text: &str, dim: usize) -> Vec<f32> {
    let lower = text.to_lowercase();
    let mut vector = vec![0f64; dim];
    let mut any = false;
    for token in lower
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
        .filter(|t| !t.is_empty())
    {
        any = true;
        for (i, slot) in vector.iter_mut().enumerate() {
            let h = xxhash_rust::xxh3::xxh3_64_with_seed(token.as_bytes(), i as u64);
            *slot += (h as f64 / u64::MAX as f64) * 2.0 - 1.0;
        }
    }
    if !any {
        vector[0] = 1.0;
    }
    let norm = vector.iter().map(|v| v * v).sum::<f64>().sqrt();
    vector.iter().map(|v| (v / norm) as f32).collect()
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    embedded: u64,
    reused: u64,
    total: u64,
}

fn text_of(symbol: &PendingSymbol, max_chars: usize) -> String {
    build_embed_text(
        &symbol.kind,
        &symbol.name,
        &symbol.signature,
        symbol.doc_comment.as_deref(),
        &symbol.relative_path,
        max_chars,
    )
}

/// Section 6.4 over the store operations, with a configurable batch size.
fn embed_project(
    store: &mut Store,
    spy: &mut Spy,
    force: bool,
    batch: usize,
    progress: &mut Vec<(u64, u64)>,
) -> Outcome {
    let (dim, max_chars) = (spy.dim as u32, spy.max_chars as u32);
    store
        .ensure_embed_model(&spy.model, dim, max_chars)
        .unwrap();
    if force {
        store.clear_vectors(&spy.model).unwrap();
    }
    let pending = store.pending_embed_symbols().unwrap();
    let total = pending.len() as u64;
    if total == 0 {
        progress.push((0, 0));
        return Outcome {
            embedded: 0,
            reused: 0,
            total: 0,
        };
    }
    let mut groups: Vec<(TextHash, String, Vec<i64>)> = Vec::new();
    let mut index: std::collections::HashMap<TextHash, usize> = Default::default();
    for symbol in &pending {
        let text = text_of(symbol, spy.max_chars);
        let hash = embed_text_hash(&text);
        match index.get(&hash) {
            Some(&at) => groups[at].2.push(symbol.id),
            None => {
                index.insert(hash, groups.len());
                groups.push((hash, text, vec![symbol.id]));
            }
        }
    }
    let phase1: Vec<(TextHash, Vec<i64>)> =
        groups.iter().map(|(h, _, ids)| (*h, ids.clone())).collect();
    let (linked, uncached) = store.link_cached(&spy.model, dim, &phase1).unwrap();
    let mut reused = linked;
    let mut done = linked;
    let mut embedded = 0;
    progress.push((done, total));
    for slice in uncached.chunks(batch) {
        let texts: Vec<String> = slice.iter().map(|&i| groups[i].1.clone()).collect();
        let vectors = spy.embed_documents(&texts);
        assert_eq!(vectors.len(), texts.len());
        let batch_groups: Vec<VectorGroup<'_>> = slice
            .iter()
            .zip(&vectors)
            .map(|(&i, vector)| VectorGroup {
                hash: groups[i].0,
                vector,
                symbol_ids: &groups[i].2,
            })
            .collect();
        let outcome = store
            .write_vector_batch(&spy.model, dim, max_chars, &batch_groups)
            .unwrap();
        embedded += outcome.embedded;
        reused += outcome.reused;
        done += slice.iter().map(|&i| groups[i].2.len() as u64).sum::<u64>();
        progress.push((done, total));
    }
    Outcome {
        embedded,
        reused,
        total,
    }
}

fn embed(store: &mut Store, spy: &mut Spy) -> Outcome {
    embed_project(store, spy, false, 32, &mut Vec::new())
}

// ── a small project (synthetic rows standing in for the cpp fixture) ──

fn documented(name: &str, kind: SymbolKind, line: u32, doc: &str) -> SymbolInfo {
    let mut s = symbol(name, kind, line);
    s.doc_comment = Some(doc.into());
    s
}

fn project() -> Vec<(FileRecord, Vec<SymbolInfo>)> {
    vec![
        (
            record("shape.cpp"),
            vec![
                symbol("Shape", SymbolKind::Class, 1),
                symbol("Shape::area", SymbolKind::Function, 5),
                symbol("Widget::resize", SymbolKind::Function, 9),
            ],
        ),
        (
            record("widget.h"),
            vec![
                documented("Widget", SymbolKind::Class, 1, "/** A drawable widget. */"),
                symbol("drawWidget", SymbolKind::Function, 8),
                symbol("width", SymbolKind::Property, 3),
                symbol("height", SymbolKind::Property, 4),
            ],
        ),
        (
            record("util/math.h"),
            vec![
                symbol("clamp", SymbolKind::Function, 1),
                symbol("lerp", SymbolKind::Function, 4),
                // Same embed text as nothing else: different path.
                symbol("width", SymbolKind::Property, 7),
            ],
        ),
        (
            record("dup.h"),
            vec![
                // Two symbols with identical embed text (same kind, name, signature, path).
                symbol("twin", SymbolKind::Function, 1),
                symbol("twin", SymbolKind::Function, 9),
            ],
        ),
    ]
}

fn build_bulk(store: &mut Store, files: &[(FileRecord, Vec<SymbolInfo>)]) {
    let mut writer = store.begin_bulk().unwrap();
    for (record, symbols) in files {
        writer.add_file(record, symbols, &[], &[]).unwrap();
    }
    writer.finish().unwrap();
}

fn new_project(label: &str) -> (Scratch, Store) {
    let scratch = Scratch::new(label);
    let mut store = Store::open(&scratch.db()).unwrap();
    build_bulk(&mut store, &project());
    (scratch, store)
}

fn raw(scratch: &Scratch) -> Connection {
    let conn = Connection::open(scratch.db()).unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    conn
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

// ── the nine `index-store-vectors.test.mjs` tests (store halves) ──

#[test]
fn embed_honours_the_embedders_input_limit() {
    let (_scratch, mut store) = new_project("limit");
    let mut spy = Spy::new(8);
    spy.max_chars = 24;
    embed(&mut store, &mut spy);
    let texts: Vec<&String> = spy.calls.iter().flatten().collect();
    assert!(!texts.is_empty());
    assert!(
        texts
            .iter()
            .all(|t| t.encode_utf16().count() <= spy.max_chars)
    );
    assert_eq!(
        store.get_meta("embedMaxChars").unwrap().as_deref(),
        Some("24")
    );
}

#[test]
fn embed_embeds_every_symbol_and_reports_status() {
    let (_scratch, mut store) = new_project("status");
    let before = store.embedding_status().unwrap();
    assert_eq!((before.model.as_deref(), before.dim), (None, None));
    assert_eq!(before.embedded, 0);
    assert_eq!(before.total, 12);

    let mut spy = Spy::new(8);
    let mut progress = Vec::new();
    let first = embed_project(&mut store, &mut spy, false, 4, &mut progress);
    assert_eq!(first.total, before.total);
    assert_eq!(first.embedded + first.reused, first.total);
    // The two `twin` symbols share one text: embedded once, reused once.
    assert_eq!((first.embedded, first.reused), (11, 1));
    assert!(spy.calls.len() > 1);
    assert!(spy.calls.iter().all(|batch| batch.len() <= 4));
    assert_eq!(progress.first(), Some(&(0, 12)));
    assert_eq!(progress.last(), Some(&(12, 12)));

    let after = store.embedding_status().unwrap();
    assert_eq!(after.model.as_deref(), Some("fake"));
    assert_eq!(after.dim, Some(8));
    assert_eq!(after.embedded, after.total);

    let calls = spy.calls.len();
    let second = embed(&mut store, &mut spy);
    assert_eq!(
        second,
        Outcome {
            embedded: 0,
            reused: 0,
            total: 0
        }
    );
    assert_eq!(spy.calls.len(), calls);
}

#[test]
fn reindexing_one_file_relinks_unchanged_texts_and_embeds_only_new_symbols() {
    let (_scratch, mut store) = new_project("relink-one");
    let mut spy = Spy::new(8);
    embed(&mut store, &mut spy);
    let total = store.embedding_status().unwrap().total;

    let (header, mut symbols) = project().swap_remove(1);
    symbols.push(symbol("addedLater", SymbolKind::Function, 20));
    store.replace_file(&header, &symbols, &[], &[]).unwrap();

    let status = store.embedding_status().unwrap();
    assert_eq!(status.total, total + 1);
    assert_eq!(status.embedded, total, "recreated rows relink immediately");

    spy.calls.clear();
    let result = embed(&mut store, &mut spy);
    assert_eq!(
        result,
        Outcome {
            embedded: 1,
            reused: 0,
            total: 1
        }
    );
    assert_eq!(spy.texts_embedded(), 1);
    assert!(spy.calls[0][0].contains("addedLater"));
    assert_eq!(store.embedding_status().unwrap().embedded, total + 1);
}

#[test]
fn switching_model_or_dim_clears_links_and_never_reuses_other_vectors() {
    let (_scratch, mut store) = new_project("switch");
    embed(&mut store, &mut Spy::new(8));
    let total = store.embedding_status().unwrap().total;
    assert_eq!(store.embedding_status().unwrap().embedded, total);

    let mut other = Spy::named("other", 4);
    let result = embed(&mut store, &mut other);
    assert_eq!(result.total, total);
    assert_eq!(result.embedded + result.reused, total);
    assert!(other.texts_embedded() > 0);
    let status = store.embedding_status().unwrap();
    assert_eq!(
        (status.model.as_deref(), status.dim, status.embedded),
        (Some("other"), Some(4), total)
    );

    // Same model name, another width: a full re-embed, nothing reused across widths.
    let mut wide = Spy::named("other", 6);
    let widened = embed(&mut store, &mut wide);
    assert_eq!(widened.total, total);
    assert_eq!(
        widened.reused, 1,
        "only the in-run duplicate text is reused"
    );
    assert_eq!(wide.texts_embedded() as u64, total - 1);

    // The matrix is 6 wide; a 4-wide query is the engine's error and `nearest` returns nothing.
    let matrix = store.load_vector_matrix().unwrap().unwrap();
    assert_eq!(matrix.dim, 6);
    assert_eq!(matrix.symbol_ids.len() as u64, total);
    assert!(nearest(&matrix, &[0.0; 4], 3).is_empty());
}

#[test]
fn force_clears_the_models_cache_and_reembeds_everything() {
    let (scratch, mut store) = new_project("force");
    let mut spy = Spy::new(8);
    let first = embed(&mut store, &mut spy);
    let first_texts = spy.texts_embedded();
    assert!(first_texts > 0);

    // Another model's cached vectors survive a forced run of this one.
    embed(&mut store, &mut Spy::named("keep", 8));
    embed(&mut store, &mut spy);
    spy.calls.clear();
    let forced = embed_project(&mut store, &mut spy, true, 32, &mut Vec::new());
    assert_eq!(forced.total, first.total);
    assert_eq!(forced.embedded, first.embedded);
    assert_eq!(spy.texts_embedded(), first_texts);
    assert_eq!(store.embedding_status().unwrap().embedded, first.total);
    let conn = raw(&scratch);
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM vector_cache WHERE model = 'keep'"
        ),
        first_texts as i64
    );

    store.clear_vectors("fake").unwrap();
    assert_eq!(store.embedding_status().unwrap().embedded, 0);
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM vector_cache WHERE model = 'fake'"
        ),
        0
    );
    let matrix = store.load_vector_matrix().unwrap().unwrap();
    assert!(nearest(&matrix, &[0.0; 8], 5).is_empty());
}

#[test]
fn a_bulk_rebuild_relinks_every_unchanged_vector_and_keeps_the_cache() {
    let (scratch, mut store) = new_project("rebuild");
    let mut spy = Spy::new(8);
    let first = embed(&mut store, &mut spy);
    let conn = raw(&scratch);
    let cached = count(&conn, "SELECT COUNT(*) FROM vector_cache");

    build_bulk(&mut store, &project());
    assert_eq!(store.embedding_status().unwrap().embedded, first.total);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM vector_cache"), cached);
    for key in ["embedModel", "embedDim", "embedMaxChars"] {
        assert!(store.get_meta(key).unwrap().is_some(), "{key} kept");
    }

    spy.calls.clear();
    let again = embed(&mut store, &mut spy);
    assert_eq!(
        again,
        Outcome {
            embedded: 0,
            reused: 0,
            total: 0
        }
    );
    assert!(spy.calls.is_empty());

    // A rebuild where one symbol's text changed: that symbol alone is pending.
    let mut files = project();
    files[0].1[0].signature = "class Shape final".into();
    build_bulk(&mut store, &files);
    let status = store.embedding_status().unwrap();
    assert_eq!(status.embedded, status.total - 1);
    assert_eq!(store.pending_embed_symbols().unwrap()[0].name, "Shape");
}

#[test]
fn nearest_ranks_same_named_overloads_as_separate_hits() {
    let (_scratch, mut store) = new_project("overloads");
    store
        .replace_file(
            &record("overloads.h"),
            &[
                documented(
                    "f",
                    SymbolKind::Function,
                    2,
                    "/// Frobnicate an integer quantity",
                ),
                documented(
                    "f",
                    SymbolKind::Function,
                    4,
                    "/// Frobnicate a real quantity",
                ),
            ],
            &[],
            &[],
        )
        .unwrap();
    let overload_ids: Vec<i64> = store
        .file_by_path("overloads.h")
        .unwrap()
        .unwrap()
        .symbols
        .iter()
        .map(|s| s.id.unwrap())
        .collect();
    assert_eq!(overload_ids.len(), 2);
    assert_ne!(overload_ids[0], overload_ids[1]);

    let mut spy = Spy::new(64);
    embed(&mut store, &mut spy);
    let query = spy.embed_one("frobnicate quantity overloads.h f");
    let matrix = store.load_vector_matrix().unwrap().unwrap();
    let hits = nearest(&matrix, &query, 5);
    assert_eq!(
        hits.iter().map(|h| h.rank).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    assert!(hits.windows(2).all(|w| w[0].similarity >= w[1].similarity));
    let mut ids: Vec<i64> = hits.iter().map(|h| h.symbol_id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 5);
    assert_eq!(
        hits.iter()
            .filter(|h| overload_ids.contains(&h.symbol_id))
            .count(),
        2,
        "both overloads surface"
    );

    let all = nearest(&matrix, &query, 10_000);
    assert_eq!(all.len() as u64, store.embedding_status().unwrap().total);
    assert_eq!(all.last().unwrap().rank as usize, all.len());
    // File ids come along with each hit.
    let overload_file = store.file_by_path("overloads.h").unwrap().unwrap();
    let file_id = store
        .all_files()
        .unwrap()
        .into_iter()
        .find(|f| f.relative_path == overload_file.relative_path)
        .unwrap()
        .id;
    assert!(
        all.iter()
            .filter(|h| overload_ids.contains(&h.symbol_id))
            .all(|h| h.file_id == file_id)
    );
}

#[test]
fn symbol_ids_are_set_and_unique() {
    let (_scratch, store) = new_project("ids");
    let files = store.all_files_without_references().unwrap();
    let mut ids: Vec<i64> = files
        .iter()
        .flat_map(|f| f.symbols.iter().map(|s| s.id.unwrap()))
        .collect();
    assert!(ids.iter().all(|id| *id > 0));
    let n = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), n);
}

#[test]
fn a_vector_computed_for_text_that_changed_meanwhile_is_not_attached() {
    let (scratch, mut store) = new_project("meanwhile");
    let mut spy = Spy::new(8);
    let db = scratch.db();
    spy.before_first_batch = Some(Box::new(move || {
        // Another process re-indexes widget.h while the first batch is being embedded.
        let mut other = Store::open(&db).unwrap();
        other
            .replace_file(
                &record("widget.h"),
                &[symbol("replacedDuringEmbed", SymbolKind::Function, 1)],
                &[],
                &[],
            )
            .unwrap();
    }));
    let result = embed(&mut store, &mut spy);
    assert!(result.embedded + result.reused < result.total);

    let conn = raw(&scratch);
    let mut statement = conn
        .prepare(
            "SELECT vc.textHash, s.name, s.kind, s.signature, s.docComment, f.relativePath
               FROM symbol_vectors sv
               JOIN symbols s ON s.id = sv.symbolId
               JOIN files f ON f.id = s.fileId
               JOIN vector_cache vc ON vc.id = sv.vectorId",
        )
        .unwrap();
    let rows: Vec<(Vec<u8>, String)> = statement
        .query_map([], |row| {
            let text = build_embed_text(
                &row.get::<_, String>(2)?,
                &row.get::<_, String>(1)?,
                &row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?.as_deref(),
                &row.get::<_, String>(5)?,
                800,
            );
            Ok((row.get(0)?, text))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!rows.is_empty());
    for (hash, text) in rows {
        assert_eq!(hash, embed_text_hash(&text), "stale vector for {text:?}");
    }
    let second = embed(&mut store, &mut Spy::new(8));
    assert!(
        second.embedded > 0,
        "the rewritten file's symbols stay pending"
    );
}

// ── schema, relink paths, operations ──

#[test]
fn a_stored_ace_rs_2_index_is_rebuilt_as_ace_rs_3() {
    let scratch = Scratch::new("schema-upgrade");
    {
        let conn = Connection::open(scratch.db()).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO meta VALUES ('version', 'ace-rs-2'), ('embedModel', 'stale');
             CREATE TABLE files (id INTEGER PRIMARY KEY, filePath TEXT);
             INSERT INTO files VALUES (1, '/old');",
        )
        .unwrap();
    }
    assert_eq!(SCHEMA_VERSION, "ace-rs-3");
    let store = Store::open(&scratch.db()).unwrap();
    assert_eq!(
        store.get_meta("version").unwrap().as_deref(),
        Some("ace-rs-3")
    );
    assert_eq!(store.get_meta("embedModel").unwrap(), None);
    assert!(store.all_files().unwrap().is_empty());
    let conn = raw(&scratch);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM vector_cache"), 0);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM symbol_vectors"), 0);
}

#[test]
fn a_root_never_embedded_relinks_nothing() {
    let (scratch, store) = new_project("no-model");
    let status = store.embedding_status().unwrap();
    assert_eq!((status.model, status.dim, status.embedded), (None, None, 0));
    assert!(store.load_vector_matrix().unwrap().is_none());
    assert_eq!(
        count(&raw(&scratch), "SELECT COUNT(*) FROM symbol_vectors"),
        0
    );
}

#[test]
fn delete_all_files_then_reinsert_relinks() {
    let (_scratch, mut store) = new_project("wipe");
    embed(&mut store, &mut Spy::new(8));
    let total = store.embedding_status().unwrap().total;
    store.delete_all_files().unwrap();
    assert_eq!(store.embedding_status().unwrap().embedded, 0);
    store
        .transaction(|store| {
            for (record, symbols) in project() {
                store.replace_file(&record, &symbols, &[], &[])?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(store.embedding_status().unwrap().embedded, total);
}

#[test]
fn a_missing_embed_max_chars_falls_back_to_the_registry_limit() {
    let model = "Snowflake/snowflake-arctic-embed-xs";
    let (scratch, mut store) = new_project("legacy-limit");
    embed(&mut store, &mut Spy::named(model, 16));
    let total = store.embedding_status().unwrap().total;
    raw(&scratch)
        .execute("DELETE FROM meta WHERE key = 'embedMaxChars'", [])
        .unwrap();
    build_bulk(&mut store, &project());
    assert_eq!(store.embedding_status().unwrap().embedded, total);
    // Incremental path too.
    let (file, symbols) = project().swap_remove(0);
    store.replace_file(&file, &symbols, &[], &[]).unwrap();
    assert_eq!(store.embedding_status().unwrap().embedded, total);
}

#[test]
fn the_fake_without_embed_max_chars_relinks_nothing() {
    let (scratch, mut store) = new_project("legacy-fake");
    embed(&mut store, &mut Spy::new(8));
    raw(&scratch)
        .execute("DELETE FROM meta WHERE key = 'embedMaxChars'", [])
        .unwrap();
    build_bulk(&mut store, &project());
    assert_eq!(store.embedding_status().unwrap().embedded, 0);
}

#[test]
fn ensure_embed_model_keeps_links_for_the_same_model_and_records_the_limit() {
    let (_scratch, mut store) = new_project("ensure");
    embed(&mut store, &mut Spy::new(8));
    let total = store.embedding_status().unwrap().total;
    store.ensure_embed_model("fake", 8, 500).unwrap();
    assert_eq!(store.embedding_status().unwrap().embedded, total);
    assert_eq!(store.get_meta("embedDim").unwrap().as_deref(), Some("8"));
    assert_eq!(
        store.get_meta("embedMaxChars").unwrap().as_deref(),
        Some("500")
    );
    store.ensure_embed_model("fake", 9, 500).unwrap();
    assert_eq!(store.embedding_status().unwrap().embedded, 0);
}

#[test]
fn write_vector_batch_checks_the_width() {
    let (_scratch, mut store) = new_project("width");
    store.ensure_embed_model("fake", 8, 800).unwrap();
    let pending = store.pending_embed_symbols().unwrap();
    let hash = embed_text_hash(&text_of(&pending[0], 800));
    let error = store
        .write_vector_batch(
            "fake",
            8,
            800,
            &[VectorGroup {
                hash,
                vector: &[0.5; 3],
                symbol_ids: &[pending[0].id],
            }],
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Embedder returned a 3-dim vector; expected 8"
    );
    assert_eq!(store.embedding_status().unwrap().embedded, 0);
}

#[test]
fn pending_symbols_come_in_id_order_with_their_text_sources() {
    let (_scratch, store) = new_project("pending");
    let pending = store.pending_embed_symbols().unwrap();
    assert_eq!(pending.len(), 12);
    assert!(pending.windows(2).all(|w| w[0].id < w[1].id));
    let widget = pending.iter().find(|p| p.name == "Widget").unwrap();
    assert_eq!(widget.kind, "class");
    assert_eq!(widget.relative_path, "widget.h");
    assert_eq!(
        widget.doc_comment.as_deref(),
        Some("/** A drawable widget. */")
    );
}

#[test]
fn the_matrix_load_rejects_a_blob_of_the_wrong_length() {
    let (scratch, mut store) = new_project("bad-blob");
    embed(&mut store, &mut Spy::new(8));
    let matrix = store.load_vector_matrix().unwrap().unwrap();
    assert_eq!(matrix.dim, 8);
    assert_eq!(matrix.data.len(), matrix.symbol_ids.len() * 8);
    assert!(matrix.symbol_ids.windows(2).all(|w| w[0] < w[1]));

    let conn = raw(&scratch);
    let (symbol_id, vector_id): (i64, i64) = conn
        .query_row(
            "SELECT symbolId, vectorId FROM symbol_vectors ORDER BY symbolId LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    conn.execute(
        "UPDATE vector_cache SET vec = ?1 WHERE id = ?2",
        rusqlite::params![vector_to_blob(&[1.0; 7]), vector_id],
    )
    .unwrap();
    let error = store.load_vector_matrix().unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "vector row for symbol {symbol_id} has 28 bytes; expected 32; run \"ace embed --force\""
        )
    );
}

// ── the exact scan ──

/// SplitMix64, so the check needs no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self, dim: usize) -> Vec<f32> {
        let v: Vec<f64> = (0..dim)
            .map(|_| (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0)
            .collect();
        let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        v.iter().map(|x| (x / norm) as f32).collect()
    }
}

#[test]
fn nearest_equals_a_brute_force_sort_on_1200_random_unit_vectors() {
    let dim = 16;
    let mut rng = Rng(42);
    let n = 1200;
    let mut matrix = VectorMatrix {
        dim,
        symbol_ids: Vec::new(),
        file_ids: Vec::new(),
        data: Vec::new(),
    };
    for i in 0..n {
        matrix.symbol_ids.push(i as i64 * 3 + 1);
        matrix.file_ids.push(i as i64 / 10);
        matrix.data.extend(rng.unit(dim));
    }
    for _ in 0..5 {
        let query = rng.unit(dim);
        let mut brute: Vec<(f64, i64, i64)> = (0..n)
            .map(|i| {
                let mut sum = 0.0f64;
                for (q, r) in query.iter().zip(&matrix.data[i * dim..(i + 1) * dim]) {
                    sum += f64::from(*q) * f64::from(*r);
                }
                (sum, matrix.symbol_ids[i], matrix.file_ids[i])
            })
            .collect();
        brute.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(a.1.cmp(&b.1)));
        for k in [1, 5, 200, 1199, 1200, 5000] {
            let hits = nearest(&matrix, &query, k);
            assert_eq!(hits.len(), k.min(n));
            for (position, hit) in hits.iter().enumerate() {
                let (similarity, symbol_id, file_id) = brute[position];
                assert_eq!(hit.symbol_id, symbol_id);
                assert_eq!(hit.file_id, file_id);
                assert_eq!(hit.similarity.to_bits(), similarity.to_bits());
                assert_eq!(hit.rank as usize, position + 1);
            }
        }
    }
    assert!(nearest(&matrix, &rng.unit(dim), 0).is_empty());
}

#[test]
fn nearest_breaks_ties_by_symbol_id_and_sums_sequentially() {
    let matrix = VectorMatrix {
        dim: 2,
        symbol_ids: vec![9, 4, 7, 2],
        file_ids: vec![1, 1, 2, 2],
        data: vec![1.0, 0.0, 1.0, 0.0, 0.0, 1.0, -0.0, -1.0],
    };
    let hits = nearest(&matrix, &[1.0, 0.0], 4);
    let order: Vec<(i64, u32)> = hits.iter().map(|h| (h.symbol_id, h.rank)).collect();
    // 4 and 9 tie at 1; 2 (-0) and 7 (0) tie at zero.
    assert_eq!(order, [(4, 1), (9, 2), (2, 3), (7, 4)]);

    // Sequential f64 sum of exact f32 products: (0.1·0.1 + 0.2·0.2) + 0.3·0.3, in that order.
    let (a, b, c) = (0.1f32, 0.2f32, 0.3f32);
    let row = VectorMatrix {
        dim: 3,
        symbol_ids: vec![1],
        file_ids: vec![1],
        data: vec![a, b, c],
    };
    let expected = 0.0f64
        + f64::from(a) * f64::from(a)
        + f64::from(b) * f64::from(b)
        + f64::from(c) * f64::from(c);
    assert_eq!(
        nearest(&row, &[a, b, c], 1)[0].similarity.to_bits(),
        expected.to_bits()
    );
    let empty = VectorMatrix {
        dim: 3,
        symbol_ids: vec![],
        file_ids: vec![],
        data: vec![],
    };
    assert!(nearest(&empty, &[a, b, c], 5).is_empty());
}
