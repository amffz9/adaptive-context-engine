//! VectorGeneration: the examples of its part contract (plans/query-daemon.md, section 3). A
//! reader tells, inside its own read transaction, whether the vector matrix is the one it has.

mod common;

use ace_core::SymbolKind;
use ace_core::embedding::build_embed_text;
use ace_store::vectors::{VectorGroup, embed_text_hash};
use ace_store::{Generation, Store};
use common::{Scratch, record, symbol};
use rusqlite::Connection;

const MODEL: &str = "fake";
const DIM: u32 = 4;

fn generation(store: &Store) -> Generation {
    store
        .vector_generation()
        .expect("read")
        .expect("the index has a generation")
}

/// Two files of two symbols each.
fn indexed(scratch: &Scratch) -> Store {
    let mut store = Store::open(&scratch.db()).expect("open");
    for (path, names) in [("a.ts", ["alpha", "beta"]), ("b.ts", ["gamma", "delta"])] {
        store
            .replace_file(
                &record(path),
                &[
                    symbol(names[0], SymbolKind::Function, 1),
                    symbol(names[1], SymbolKind::Function, 5),
                ],
                &[],
                &[],
            )
            .expect("insert");
    }
    store
}

fn vector_for(text: &str) -> Vec<f32> {
    let hash = embed_text_hash(text);
    (0..DIM as usize)
        .map(|i| f32::from(hash[i]) / 255.0 + 0.01)
        .collect()
}

/// Embeds every pending symbol, one group per symbol, in one batch.
fn embed_pending(store: &mut Store) {
    store
        .ensure_embed_model(MODEL, DIM, 800)
        .expect("embed model");
    let pending = store.pending_embed_symbols().expect("pending");
    let texts: Vec<String> = pending
        .iter()
        .map(|p| {
            build_embed_text(
                &p.kind,
                &p.name,
                &p.signature,
                p.doc_comment.as_deref(),
                &p.relative_path,
                800,
            )
        })
        .collect();
    let vectors: Vec<Vec<f32>> = texts.iter().map(|t| vector_for(t)).collect();
    let ids: Vec<[i64; 1]> = pending.iter().map(|p| [p.id]).collect();
    let groups: Vec<VectorGroup<'_>> = texts
        .iter()
        .zip(&vectors)
        .zip(&ids)
        .map(|((text, vector), id)| VectorGroup {
            hash: embed_text_hash(text),
            vector,
            symbol_ids: id,
        })
        .collect();
    store
        .write_vector_batch(MODEL, DIM, 800, &groups)
        .expect("write batch");
}

fn embedded(scratch: &Scratch) -> Store {
    let mut store = indexed(scratch);
    embed_pending(&mut store);
    store
}

#[test]
fn a_new_index_has_a_generation_with_counters_moved_by_its_writes() {
    let scratch = Scratch::new("gen-new");
    let store = Store::open(&scratch.db()).expect("open");
    let fresh = generation(&store);
    assert_eq!(fresh.epoch.len(), 32);
    assert!(fresh.epoch.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!((fresh.links, fresh.content), (0, 0));
    drop(store);
    let store = embedded(&scratch);
    let after = generation(&store);
    assert_eq!(after.epoch, fresh.epoch);
    assert_eq!(after.links, 4, "one per link inserted");
    assert_eq!(
        after.content, 0,
        "new vectors are not in any matrix until linked"
    );
}

#[test]
fn a_lookup_with_nothing_changed_sees_the_same_generation() {
    let scratch = Scratch::new("gen-same");
    let store = embedded(&scratch);
    let first = generation(&store);
    store.load_vector_matrix().expect("matrix");
    store.all_files().expect("files");
    assert_eq!(generation(&store), first);
    drop(store);
    // Opening an index that has its triggers writes nothing.
    let reopened = Store::open(&scratch.db()).expect("reopen");
    assert_eq!(generation(&reopened), first);
}

#[test]
fn refreshing_an_edited_file_changes_links() {
    let scratch = Scratch::new("gen-edit");
    let mut store = embedded(&scratch);
    let before = generation(&store);
    // One file re-indexed: its rows are deleted (cascading to its links) and inserted again.
    store
        .replace_file(
            &record("a.ts"),
            &[symbol("alpha", SymbolKind::Function, 2)],
            &[],
            &[],
        )
        .expect("refresh");
    let after = generation(&store);
    assert_eq!(after.epoch, before.epoch);
    assert_ne!(after.links, before.links);
    assert_eq!(after.content, before.content);
    // Deleting a file cascades to its links too.
    store.delete_file("b.ts").expect("delete");
    assert_ne!(generation(&store).links, after.links);
}

#[test]
fn embed_force_changes_links_and_content() {
    let scratch = Scratch::new("gen-force");
    let mut store = embedded(&scratch);
    let before = generation(&store);
    store.clear_vectors(MODEL).expect("clear");
    embed_pending(&mut store);
    let after = generation(&store);
    assert_eq!(after.epoch, before.epoch);
    assert_ne!(after.links, before.links);
    assert_ne!(after.content, before.content);
}

#[test]
fn rows_written_by_plain_sql_move_the_counters() {
    let scratch = Scratch::new("gen-sql");
    let store = embedded(&scratch);
    let before = generation(&store);
    // A connection that never ran `ensure` (an older ace, a script).
    let raw = Connection::open(scratch.db()).expect("raw");
    raw.execute_batch("PRAGMA foreign_keys = ON").expect("fk");
    raw.execute(
        "DELETE FROM symbol_vectors WHERE symbolId = (SELECT MIN(symbolId) FROM symbol_vectors)",
        [],
    )
    .expect("delete link");
    let links = generation(&store);
    assert_eq!(links.links, before.links + 1);
    assert_eq!(links.content, before.content);
    raw.execute(
        "UPDATE vector_cache SET vec = zeroblob(16) WHERE id = (SELECT MIN(id) FROM vector_cache)",
        [],
    )
    .expect("rewrite vector");
    let content = generation(&store);
    assert_eq!(content.content, before.content + 1);
    raw.execute("DELETE FROM symbols", []).expect("cascade");
    assert!(generation(&store).links > content.links);
}

#[test]
fn reindex_changes_links_and_recreated_tables_get_a_new_epoch() {
    let scratch = Scratch::new("gen-reindex");
    let mut store = embedded(&scratch);
    let before = generation(&store);
    {
        // `ace reindex`: one bulk build (the relinker links unchanged texts again).
        let mut bulk = store.begin_bulk().expect("bulk");
        bulk.add_file(
            &record("a.ts"),
            &[symbol("alpha", SymbolKind::Function, 1)],
            &[],
            &[],
        )
        .expect("add");
        bulk.finish().expect("finish");
    }
    let rebuilt = generation(&store);
    assert_eq!(rebuilt.epoch, before.epoch, "the tables were not dropped");
    assert_eq!(
        rebuilt.links,
        before.links + 1,
        "moved once, not once per link"
    );
    drop(store);
    // The link triggers the build dropped are back, so other writers move the counter again.
    let raw = Connection::open(scratch.db()).expect("raw");
    let triggers: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'vgen_%'",
            [],
            |row| row.get(0),
        )
        .expect("triggers");
    assert_eq!(triggers, 5);
    drop(raw);

    // A build with another schema drops and recreates every table.
    let raw = Connection::open(scratch.db()).expect("raw");
    raw.execute("UPDATE meta SET value = 'other' WHERE key = 'version'", [])
        .expect("schema");
    drop(raw);
    let store = Store::open(&scratch.db()).expect("recreate");
    let recreated = generation(&store);
    assert_ne!(recreated.epoch, before.epoch);
    assert_eq!((recreated.links, recreated.content), (0, 0));
}

