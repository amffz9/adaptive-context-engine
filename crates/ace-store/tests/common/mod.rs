//! Synthetic rows and scratch directories shared by the store tests.
#![allow(
    dead_code,
    reason = "each test crate uses a different subset of this module"
)]

use ace_core::{
    ImportBinding, ImportBindingKind, ImportInfo, ReferenceInfo, ReferenceKind, SymbolInfo,
    SymbolKind,
};
use ace_store::FileRecord;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A fresh empty directory under the system temp dir, removed on drop.
pub struct Scratch {
    pub dir: PathBuf,
}

impl Scratch {
    pub fn new(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ace-store-test-{}-{}-{label}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch { dir }
    }

    pub fn db(&self) -> PathBuf {
        self.dir.join("ace.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn record(relative_path: &str) -> FileRecord {
    FileRecord {
        file_path: format!("/root/{relative_path}"),
        relative_path: relative_path.to_string(),
        file_hash: format!("hash-{relative_path}"),
        total_tokens: 100,
        mtime_ms: 1_700_000_000_123.5,
        size: 4096,
        last_indexed: 1_700_000_000_999,
        parsed: true,
        body: None,
    }
}

pub fn symbol(name: &str, kind: SymbolKind, line_start: u32) -> SymbolInfo {
    SymbolInfo {
        id: None,
        name: name.to_string(),
        kind,
        line_start,
        line_end: line_start + 2,
        doc_comment: None,
        signature: format!("{} {name}()", kind.as_str()),
        tokens: 7,
        signature_tokens: 3,
        children: Vec::new(),
        exported: false,
        parent: None,
    }
}

pub fn import(source: &str, line: u32) -> ImportInfo {
    ImportInfo {
        source: source.to_string(),
        names: vec!["a".into(), "b".into()],
        line,
        bindings: Some(vec![ImportBinding {
            imported_name: "a".into(),
            local_name: "a".into(),
            line,
            column: 10,
            local_line: None,
            local_column: None,
            kind: ImportBindingKind::Named,
            type_only: Some(true),
        }]),
    }
}

pub fn reference(kind: ReferenceKind, name: &str, line: u32, column: u32) -> ReferenceInfo {
    ReferenceInfo {
        kind,
        name: name.to_string(),
        line,
        column,
        source: None,
        context_symbol: None,
    }
}

/// `items` with the store-assigned ids cleared, for comparing with what was inserted.
pub fn without_ids(mut items: Vec<SymbolInfo>) -> Vec<SymbolInfo> {
    for item in &mut items {
        item.id = None;
    }
    items
}

/// Whether the bundled SQLite's bm25 ranks equal the oracle's down to the last bit. FTS5 computes
/// them with libm `log`, which macOS rounds differently from the platform the oracle digests were
/// recorded on, so there only the result order is expected to match (boundary fact 3).
pub const BM25_BITS_MATCH_ORACLE: bool = !cfg!(target_os = "macos");
