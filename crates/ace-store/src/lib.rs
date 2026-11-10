//! Store (boundary part: SQLite). Calls nothing but `ace-core`. Packet P4.
//! Contract: `plans/rust-port/contracts/store.md`.

use ace_core::{FileIndex, ImportInfo, ReferenceInfo, SymbolInfo};
use std::path::Path;

/// Anything that can go wrong in the store. Messages are for stderr, never parsed.
#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Other(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite: {e}"),
            StoreError::Io(e) => write!(f, "io: {e}"),
            StoreError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

pub type StoreResult<T> = Result<T, StoreError>;

/// The row for one file (without its symbols, imports and references).
#[derive(Debug, Clone, PartialEq)]
pub struct FileRecord {
    pub file_path: String,
    pub relative_path: String,
    pub file_hash: String,
    pub total_tokens: u32,
    pub mtime_ms: f64,
    pub size: u64,
    pub last_indexed: i64,
}

/// What change detection needs about a stored file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileStamp {
    pub id: i64,
    pub relative_path: String,
    pub mtime_ms: f64,
    pub size: u64,
    pub file_hash: String,
}

/// A symbol row with the path of its file (reads for `refs`).
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolHit {
    pub relative_path: String,
    pub symbol: SymbolInfo,
}

/// A reference row with its identity (the merge key for name and source matches) and file.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceHit {
    pub row_id: i64,
    pub relative_path: String,
    pub reference: ReferenceInfo,
}

/// Symbols and references that may match one `refs` query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReferenceCandidates {
    pub symbols: Vec<SymbolHit>,
    pub references: Vec<ReferenceHit>,
}

/// Aggregates for `stats`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreStats {
    pub files: u64,
    pub symbols: u64,
    pub total_tokens: u64,
    pub signature_tokens: u64,
    pub relative_paths: Vec<String>,
}

/// The index for one root.
#[derive(Debug)]
pub struct Store {
    _private: (),
}

impl Store {
    /// Opens (creating if needed) the index file at `path`; WAL, foreign keys, busy timeout 5000 ms,
    /// schema check (a mismatch drops and recreates every table).
    pub fn open(path: &Path) -> StoreResult<Store> {
        let _ = path;
        unimplemented!("packet P4")
    }

    /// Takes the per-root writer lock, waiting without a timeout. `on_wait` runs once if the lock is busy.
    pub fn lock_writer(&self, on_wait: &mut dyn FnMut()) -> StoreResult<WriterLock> {
        let _ = on_wait;
        unimplemented!("packet P4")
    }

    /// Starts one write transaction for a build that begins with no file rows.
    pub fn begin_bulk(&mut self) -> StoreResult<BulkWriter<'_>> {
        unimplemented!("packet P4")
    }

    /// Deletes the file's old rows (cascade) and inserts the new ones. Order of the slices is preserved.
    pub fn replace_file(
        &mut self,
        record: &FileRecord,
        symbols: &[SymbolInfo],
        imports: &[ImportInfo],
        references: &[ReferenceInfo],
    ) -> StoreResult<()> {
        let _ = (record, symbols, imports, references);
        unimplemented!("packet P4")
    }

    /// Removes one file's rows.
    pub fn delete_file(&mut self, relative_path: &str) -> StoreResult<()> {
        let _ = relative_path;
        unimplemented!("packet P4")
    }

    /// Updates stored mtime and size only (content hash unchanged).
    pub fn touch_file(&mut self, id: i64, mtime_ms: f64, size: u64) -> StoreResult<()> {
        let _ = (id, mtime_ms, size);
        unimplemented!("packet P4")
    }

    /// Removes every file row (macro-rule key change, schema refresh).
    pub fn delete_all_files(&mut self) -> StoreResult<()> {
        unimplemented!("packet P4")
    }

    /// Every stored file, for change detection.
    pub fn all_files(&self) -> StoreResult<Vec<FileStamp>> {
        unimplemented!("packet P4")
    }

    pub fn get_meta(&self, key: &str) -> StoreResult<Option<String>> {
        let _ = key;
        unimplemented!("packet P4")
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> StoreResult<()> {
        let _ = (key, value);
        unimplemented!("packet P4")
    }

    /// One file with its symbols and imports (no references), by relative path.
    pub fn file_by_path(&self, relative_path: &str) -> StoreResult<Option<FileIndex>> {
        let _ = relative_path;
        unimplemented!("packet P4")
    }

    /// Files that may contain a symbol matching `query`: FTS over the tokens, name `LIKE`, path `LIKE`.
    /// Symbols and imports loaded, references empty.
    pub fn search_candidates(&self, query: &str, tokens: &[String]) -> StoreResult<Vec<FileIndex>> {
        let _ = (query, tokens);
        unimplemented!("packet P4")
    }

    /// Relative paths for `locate`: prefilter by `LIKE`, or every path when the prefilter finds nothing.
    pub fn locate_candidates(&self, query: &str, tokens: &[String]) -> StoreResult<Vec<String>> {
        let _ = (query, tokens);
        unimplemented!("packet P4")
    }

    /// Symbols and references that may match `query` for `refs`, in per-file extraction order.
    pub fn reference_candidates(
        &self,
        query: &str,
        exact: bool,
    ) -> StoreResult<ReferenceCandidates> {
        let _ = (query, exact);
        unimplemented!("packet P4")
    }

    /// Files whose relative path starts with `prefix` (`""` for all), with symbols, sorted by code point.
    pub fn list_directory(&self, prefix: &str) -> StoreResult<Vec<FileIndex>> {
        let _ = prefix;
        unimplemented!("packet P4")
    }

    pub fn stats(&self) -> StoreResult<StoreStats> {
        unimplemented!("packet P4")
    }

    /// Calls `visit` for every file in code-point path order with symbols, imports and references
    /// in insertion order (the `debug dump-index` source).
    pub fn for_each_file(&self, visit: &mut dyn FnMut(FileIndex)) -> StoreResult<()> {
        let _ = visit;
        unimplemented!("packet P4")
    }
}

/// Held while this process is the writer for a root; released on drop.
#[derive(Debug)]
pub struct WriterLock {
    _private: (),
}

/// One write transaction for a cold build.
#[derive(Debug)]
pub struct BulkWriter<'a> {
    _store: &'a mut Store,
}

impl BulkWriter<'_> {
    pub fn add_file(
        &mut self,
        record: &FileRecord,
        symbols: &[SymbolInfo],
        imports: &[ImportInfo],
        references: &[ReferenceInfo],
    ) -> StoreResult<()> {
        let _ = (record, symbols, imports, references);
        unimplemented!("packet P4")
    }

    /// Creates the secondary and full-text indexes, commits, truncates the WAL.
    pub fn finish(self) -> StoreResult<()> {
        unimplemented!("packet P4")
    }
}