#[test]
fn a_bulk_build_that_is_rolled_back_keeps_the_link_triggers() {
    let scratch = Scratch::new("gen-bulk-rollback");
    let mut store = embedded(&scratch);
    let before = generation(&store);
    drop(store.begin_bulk().expect("bulk"));
    assert_eq!(generation(&store), before);
    let raw = Connection::open(scratch.db()).expect("raw");
    raw.execute(
        "DELETE FROM symbol_vectors WHERE symbolId = (SELECT MIN(symbolId) FROM symbol_vectors)",
        [],
    )
    .expect("delete link");
    assert_eq!(generation(&store).links, before.links + 1);
}

#[test]
fn an_index_that_lost_its_triggers_gets_them_back_with_a_new_epoch() {
    let scratch = Scratch::new("gen-lost");
    let store = embedded(&scratch);
    let before = generation(&store);
    drop(store);
    let raw = Connection::open(scratch.db()).expect("raw");
    raw.execute_batch("DROP TRIGGER vgen_links_ad")
        .expect("drop");
    drop(raw);
    let store = Store::open(&scratch.db()).expect("reopen");
    let after = generation(&store);
    assert_ne!(after.epoch, before.epoch);
    assert_eq!((after.links, after.content), (0, 0));
}

#[test]
fn an_index_that_cannot_be_written_opens_without_a_generation() {
    let scratch = Scratch::new("gen-busy");
    let store = embedded(&scratch);
    drop(store);
    let raw = Connection::open(scratch.db()).expect("raw");
    raw.execute_batch("DROP TRIGGER vgen_links_ad")
        .expect("drop");
    // Another connection holds the write lock, so `ensure` cannot write (as in a read-only
    // directory); it does not wait for it.
    raw.execute_batch("BEGIN IMMEDIATE").expect("hold");
    let started = std::time::Instant::now();
    let store = Store::open(&scratch.db()).expect("the open still succeeds");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert_eq!(store.vector_generation().expect("read"), None);
    assert!(store.load_vector_matrix_at().expect("matrix").is_some());
    assert_eq!(
        store
            .load_vector_matrix_at()
            .expect("matrix")
            .expect("model")
            .generation,
        None,
        "a matrix read without a generation must not be kept"
    );
    raw.execute_batch("ROLLBACK").expect("release");
}

#[test]
fn the_matrix_and_its_generation_come_from_one_snapshot() {
    let scratch = Scratch::new("gen-snapshot");
    let store = embedded(&scratch);
    let read = store
        .load_vector_matrix_at()
        .expect("matrix")
        .expect("model");
    assert_eq!(read.generation, Some(generation(&store)));
    assert_eq!(read.matrix.symbol_ids.len(), 4);
    assert_eq!(
        Some(read.matrix),
        store.load_vector_matrix().expect("plain")
    );
}
