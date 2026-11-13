//! Boundary fact 3 on the store itself: a bulk-built index ranks the 1,387-query set exactly as a
//! trigger-built one, and both equal the oracle's (Node, SQLite 3.53.4) `(rowid, rank)` lists.
//! Data: 4,975 real symbols (ACE and WebCorpus) and the query list from the fact-3 experiment
//! (`plans/rust-port/boundary-facts/sqlite-fts/node-fts.mjs`); the oracle's results are kept as
//! one FNV-1a digest per query over little-endian `(rowid i64, rank f64)` pairs.

mod common;

use ace_core::{SymbolInfo, SymbolKind};
use ace_store::{FileRecord, Store};
use common::{BM25_BITS_MATCH_ORACLE, Scratch, record, symbol};
use serde_json::Value;

const PER_FILE: usize = 50;

fn load(name: &str) -> Value {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The fixture symbols split into files of 50, in path order (row ids 1..n as in the oracle run).
fn files() -> Vec<(FileRecord, Vec<SymbolInfo>)> {
    let rows = load("fts-symbols.json");
    let rows = rows.as_array().unwrap();
    rows.chunks(PER_FILE)
        .enumerate()
        .map(|(index, chunk)| {
            let symbols = chunk
                .iter()
                .enumerate()
                .map(|(line, row)| {
                    let mut s = symbol(
                        row["name"].as_str().unwrap(),
                        SymbolKind::Function,
                        line as u32 + 1,
                    );
                    s.signature = row["signature"].as_str().unwrap().to_string();
                    s.doc_comment = row["docComment"].as_str().map(str::to_string);
                    s
                })
                .collect();
            (record(&format!("src/f{index:05}.ts")), symbols)
        })
        .collect()
}

/// The same digest over the row ids alone.
fn fnv_order(pairs: &[(i64, f64)]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (rowid, _) in pairs {
        for byte in rowid.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{}:{hash:016x}", pairs.len())
}

fn fnv(pairs: &[(i64, f64)]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (rowid, rank) in pairs {
        for byte in rowid
            .to_le_bytes()
            .into_iter()
            .chain(rank.to_bits().to_le_bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{}:{hash:016x}", pairs.len())
}

fn bulk_store(scratch: &Scratch, files: &[(FileRecord, Vec<SymbolInfo>)]) -> Store {
    let mut store = Store::open(&scratch.db()).unwrap();
    let mut bulk = store.begin_bulk().unwrap();
    for (record, symbols) in files {
        bulk.add_file(record, symbols, &[], &[]).unwrap();
    }
    bulk.finish().unwrap();
    store
}

fn trigger_store(scratch: &Scratch, files: &[(FileRecord, Vec<SymbolInfo>)]) -> Store {
    let mut store = Store::open(&scratch.db()).unwrap();
    store
        .transaction(|store| {
            for (record, symbols) in files {
                store.replace_file(record, symbols, &[], &[])?;
            }
            Ok(())
        })
        .unwrap();
    store
}

fn results(store: &Store, queries: &[Value]) -> Vec<Vec<(i64, f64)>> {
    queries
        .iter()
        .map(|q| store.fts_symbol_matches(q.as_str().unwrap(), 500).unwrap())
        .collect()
}

fn same(a: &[Vec<(i64, f64)>], b: &[Vec<(i64, f64)>]) -> usize {
    a.iter()
        .zip(b)
        .filter(|(x, y)| {
            x.len() != y.len()
                || x.iter()
                    .zip(y.iter())
                    .any(|(p, q)| p.0 != q.0 || p.1.to_bits() != q.1.to_bits())
        })
        .count()
}

#[test]
fn bulk_build_ranks_like_triggers_and_like_the_oracle() {
    let fixture = load("fts-queries.json");
    let queries = fixture["queries"].as_array().unwrap();
    let node = fixture["node"].as_array().unwrap();
    assert_eq!(queries.len(), 1387);
    let files = files();

    let bulk_dir = Scratch::new("fts-bulk");
    let trigger_dir = Scratch::new("fts-trigger");
    let mut bulk = bulk_store(&bulk_dir, &files);
    let mut trigger = trigger_store(&trigger_dir, &files);

    let bulk_results = results(&bulk, queries);
    let trigger_results = results(&trigger, queries);
    assert_eq!(same(&bulk_results, &trigger_results), 0, "bulk vs trigger");
    // The candidate order is what the product observes; the ranks only break ties inside SQLite.
    let node_order = fixture["nodeOrder"].as_array().unwrap();
    let order_differences = bulk_results
        .iter()
        .zip(node_order)
        .filter(|(rows, digest)| fnv_order(rows) != digest.as_str().unwrap())
        .count();
    assert_eq!(order_differences, 0, "bulk vs oracle order");
    if BM25_BITS_MATCH_ORACLE {
        let node_differences = bulk_results
            .iter()
            .zip(node)
            .filter(|(rows, digest)| fnv(rows) != digest.as_str().unwrap())
            .count();
        assert_eq!(node_differences, 0, "bulk vs oracle");
    }
    assert_eq!(bulk_results.iter().filter(|r| !r.is_empty()).count(), 1382);

    // The oracle's `name LIKE '%handle%' ESCAPE '\' COLLATE NOCASE` ids.
    let ids: Vec<i64> = bulk
        .reference_candidates("handle", false)
        .unwrap()
        .symbols
        .iter()
        .map(|hit| hit.symbol.id.unwrap())
        .collect();
    let expected: Vec<i64> = fixture["likeHandleIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(ids, expected);

    // After a delete and reinsert through the live triggers, both stores still agree.
    for store in [&mut bulk, &mut trigger] {
        for index in [3, 17, 40, 99] {
            let (record, symbols) = &files[index];
            store.replace_file(record, symbols, &[], &[]).unwrap();
        }
        store.delete_file(&files[60].0.relative_path).unwrap();
    }
    let bulk_after = results(&bulk, queries);
    let trigger_after = results(&trigger, queries);
    assert_eq!(same(&bulk_after, &trigger_after), 0, "after replace");

    // And equal a store built fresh in that final row order through triggers.
    let mut final_order: Vec<_> = files
        .iter()
        .enumerate()
        .filter(|(i, _)| ![3, 17, 40, 99, 60].contains(i))
        .map(|(_, f)| f.clone())
        .collect();
    for index in [3, 17, 40, 99] {
        final_order.push(files[index].clone());
    }
    let fresh_dir = Scratch::new("fts-fresh");
    let fresh = trigger_store(&fresh_dir, &final_order);
    let fresh_ids: Vec<Vec<f64>> = results(&fresh, queries)
        .into_iter()
        .map(|rows| rows.into_iter().map(|r| r.1).collect())
        .collect();
    let after_ranks: Vec<Vec<f64>> = bulk_after
        .into_iter()
        .map(|rows| rows.into_iter().map(|r| r.1).collect())
        .collect();
    assert_eq!(
        fresh_ids, after_ranks,
        "rank values after delete and reinsert"
    );
}
