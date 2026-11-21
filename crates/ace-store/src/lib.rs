//! Store (boundary part: SQLite). Calls nothing but `ace-core`.
//!
//! Every statement is prepared lazily through the connection's statement cache, so a warm
//! command prepares only what it runs. Rows of one file come back in insertion (row-id) order,
//! which is extraction order.

// Library code returns errors and leaves printing to the front end (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

mod generation;
pub mod in_use;
mod lean;
pub mod lock;
mod refs_blob;
mod rows;
mod schema;
mod sql;
pub mod vectors;

pub use generation::Generation;
pub use in_use::{InUse, InUseMark};
pub use lock::{Holder, LockWait, LockWaitReport};
pub use schema::SCHEMA_VERSION;

use ace_core::relevance::{
    escape_like_pattern, last_qualified_segment, normalize_path, normalize_text,
};
use ace_core::work::{Interrupt, Registration, WorkToken};
use ace_core::{FileIndex, ImportInfo, ReferenceInfo, SymbolInfo, SymbolKind};
use rows::{FileRow, SYMBOL_WIDTH};
use rusqlite::{CachedStatement, Connection, ErrorCode, OptionalExtension, params};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Anything that can go wrong in the store. Messages are for stderr, never parsed.
#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Other(String),
    /// The work's token was cancelled: a statement was interrupted or a lock wait stopped.
    Cancelled,
    /// A damaged index would have been deleted and recreated, but a host holds it open.
    InUse(InUse),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite: {e}"),
            StoreError::Io(e) => write!(f, "io: {e}"),
            StoreError::Other(m) => f.write_str(m),
            StoreError::Cancelled => f.write_str("cancelled"),
            StoreError::InUse(in_use) => in_use.fmt(f),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
            StoreError::Cancelled
        } else {
            StoreError::Sqlite(e)
        }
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
    /// False when no language extracts symbols from the file (indexed for its tokens only).
    pub parsed: bool,
    /// The words of the file's lines for the body index; `None` stores none.
    pub body: Option<ace_core::body::FileBody>,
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

/// A reference with its identity (the merge key for name and source matches) and file.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceHit {
    /// `(fileId << 32) | position in the file`: sorts by file id, then extraction order.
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
    /// Files indexed for their token count only (`files.parsed = 0`).
    pub raw_files: u64,
    pub raw_file_tokens: u64,
    /// Paths of parsed files only, in row order (the language counts).
    pub relative_paths: Vec<String>,
}

/// What `ace query`'s FTS seeding reads about one symbol row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSeed {
    pub file_id: i64,
    pub name: String,
    pub signature: String,
    pub doc_comment: Option<String>,
}

/// A symbol as `ace query` scores it: the columns ranking reads, nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateSymbol {
    pub id: i64,
    pub name: String,
    pub kind: SymbolKind,
    pub line_start: u32,
    pub doc_comment: Option<String>,
    pub signature: String,
    pub exported: bool,
}

/// An import as `ace query` scores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateImport {
    pub source: String,
    pub names: Vec<String>,
    pub line: u32,
}

/// A file as `ace query` scores it: path, symbols and imports, no references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateFile {
    pub id: i64,
    pub relative_path: String,
    pub symbols: Vec<CandidateSymbol>,
    pub imports: Vec<CandidateImport>,
}

/// How much of the index has vectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingStatus {
    pub model: Option<String>,
    /// The precision of the stored vectors (`q8` when the index predates dtype selection);
    /// `None` exactly when `model` is.
    pub dtype: Option<String>,
    pub dim: Option<u32>,
    pub embedded: u64,
    pub total: u64,
}

/// What a host that keeps a connection open gives it ([`Store::set_limits`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConnectionLimits {
    /// Page cache in KiB.
    pub cache_kib: u64,
    /// Bytes of the file mapped into memory (`0`: none).
    pub mmap_bytes: u64,
    /// Bytes the WAL file is truncated to after a checkpoint resets it.
    pub wal_limit: u64,
}

/// SQLite's interrupt for one connection, fired by a cancelled [`WorkToken`].
struct SqliteInterrupt(rusqlite::InterruptHandle);

impl Interrupt for SqliteInterrupt {
    fn interrupt(&self) {
        self.0.interrupt();
    }
}

/// How long a statement waits for another connection's lock.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

/// VM instructions between two calls of the progress callback (some microseconds of work; the
/// callback is an atomic add and a load). Only a bound store has one.
const PROGRESS_OPS: i32 = 1_000;

/// The token a store is bound to and the registration of its interrupt.
#[derive(Debug)]
struct Bound {
    token: WorkToken,
    _interrupt: Registration,
}

/// The index for one root.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    path: PathBuf,
    /// Written into the holder file while this store holds the writer lock (`ace reindex`).
    command: String,
    /// The work this connection serves, when a host can cancel it.
    bound: Option<Bound>,
    /// Distinct statements this connection has prepared (the warm-command check).
    prepared: RefCell<BTreeSet<&'static str>>,
    /// The relink configuration of the current write session: `None`
    /// until read; reset when a transaction starts and after every vector write.
    relink: RefCell<Option<Option<vectors::RelinkConfig>>>,
    /// A bulk build has run on this connection ([`Store::begin_bulk`]).
    bulk_built: bool,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn is_not_a_database(error: &StoreError) -> bool {
    matches!(error, StoreError::Sqlite(e) if e.sqlite_error_code() == Some(ErrorCode::NotADatabase))
}

/// `SQLITE_BUSY` returned without the busy handler (two connections switching a fresh file to
/// WAL, or upgrading a shared lock, at the same moment).
fn is_busy(error: &StoreError) -> bool {
    matches!(error, StoreError::Sqlite(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy))
}

/// `"t1" OR "t2"` with embedded quotes doubled.
pub fn fts_query(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// A token `LIKE '%token%'` matches exactly where an ASCII-lower-cased text contains it: no
/// wildcard (`%`, `_`), no escape, nothing case folding could change.
fn is_plain_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'$')
}

/// `text` with ASCII letters lower-cased (SQLite's `LIKE` folds ASCII only).
fn ascii_lower_into(out: &mut String, text: &str) {
    out.clear();
    out.push_str(text);
    out.make_ascii_lowercase();
}

fn candidate_symbol_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, CandidateSymbol)> {
    let kind_text = row.get_ref(3)?.as_str()?;
    let kind = SymbolKind::parse(kind_text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            format!("unknown symbol kind {kind_text:?}").into(),
        )
    })?;
    Ok((
        row.get(0)?,
        CandidateSymbol {
            id: row.get(1)?,
            name: row.get(2)?,
            kind,
            line_start: row.get(4)?,
            doc_comment: row.get(5)?,
            signature: row.get(6)?,
            exported: row.get::<_, i64>(7)? == 1,
        },
    ))
}

fn candidate_import_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, CandidateImport)> {
    let names: Vec<String> = serde_json::from_str(row.get_ref(2)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("invalid JSON: {error}").into(),
        )
    })?;
    Ok((
        row.get(0)?,
        CandidateImport {
            source: row.get(1)?,
            names,
            line: row.get(3)?,
        },
    ))
}

impl Store {
    /// Opens (creating if needed) the index file at `path`; WAL, foreign keys, busy timeout 5000 ms,
    /// schema check (a mismatch drops and recreates every table). A file that is not a database
    /// is deleted and recreated, unless a host holds the index open (its in-use mark):
    /// [`StoreError::InUse`]. Opening an index with the current schema writes nothing.
    pub fn open(path: &Path) -> StoreResult<Store> {
        // Two processes opening a fresh index together can see an immediate `SQLITE_BUSY` (lock
        // upgrade deadlock avoidance skips the busy handler); the other one finishes quickly.
        let mut attempt = 0u32;
        loop {
            match Store::open_once(path) {
                Err(error) if is_busy(&error) && attempt < 500 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => return other,
            }
        }
    }

    fn open_once(path: &Path) -> StoreResult<Store> {
        match Store::open_inner(path) {
            Err(error) if is_not_a_database(&error) => {
                let _deleting = in_use::lock_for_delete(path).map_err(StoreError::InUse)?;
                for suffix in ["", "-wal", "-shm"] {
                    let mut name = path.as_os_str().to_os_string();
                    name.push(suffix);
                    match std::fs::remove_file(PathBuf::from(name)) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                        _ => {}
                    }
                }
                Store::open_inner(path)
            }
            other => other,
        }
    }

    fn open_inner(path: &Path) -> StoreResult<Store> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.set_prepared_statement_cache_capacity(64);
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::Other(format!(
                "could not switch {} to WAL (journal mode {mode})",
                path.display()
            )));
        }
        conn.execute_batch("PRAGMA foreign_keys = ON")?;
        let store = Store {
            conn,
            path: path.to_path_buf(),
            command: String::new(),
            bound: None,
            prepared: RefCell::new(BTreeSet::new()),
            relink: RefCell::new(None),
            bulk_built: false,
        };
        store.ensure_schema()?;
        store.ensure_generation();
        Ok(store)
    }

    /// Names the command written into the holder file while this store holds the writer lock.
    pub fn set_command(&mut self, command: impl Into<String>) {
        self.command = command.into();
    }

    /// Binds the connection to one piece of work, or unbinds it (`None`). While bound, cancelling
    /// the token interrupts the statement in progress, and a long statement ticks the token and
    /// stops once it is cancelled; either fails with [`StoreError::Cancelled`].
    pub fn bind(&mut self, token: Option<&WorkToken>) -> StoreResult<()> {
        self.bound = None;
        self.conn.progress_handler(0, None::<fn() -> bool>)?;
        let Some(token) = token else {
            return Ok(());
        };
        let ticking = token.clone();
        self.conn.progress_handler(
            PROGRESS_OPS,
            Some(move || {
                ticking.tick();
                ticking.is_cancelled()
            }),
        )?;
        let interrupt = token.register(Arc::new(SqliteInterrupt(self.conn.get_interrupt_handle())));
        self.bound = Some(Bound {
            token: token.clone(),
            _interrupt: interrupt,
        });
        Ok(())
    }

    /// The token the store is bound to.
    pub fn token(&self) -> Option<&WorkToken> {
        self.bound.as_ref().map(|bound| &bound.token)
    }

    /// The index file this store has open.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Sets the connection's page cache, memory mapping and WAL size limit for a host that keeps
    /// it open. One-shot never calls this and keeps SQLite's defaults.
    pub fn set_limits(&self, limits: &ConnectionLimits) -> StoreResult<()> {
        let signed = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        self.conn
            .pragma_update(None, "cache_size", -signed(limits.cache_kib))?;
        self.conn
            .pragma_update(None, "mmap_size", signed(limits.mmap_bytes))?;
        self.conn
            .pragma_update(None, "journal_size_limit", signed(limits.wal_limit))?;
        Ok(())
    }

    /// The connection's limits as SQLite reports them (`mmap_size` is capped by the build's
    /// maximum; a page-count `cache_size` reads as 0 KiB).
    pub fn limits(&self) -> StoreResult<ConnectionLimits> {
        let read = |pragma: &str| -> StoreResult<i64> {
            Ok(self
                .conn
                .query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))?)
        };
        let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
        Ok(ConnectionLimits {
            cache_kib: unsigned(-read("cache_size")?),
            mmap_bytes: unsigned(read("mmap_size")?),
            wal_limit: unsigned(read("journal_size_limit")?),
        })
    }

    /// The size of the index's WAL file in bytes (0 when there is none).
    pub fn wal_size(&self) -> u64 {
        let mut name = self.path.as_os_str().to_os_string();
        name.push("-wal");
        std::fs::metadata(PathBuf::from(name)).map_or(0, |metadata| metadata.len())
    }

    /// A truncating checkpoint that does not wait: with another process writing or reading an
    /// old snapshot it copies what it can and leaves the rest. `true` when the WAL was emptied.
    pub fn checkpoint_now(&self) -> StoreResult<bool> {
        self.conn.busy_timeout(Duration::ZERO)?;
        let result = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(StoreError::from);
        self.conn.busy_timeout(BUSY_TIMEOUT)?;
        match result {
            Ok(busy) => Ok(busy == 0),
            Err(error) if is_busy(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Whether the index's stored schema version is this build's (a host checks it before
    /// handing a kept connection to another command).
    pub fn schema_current(&self) -> StoreResult<bool> {
        Ok(self.stored_version()?.as_deref() == Some(SCHEMA_VERSION))
    }

    /// No transaction is open (a kept connection may be reused).
    pub fn is_idle(&self) -> bool {
        self.conn.is_autocommit()
    }

    /// A bulk build has run on this connection, finished or not. A host does not keep such a
    /// connection: the next bulk build on it loads its rows about 25% slower than on a new one
    /// (measured on Windows in step 1.9 of the query-daemon plan), and its page cache holds the
    /// pages of the build.
    pub fn ran_bulk_build(&self) -> bool {
        self.bulk_built
    }

    fn stmt(&self, sql: &'static str) -> StoreResult<CachedStatement<'_>> {
        self.prepared.borrow_mut().insert(sql);
        Ok(self.conn.prepare_cached(sql)?)
    }

    /// The stored schema version: `None` when the meta table or the row is missing. Any other
    /// failure (a busy or interrupted read, a damaged file) is an error, never a reason to drop
    /// the tables.
    fn stored_version(&self) -> StoreResult<Option<String>> {
        let read = self.stmt(sql::GET_META).and_then(|mut statement| {
            Ok(statement
                .query_row(["version"], |row| row.get::<_, String>(0))
                .optional()?)
        });
        match read {
            Ok(version) => Ok(version),
            Err(error) => {
                let meta_tables: i64 = self.conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'meta'",
                    [],
                    |row| row.get(0),
                )?;
                if meta_tables == 0 {
                    Ok(None)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn ensure_schema(&self) -> StoreResult<()> {
        if self.stored_version()?.as_deref() == Some(SCHEMA_VERSION) {
            self.ensure_parsed_column()?;
            return self.ensure_body_table();
        }
        // Another process may be creating the schema at the same moment: decide under the lock.
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> StoreResult<()> {
            // The statement cache may hold statements against tables about to be dropped.
            self.conn.flush_prepared_statement_cache();
            if self.stored_version()?.as_deref() == Some(SCHEMA_VERSION) {
                return Ok(());
            }
            self.conn.flush_prepared_statement_cache();
            self.conn.execute_batch(schema::DROP_ALL)?;
            self.conn.execute_batch(schema::TABLES)?;
            self.conn.execute_batch(schema::BODY_TABLE)?;
            self.conn.execute_batch(schema::INDEXES)?;
            self.conn.execute_batch(schema::TRIGGERS)?;
            self.create_generation()?;
            self.stmt(sql::SET_META)?
                .execute(params!["version", SCHEMA_VERSION])?;
            Ok(())
        })();
        self.invalidate_relink();
        self.finish_transaction(result)
    }

    /// `files.parsed` arrived after the first `ace-rs-3` indexes: add it (every stored file was
    /// parsed before raw-file indexing, so the default is 1) rather than dropping the vectors.
    fn ensure_parsed_column(&self) -> StoreResult<()> {
        let present: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = 'parsed'",
            [],
            |row| row.get(0),
        )?;
        if present > 0 {
            return Ok(());
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> StoreResult<()> {
            let present: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = 'parsed'",
                [],
                |row| row.get(0),
            )?;
            if present == 0 {
                self.conn.flush_prepared_statement_cache();
                self.conn.execute_batch(
                    "ALTER TABLE files ADD COLUMN parsed INTEGER NOT NULL DEFAULT 1",
                )?;
            }
            Ok(())
        })();
        self.finish_transaction(result)
    }

    /// `body_fts` arrived after the first `ace-rs-3` indexes: create it (and the triggers that
    /// keep it clean, which an older index lacks) rather than dropping the vectors. It stays empty
    /// until the symbol extractor version changes and the index is rebuilt.
    fn ensure_body_table(&self) -> StoreResult<()> {
        let present = |store: &Store| -> StoreResult<bool> {
            let count: i64 = store.conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'body_fts'",
                [],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        };
        if present(self)? {
            return Ok(());
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> StoreResult<()> {
            if !present(self)? {
                self.conn.flush_prepared_statement_cache();
                self.conn.execute_batch(schema::BODY_TABLE)?;
                self.conn.execute_batch(schema::TRIGGERS)?;
            }
            Ok(())
        })();
        self.finish_transaction(result)
    }

    /// Commits on success, rolls back on failure.
    fn finish_transaction<T>(&self, result: StoreResult<T>) -> StoreResult<T> {
        match result {
            Ok(value) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Runs `f` inside a transaction of its own when none is open (`BEGIN IMMEDIATE`, so the
    /// write lock is taken up front), or inside the caller's.
    fn write<T>(&self, f: impl FnOnce(&Store) -> StoreResult<T>) -> StoreResult<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        self.invalidate_relink();
        let result = f(self);
        self.finish_transaction(result)
    }

    /// Runs `f` inside one read transaction (one snapshot) when none is open, or inside the
    /// caller's.
    fn read<T>(&self, f: impl FnOnce(&Store) -> StoreResult<T>) -> StoreResult<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        self.conn.execute_batch("BEGIN")?;
        let result = f(self);
        self.finish_transaction(result)
    }

    /// Runs `f` in one write transaction, so many incremental writes commit together. Commits when
    /// `f` succeeds and rolls back when it fails. Nested calls join the outer transaction.
    pub fn transaction<T>(
        &mut self,
        f: impl FnOnce(&mut Store) -> StoreResult<T>,
    ) -> StoreResult<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        self.invalidate_relink();
        let result = f(self);
        self.finish_transaction(result)
    }

    /// Copies the WAL into the database file and truncates it. A reader holding an old snapshot
    /// leaves part of it in place, which is not an error.
    pub fn checkpoint(&self) -> StoreResult<()> {
        let _: (i64, i64, i64) =
            self.conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
        Ok(())
    }

    /// Takes the per-root writer lock. A busy lock is waited for in short steps with no timeout:
    /// `wait` is told at once and every 5 s (with the holder's pid and command when it wrote
    /// them) and asked at every step whether to stop ([`StoreError::Cancelled`]). Reads after
    /// this returns see the committed state (the store keeps no read transaction open between
    /// calls).
    pub fn lock_writer(&self, wait: &mut dyn LockWait) -> StoreResult<WriterLock> {
        if !self.conn.is_autocommit() {
            return Err(StoreError::Other(
                "the writer lock must be taken outside a transaction".into(),
            ));
        }
        Ok(WriterLock {
            _held: lock::acquire(&self.path, &self.command, wait)?,
        })
    }

    /// Starts one write transaction for a build that begins with no file rows. Existing file rows
    /// are removed inside it; secondary indexes and full-text triggers are dropped until
    /// [`BulkWriter::finish`]. Dropping the writer without `finish` rolls everything back.
    pub fn begin_bulk(&mut self) -> StoreResult<BulkWriter<'_>> {
        if !self.conn.is_autocommit() {
            return Err(StoreError::Other(
                "a bulk build cannot start inside a transaction".into(),
            ));
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        self.bulk_built = true;
        self.invalidate_relink();
        let relinker = match self.bulk_relinker() {
            Ok(relinker) => relinker,
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                return Err(error);
            }
        };
        let mut writer = BulkWriter {
            store: self,
            finished: false,
            interner: refs_blob::Interner::fresh(),
            relinker,
            links_paused: false,
        };
        writer.store.conn.flush_prepared_statement_cache();
        writer.store.conn.execute_batch(schema::DROP_TRIGGERS)?;
        writer.links_paused = writer.store.pause_link_triggers()?;
        writer.store.conn.execute_batch(refs_blob::DELETE_ALL)?;
        // `symbol_vectors` goes with the symbol rows; `vector_cache` and the embed meta keys stay,
        // so unchanged texts relink as the rows are inserted again.
        writer.store.conn.execute_batch(
            "INSERT INTO symbols_fts(symbols_fts) VALUES('delete-all');
             INSERT INTO body_fts(body_fts) VALUES('delete-all');
             DELETE FROM symbol_vectors;
             DELETE FROM imports;
             DELETE FROM symbols;
             DELETE FROM files;",
        )?;
        writer.store.conn.execute_batch(schema::DROP_INDEXES)?;
        Ok(writer)
    }

    fn insert_file_rows(
        &self,
        record: &FileRecord,
        symbols: &[SymbolInfo],
        imports: &[ImportInfo],
        references: &[ReferenceInfo],
        interner: &mut refs_blob::Interner,
        relinker: Option<&vectors::Relinker>,
    ) -> StoreResult<i64> {
        self.stmt(sql::INSERT_FILE)?.execute(params![
            record.file_path,
            record.relative_path,
            record.file_hash,
            record.total_tokens,
            record.last_indexed,
            record.mtime_ms,
            rows::to_i64(record.size)?,
            i64::from(record.parsed),
        ])?;
        let file_id = self.conn.last_insert_rowid();

        if !symbols.is_empty() {
            let mut insert = self.stmt(sql::INSERT_SYMBOL)?;
            for (index, symbol) in symbols.iter().enumerate() {
                let children = serde_json::to_string(&symbol.children)
                    .map_err(|e| StoreError::Other(format!("symbol children: {e}")))?;
                insert.execute(params![
                    file_id,
                    symbol.name,
                    last_qualified_segment(&symbol.name),
                    symbol.kind.as_str(),
                    symbol.line_start,
                    symbol.line_end,
                    symbol.doc_comment,
                    symbol.signature,
                    symbol.tokens,
                    symbol.signature_tokens,
                    children,
                    i64::from(symbol.exported),
                    symbol.parent,
                ])?;
                // Inside the FTS trigger the rowid changes, but it is restored afterwards.
                let symbol_id = self.conn.last_insert_rowid();
                if let Some(text) = record
                    .body
                    .as_ref()
                    .and_then(|body| body.symbols.get(index))
                    .filter(|text| !text.is_empty())
                {
                    self.stmt(sql::INSERT_BODY)?
                        .execute(params![symbol_id, text])?;
                }
                if let Some(relinker) = relinker {
                    self.relink_symbol(relinker, symbol_id, symbol, &record.relative_path)?;
                }
            }
        }
        if let Some(text) = record
            .body
            .as_ref()
            .map(|body| &body.file)
            .filter(|text| !text.is_empty())
        {
            self.stmt(sql::INSERT_BODY)?
                .execute(params![-file_id, text])?;
        }

        if !imports.is_empty() {
            let mut insert = self.stmt(sql::INSERT_IMPORT)?;
            for import in imports {
                let names = serde_json::to_string(&import.names)
                    .map_err(|e| StoreError::Other(format!("import names: {e}")))?;
                let bindings = match &import.bindings {
                    Some(bindings) => serde_json::to_string(bindings)
                        .map_err(|e| StoreError::Other(format!("import bindings: {e}")))?,
                    None => "[]".to_string(),
                };
                insert.execute(params![
                    file_id,
                    import.source,
                    names,
                    bindings,
                    import.line
                ])?;
            }
        }

        self.blob_insert_references(file_id, references, interner)?;
        Ok(file_id)
    }

    /// Deletes the file's old rows (cascade, by `file_path`) and inserts the new ones. Order of the
    /// slices is preserved. Returns the new file id.
    pub fn replace_file(
        &mut self,
        record: &FileRecord,
        symbols: &[SymbolInfo],
        imports: &[ImportInfo],
        references: &[ReferenceInfo],
    ) -> StoreResult<i64> {
        self.write(|store| {
            store
                .stmt(sql::DELETE_FILE_BY_PATH)?
                .execute([&record.file_path])?;
            let relinker = if symbols.is_empty() {
                None
            } else {
                store.incremental_relinker()?
            };
            store.insert_file_rows(
                record,
                symbols,
                imports,
                references,
                &mut refs_blob::Interner::default(),
                relinker.as_ref(),
            )
        })
    }

    /// Removes one file's rows.
    pub fn delete_file(&mut self, relative_path: &str) -> StoreResult<()> {
        self.write(|store| {
            store
                .stmt(sql::DELETE_FILE_BY_RELATIVE_PATH)?
                .execute([relative_path])?;
            Ok(())
        })
    }

    /// Updates stored mtime and size (content hash unchanged), and `lastIndexed` to now.
    pub fn touch_file(&mut self, id: i64, mtime_ms: f64, size: u64) -> StoreResult<()> {
        self.write(|store| {
            store.stmt(sql::TOUCH_FILE)?.execute(params![
                now_ms(),
                mtime_ms,
                rows::to_i64(size)?,
                id
            ])?;
            Ok(())
        })
    }

    /// Removes every file row (macro-rule key change, schema refresh).
    pub fn delete_all_files(&mut self) -> StoreResult<()> {
        self.write(|store| {
            store.stmt(sql::DELETE_ALL_FILES)?.execute([])?;
            Ok(())
        })
    }

    /// Every stored file, for change detection, in id order.
    pub fn all_files(&self) -> StoreResult<Vec<FileStamp>> {
        let mut statement = self.stmt(sql::ALL_FILE_STAMPS)?;
        let rows = statement.query_map([], |row| {
            Ok(FileStamp {
                id: row.get(0)?,
                relative_path: row.get(1)?,
                mtime_ms: row.get(2)?,
                size: rows::get_u64(row, 3)?,
                file_hash: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get_meta(&self, key: &str) -> StoreResult<Option<String>> {
        Ok(self
            .stmt(sql::GET_META)?
            .query_row([key], |row| row.get(0))
            .optional()?)
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> StoreResult<()> {
        self.stmt(sql::SET_META)?.execute([key, value])?;
        self.invalidate_relink();
        Ok(())
    }

    fn symbols_of(&self, file_id: i64) -> StoreResult<Vec<SymbolInfo>> {
        let mut statement = self.stmt(sql::SYMBOLS_BY_FILE)?;
        let rows = statement.query_map([file_id], rows::symbol_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn imports_of(&self, file_id: i64) -> StoreResult<Vec<ImportInfo>> {
        let mut statement = self.stmt(sql::IMPORTS_BY_FILE)?;
        let rows = statement.query_map([file_id], rows::import_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn file_row_by_id(&self, id: i64) -> StoreResult<Option<FileRow>> {
        Ok(self
            .stmt(sql::FILE_BY_ID)?
            .query_row([id], FileRow::from_row)
            .optional()?)
    }

    /// One file with its symbols and imports (no references), by relative path.
    pub fn file_by_path(&self, relative_path: &str) -> StoreResult<Option<FileIndex>> {
        let row = self
            .stmt(sql::FILE_BY_RELATIVE_PATH)?
            .query_row([relative_path], FileRow::from_row)
            .optional()?;
        let Some(row) = row else { return Ok(None) };
        let symbols = self.symbols_of(row.id)?;
        let imports = self.imports_of(row.id)?;
        Ok(Some(row.into_index(symbols, imports, Vec::new())))
    }

    /// `(rowid, bm25 rank)` for an FTS5 query string, best first, at most `limit` rows. Syntax
    /// errors are returned, not swallowed.
    pub fn fts_symbol_matches(
        &self,
        fts_query: &str,
        limit: usize,
    ) -> StoreResult<Vec<(i64, f64)>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self.stmt(sql::FTS_MATCH)?;
        let rows = statement.query_map(params![fts_query, limit], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `(rowid, file id)` of the body rows matching an FTS5 query, best first, at most `limit`. A
    /// positive rowid is a symbol id, a negative one is minus the id of the file whose unowned
    /// lines it holds. Rows of symbols that no longer exist are skipped.
    pub fn body_matches(&self, fts_query: &str, limit: usize) -> StoreResult<Vec<(i64, i64)>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self.stmt(sql::BODY_MATCH)?;
        let rows = statement.query_map(params![fts_query, limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            if let (rowid, Some(file_id)) = row? {
                out.push((rowid, file_id));
            }
        }
        Ok(out)
    }

    /// One symbol row's file id and searchable text, for `ace query`'s FTS seeds
    /// (`SELECT fileId, name, signature, docComment FROM symbols WHERE id = ?1`).
    pub fn query_symbol_seed(&self, symbol_id: i64) -> StoreResult<Option<SymbolSeed>> {
        Ok(self
            .stmt(sql::SYMBOL_SEED_BY_ID)?
            .query_row([symbol_id], |row| {
                Ok(SymbolSeed {
                    file_id: row.get(0)?,
                    name: row.get(1)?,
                    signature: row.get(2)?,
                    doc_comment: row.get(3)?,
                })
            })
            .optional()?)
    }

    /// File ids whose relative path is `LIKE pattern COLLATE NOCASE` (no `ESCAPE`), in id order.
    pub fn file_ids_by_path_like(&self, pattern: &str) -> StoreResult<Vec<i64>> {
        let mut statement = self.stmt(sql::FILE_IDS_BY_RELATIVE_PATH_LIKE)?;
        let rows = statement.query_map([pattern], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Distinct file ids with an import whose `source` or stored `names` JSON text is `LIKE pattern
    /// COLLATE NOCASE` (no `ESCAPE`), in id order.
    pub fn file_ids_by_import_like(&self, pattern: &str) -> StoreResult<Vec<i64>> {
        let mut statement = self.stmt(sql::FILE_IDS_BY_IMPORT_LIKE)?;
        let rows = statement.query_map([pattern], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Distinct file ids with a symbol whose name is `LIKE pattern ESCAPE '\' COLLATE NOCASE`, in
    /// id order: the statement [`Store::search_candidates`] runs with `%escaped query%` (query
    /// seeds).
    pub fn file_ids_by_symbol_name_like(&self, pattern: &str) -> StoreResult<Vec<i64>> {
        let mut statement = self.stmt(sql::FILE_IDS_BY_SYMBOL_NAME_LIKE)?;
        let rows = statement.query_map([pattern], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// File ids with a symbol whose name is `LIKE` any of `patterns` (`COLLATE NOCASE`, `\\` as the
    /// escape), in id order: one pass over the symbols for all of them.
    pub fn file_ids_by_symbol_name_like_any(&self, patterns: &[String]) -> StoreResult<Vec<i64>> {
        if patterns.is_empty() {
            return Ok(Vec::new());
        }
        let clause = (1..=patterns.len())
            .map(|n| format!("name LIKE ?{n} ESCAPE '\\' COLLATE NOCASE"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT DISTINCT fileId FROM symbols WHERE {clause} ORDER BY fileId"
        ))?;
        let rows = statement.query_map(rusqlite::params_from_iter(patterns), |row| {
            row.get::<_, i64>(0)
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// One file by row id with its symbols and imports in row-id order, no references.
    pub fn file_by_id(&self, id: i64) -> StoreResult<Option<FileIndex>> {
        let Some(row) = self.file_row_by_id(id)? else {
            return Ok(None);
        };
        let symbols = self.symbols_of(row.id)?;
        let imports = self.imports_of(row.id)?;
        Ok(Some(row.into_index(symbols, imports, Vec::new())))
    }

    /// For each of `tokens`, the distinct file ids (ascending) whose relative path contains it,
    /// ASCII case-insensitively: [`Store::file_ids_by_path_like`] with `%token%`, in one pass over
    /// the files. A token holding anything but `[a-z0-9$]` (a `LIKE` wildcard, upper case,
    /// non-ASCII) goes through the `LIKE` statement instead, so the result is always the `LIKE`
    /// statement's.
    pub fn file_ids_by_path_tokens(&self, tokens: &[String]) -> StoreResult<Vec<Vec<i64>>> {
        let mut found: Vec<Vec<i64>> = vec![Vec::new(); tokens.len()];
        let plain: Vec<bool> = tokens.iter().map(|t| is_plain_token(t)).collect();
        if plain.iter().any(|p| *p) {
            let mut statement = self.stmt(sql::ALL_FILE_PATHS)?;
            let mut rows = statement.query([])?;
            let mut lower = String::new();
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                ascii_lower_into(
                    &mut lower,
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                );
                for (index, token) in tokens.iter().enumerate() {
                    if plain[index] && lower.contains(token.as_str()) {
                        found[index].push(id);
                    }
                }
            }
        }
        for (index, token) in tokens.iter().enumerate() {
            if !plain[index] {
                found[index] = self.file_ids_by_path_like(&format!("%{token}%"))?;
            }
        }
        Ok(found)
    }

    /// For each of `tokens`, the distinct file ids (ascending) with an import whose `source` or
    /// stored `names` JSON text contains it, ASCII case-insensitively:
    /// [`Store::file_ids_by_import_like`] with `%token%`, in one pass over the imports. Tokens
    /// outside `[a-z0-9$]` use the `LIKE` statement.
    pub fn file_ids_by_import_tokens(&self, tokens: &[String]) -> StoreResult<Vec<Vec<i64>>> {
        let mut found: Vec<Vec<i64>> = vec![Vec::new(); tokens.len()];
        let plain: Vec<bool> = tokens.iter().map(|t| is_plain_token(t)).collect();
        if plain.iter().any(|p| *p) {
            let mut statement = self.stmt(sql::ALL_IMPORT_TEXTS)?;
            let mut rows = statement.query([])?;
            let (mut source, mut names) = (String::new(), String::new());
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                ascii_lower_into(
                    &mut source,
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                );
                ascii_lower_into(
                    &mut names,
                    row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?,
                );
                for (index, token) in tokens.iter().enumerate() {
                    if plain[index]
                        && found[index].last() != Some(&id)
                        && (source.contains(token.as_str()) || names.contains(token.as_str()))
                    {
                        found[index].push(id);
                    }
                }
            }
        }
        for (index, token) in tokens.iter().enumerate() {
            if !plain[index] {
                found[index] = self.file_ids_by_import_like(&format!("%{token}%"))?;
            }
        }
        Ok(found)
    }

    /// The files with these ids, in the given order (missing ids skipped), each with its
    /// symbols and imports in row-id order, as [`Store::file_by_id`] reads them. Loaded in a few
    /// statements whatever the number of files.
    pub fn candidate_files(&self, ids: &[i64]) -> StoreResult<Vec<CandidateFile>> {
        let mut paths: HashMap<i64, String> = HashMap::with_capacity(ids.len());
        let mut symbols: HashMap<i64, Vec<CandidateSymbol>> = HashMap::new();
        let mut imports: HashMap<i64, Vec<CandidateImport>> = HashMap::new();
        for chunk in ids.chunks(500) {
            let list = chunk
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            {
                let mut statement = self.conn.prepare(&format!(
                    "SELECT id, relativePath FROM files WHERE id IN ({list})"
                ))?;
                let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                for row in rows {
                    let (id, path) = row?;
                    paths.insert(id, path);
                }
            }
            {
                let mut statement = self.conn.prepare(&format!(
                    "{} WHERE s.fileId IN ({list}) ORDER BY s.fileId, s.id",
                    sql::CANDIDATE_SYMBOLS
                ))?;
                let rows = statement.query_map([], candidate_symbol_from_row)?;
                for row in rows {
                    let (file_id, symbol) = row?;
                    symbols.entry(file_id).or_default().push(symbol);
                }
            }
            {
                let mut statement = self.conn.prepare(&format!(
                    "{} WHERE i.fileId IN ({list}) ORDER BY i.fileId, i.id",
                    sql::CANDIDATE_IMPORTS
                ))?;
                let rows = statement.query_map([], candidate_import_from_row)?;
                for row in rows {
                    let (file_id, import) = row?;
                    imports.entry(file_id).or_default().push(import);
                }
            }
        }
        Ok(ids
            .iter()
            .filter_map(|id| {
                paths.remove(id).map(|relative_path| CandidateFile {
                    id: *id,
                    relative_path,
                    symbols: symbols.remove(id).unwrap_or_default(),
                    imports: imports.remove(id).unwrap_or_default(),
                })
            })
            .collect())
    }

    /// Every file as [`Store::all_files_without_references`] reads it (files in id order,
    /// symbols by `lineStart` then row id, imports by `line` then row id), in candidate form.
    pub fn all_candidate_files(&self) -> StoreResult<Vec<CandidateFile>> {
        let files: Vec<(i64, String)> = {
            let mut statement = self.stmt(sql::ALL_FILE_PATHS)?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut symbols: HashMap<i64, Vec<CandidateSymbol>> = HashMap::new();
        {
            let mut statement = self.stmt(sql::ALL_CANDIDATE_SYMBOLS)?;
            let rows = statement.query_map([], candidate_symbol_from_row)?;
            for row in rows {
                let (file_id, symbol) = row?;
                symbols.entry(file_id).or_default().push(symbol);
            }
        }
        let mut imports: HashMap<i64, Vec<CandidateImport>> = HashMap::new();
        {
            let mut statement = self.stmt(sql::ALL_CANDIDATE_IMPORTS)?;
            let rows = statement.query_map([], candidate_import_from_row)?;
            for row in rows {
                let (file_id, import) = row?;
                imports.entry(file_id).or_default().push(import);
            }
        }
        // Rows were read in row-id order; a stable sort gives `ORDER BY fileId, lineStart, id`
        // without making SQLite sort every row.
        Ok(files
            .into_iter()
            .map(|(id, relative_path)| {
                let mut symbols = symbols.remove(&id).unwrap_or_default();
                symbols.sort_by_key(|symbol| symbol.line_start);
                let mut imports = imports.remove(&id).unwrap_or_default();
                imports.sort_by_key(|import| import.line);
                CandidateFile {
                    id,
                    relative_path,
                    symbols,
                    imports,
                }
            })
            .collect())
    }

    /// `model` and `dim` from meta (`dim` parsed with `js_number`, `None`
    /// unless finite and a `u32`); `total` is the symbol count; `embedded` the linked symbols, 0
    /// when either is absent.
    pub fn embedding_status(&self) -> StoreResult<EmbeddingStatus> {
        let total = self
            .stmt(sql::SYMBOL_COUNT)?
            .query_row([], |row| rows::get_u64(row, 0))?;
        let (model, dim) = self.current_embed_model()?;
        let dim = dim
            .filter(|dim| dim.fract() == 0.0 && *dim >= 0.0 && *dim <= f64::from(u32::MAX))
            .map(|dim| dim as u32);
        let embedded = if model.is_some() && dim.is_some() {
            self.stmt(sql::EMBEDDED_COUNT)?
                .query_row([], |row| rows::get_u64(row, 0))?
        } else {
            0
        };
        let dtype = match model {
            Some(_) => Some(self.current_embed_dtype()?),
            None => None,
        };
        Ok(EmbeddingStatus {
            model,
            dtype,
            dim,
            embedded,
            total,
        })
    }

    /// Every file with symbols and imports: files in id order,
    /// symbols by `lineStart` then row id, imports by `line` then row id.
    pub fn all_files_without_references(&self) -> StoreResult<Vec<FileIndex>> {
        let files: Vec<FileRow> = {
            let mut statement = self.stmt(sql::ALL_FILES_BY_ID)?;
            let rows = statement.query_map([], FileRow::from_row)?;
            rows.collect::<Result<_, _>>()?
        };
        let mut symbols: HashMap<i64, Vec<SymbolInfo>> = HashMap::new();
        {
            let mut statement = self.stmt(sql::ALL_SYMBOLS_GROUPED)?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(SYMBOL_WIDTH)?,
                    rows::symbol_from_row(row)?,
                ))
            })?;
            for row in rows {
                let (file_id, symbol) = row?;
                symbols.entry(file_id).or_default().push(symbol);
            }
        }
        let mut imports: HashMap<i64, Vec<ImportInfo>> = HashMap::new();
        {
            let mut statement = self.stmt(sql::ALL_IMPORTS_GROUPED)?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, i64>(4)?, rows::import_from_row(row)?))
            })?;
            for row in rows {
                let (file_id, import) = row?;
                imports.entry(file_id).or_default().push(import);
            }
        }
        Ok(files
            .into_iter()
            .map(|row| {
                let id = row.id;
                row.into_index(
                    symbols.remove(&id).unwrap_or_default(),
                    imports.remove(&id).unwrap_or_default(),
                    Vec::new(),
                )
            })
            .collect())
    }

    /// Files that may contain a symbol matching `query`:
    /// files of the best 500 FTS rows for `"t1" OR "t2"` over `tokens` (FTS errors are ignored),
    /// then files with a symbol name `LIKE %lower(query)%` (escaped, ASCII case folding), then
    /// files whose path contains a token; every file when none matched. `tokens` is
    /// `tokenize_text(query)`. Symbols loaded without `children`; imports and references empty
    /// (ranking reads none of them).
    pub fn search_candidates(&self, query: &str, tokens: &[String]) -> StoreResult<Vec<FileIndex>> {
        let lower = normalize_text(query);
        let mut ids: Vec<i64> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        let mut add = |id: i64, ids: &mut Vec<i64>| {
            if seen.insert(id) {
                ids.push(id);
            }
        };

        let query_text = fts_query(tokens);
        if !query_text.is_empty()
            && let Ok(matches) = self.fts_symbol_matches(&query_text, 500)
        {
            let mut lookup = self.stmt(sql::FILE_ID_BY_SYMBOL_ID)?;
            for (rowid, _) in matches {
                if let Some(file_id) = lookup
                    .query_row([rowid], |row| row.get::<_, i64>(0))
                    .optional()?
                {
                    add(file_id, &mut ids);
                }
            }
        }

        {
            let pattern = format!("%{}%", escape_like_pattern(&lower));
            let mut statement = self.stmt(sql::FILE_IDS_BY_SYMBOL_NAME_LIKE)?;
            let rows = statement.query_map([pattern], |row| row.get::<_, i64>(0))?;
            for row in rows {
                add(row?, &mut ids);
            }
        }

        if !tokens.is_empty() {
            let mut statement = self.stmt(sql::FILE_IDS_BY_RELATIVE_PATH_LIKE)?;
            for token in tokens {
                let rows =
                    statement.query_map([format!("%{token}%")], |row| row.get::<_, i64>(0))?;
                for row in rows {
                    add(row?, &mut ids);
                }
            }
        }

        // Ranking reads neither imports nor `children`: the lean loaders leave both empty.
        if ids.is_empty() {
            return self.lean_all_files();
        }
        self.lean_files_by_ids(&ids)
    }

    /// Relative paths for `locate`'s prefilter: paths `LIKE
    /// %normalize_path(query)%` with **no** `ESCAPE` (so `_` and `%` are wildcards), then paths
    /// `LIKE %token% COLLATE NOCASE` for each of `tokens`, without duplicates.
    /// When scoring these finds nothing and `--exact` is off, every file is scored: the caller
    /// does that with [`Store::all_files`].
    pub fn locate_candidates(&self, query: &str, tokens: &[String]) -> StoreResult<Vec<String>> {
        let mut seen: HashSet<i64> = HashSet::new();
        let mut paths = Vec::new();
        {
            let pattern = format!("%{}%", normalize_path(query));
            let mut statement = self.stmt(sql::LOCATE_PATH_LIKE)?;
            let rows = statement.query_map([pattern], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, path) = row?;
                if seen.insert(id) {
                    paths.push(path);
                }
            }
        }
        if !tokens.is_empty() {
            let mut statement = self.stmt(sql::LOCATE_TOKEN_LIKE)?;
            for token in tokens {
                let rows = statement.query_map([format!("%{token}%")], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (id, path) = row?;
                    if seen.insert(id) {
                        paths.push(path);
                    }
                }
            }
        }
        Ok(paths)
    }

    /// Symbols and references that may match `query` for `refs`,
    /// with `q = normalize_text(query)`:
    /// - symbols: `name = q COLLATE NOCASE OR baseName = q COLLATE NOCASE` (exact), else
    ///   `name LIKE %escape(q)% ESCAPE '\' COLLATE NOCASE`; in row-id order;
    /// - references matched by name (same two forms, on the `ref_names` dictionary), then those
    ///   matched only by `source` (`= q COLLATE NOCASE` or `LIKE`, on `ref_sources`), merged by
    ///   identity, each part in identity order (file id, then extraction order).
    ///
    /// The name filter and sorting are the caller's.
    pub fn reference_candidates(
        &self,
        query: &str,
        exact: bool,
    ) -> StoreResult<ReferenceCandidates> {
        let lower = normalize_text(query);
        let parameter = if exact {
            lower
        } else {
            format!("%{}%", escape_like_pattern(&lower))
        };

        let symbols: Vec<SymbolHit> = {
            let sql = if exact {
                sql::SYMBOLS_EXACT_NAME
            } else {
                sql::SYMBOLS_FUZZY_NAME
            };
            let mut statement = self.stmt(sql)?;
            let rows = statement.query_map([&parameter], |row| {
                Ok(SymbolHit {
                    symbol: rows::symbol_from_row(row)?,
                    relative_path: row.get(SYMBOL_WIDTH)?,
                })
            })?;
            rows.collect::<Result<_, _>>()?
        };

        self.blob_reference_candidates(&parameter, exact, symbols)
    }

    /// Files under the directory `prefix` (a root-relative path without a trailing `/`; `""` for
    /// the root), at any depth, sorted by code point, with the symbol fields `ls` prints (kind,
    /// name, exported; imports and references empty). The SQL prefilter is
    /// `relativePath LIKE 'prefix/%'` with no `ESCAPE`; a containment check then keeps exact
    /// prefixes only, and drops files outside the root when listing the root.
    pub fn list_directory(&self, prefix: &str) -> StoreResult<Vec<FileIndex>> {
        let (pattern, required) = if prefix.is_empty() {
            ("%".to_string(), String::new())
        } else {
            (format!("{prefix}/%"), format!("{prefix}/"))
        };
        let rows: Vec<FileRow> = {
            let mut statement = self.stmt(sql::FILES_LIKE_RELATIVE_PATH)?;
            let rows = statement.query_map([pattern], FileRow::from_row)?;
            rows.collect::<Result<_, _>>()?
        };
        let rows: Vec<FileRow> = rows
            .into_iter()
            .filter(|row| {
                let path = row.relative_path.as_str();
                if required.is_empty() {
                    !path.is_empty() && path != ".." && !path.starts_with("../")
                } else {
                    path.len() > required.len() && path.starts_with(&required)
                }
            })
            .collect();
        let mut symbols = self.ls_symbols(&rows)?;
        let mut files = Vec::with_capacity(rows.len());
        for row in rows {
            let list = symbols.remove(&row.id).unwrap_or_default();
            files.push(row.into_index(list, Vec::new(), Vec::new()));
        }
        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(files)
    }

    pub fn stats(&self) -> StoreResult<StoreStats> {
        let (files, symbols, total_tokens, signature_tokens, raw_files, raw_file_tokens) =
            self.stmt(sql::STATS_TOTALS)?.query_row([], |row| {
                Ok((
                    rows::get_u64(row, 0)?,
                    rows::get_u64(row, 1)?,
                    rows::get_u64(row, 2)?,
                    rows::get_u64(row, 3)?,
                    rows::get_u64(row, 4)?,
                    rows::get_u64(row, 5)?,
                ))
            })?;
        let relative_paths = {
            let mut statement = self.stmt(sql::ALL_RELATIVE_PATHS)?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<_, _>>()?
        };
        Ok(StoreStats {
            files,
            symbols,
            total_tokens,
            signature_tokens,
            raw_files,
            raw_file_tokens,
            relative_paths,
        })
    }

    /// Calls `visit` for every file in code-point path order with symbols, imports and references
    /// in insertion order (the `debug dump-index` source).
    pub fn for_each_file(&self, visit: &mut dyn FnMut(FileIndex)) -> StoreResult<()> {
        let rows: Vec<FileRow> = {
            let mut statement = self.stmt(sql::ALL_FILES_BY_PATH)?;
            let rows = statement.query_map([], FileRow::from_row)?;
            rows.collect::<Result<_, _>>()?
        };
        let mut symbol_statement = self.stmt(sql::SYMBOLS_BY_FILE)?;
        let mut import_statement = self.stmt(sql::IMPORTS_BY_FILE)?;
        let mut read_references = self.blob_reference_reader()?;
        for row in rows {
            let symbols = symbol_statement
                .query_map([row.id], rows::symbol_from_row)?
                .collect::<Result<_, _>>()?;
            let imports = import_statement
                .query_map([row.id], rows::import_from_row)?
                .collect::<Result<_, _>>()?;
            let references = read_references(row.id)?;
            visit(row.into_index(symbols, imports, references));
        }
        Ok(())
    }

    #[cfg(test)]
    fn prepared_statements(&self) -> BTreeSet<&'static str> {
        self.prepared.borrow().clone()
    }
}

/// Held while this process is the writer for a root; released on drop.
#[derive(Debug)]
pub struct WriterLock {
    _held: lock::Held,
}

/// One write transaction for a cold build. Dropped without [`BulkWriter::finish`], it rolls back.
#[derive(Debug)]
pub struct BulkWriter<'a> {
    store: &'a mut Store,
    finished: bool,
    /// Reference names and sources interned so far.
    interner: refs_blob::Interner,
    /// Relinks inserted symbols to cached vectors; `None` when the root has no embed model.
    relinker: Option<vectors::Relinker>,
    /// The vector-link triggers are dropped until `finish`, which moves the counter once
    /// ([`Store::pause_link_triggers`]).
    links_paused: bool,
}

impl BulkWriter<'_> {
    /// Adds one file. Call in path order: symbol row ids, and so FTS rank ties, follow it.
    /// Returns the new file id.
    pub fn add_file(
        &mut self,
        record: &FileRecord,
        symbols: &[SymbolInfo],
        imports: &[ImportInfo],
        references: &[ReferenceInfo],
    ) -> StoreResult<i64> {
        self.store.insert_file_rows(
            record,
            symbols,
            imports,
            references,
            &mut self.interner,
            self.relinker.as_ref(),
        )
    }

    /// Writes one meta row inside the build's transaction, so it commits with the rows.
    pub fn set_meta(&mut self, key: &str, value: &str) -> StoreResult<()> {
        self.store.stmt(sql::SET_META)?.execute([key, value])?;
        Ok(())
    }

    /// Creates the secondary and full-text indexes, commits, truncates the WAL.
    pub fn finish(self) -> StoreResult<()> {
        self.finish_with(&mut || {})
    }

    /// [`BulkWriter::finish`], calling `step` before each of its stages (index creation, the
    /// full-text rebuild, the triggers, the commit), so a caller can show it is alive.
    pub fn finish_with(mut self, step: &mut dyn FnMut()) -> StoreResult<()> {
        let conn = &self.store.conn;
        step();
        conn.execute_batch(schema::INDEXES)?;
        step();
        conn.execute_batch("INSERT INTO symbols_fts(symbols_fts) VALUES('rebuild')")?;
        step();
        conn.execute_batch(schema::TRIGGERS)?;
        if self.links_paused {
            self.store.resume_link_triggers()?;
        }
        step();
        conn.execute_batch("COMMIT")?;
        self.finished = true;
        // Readers may still hold the old snapshot; a partial checkpoint is not an error.
        let _: (i64, i64, i64) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        Ok(())
    }
}

impl Drop for BulkWriter<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.store.conn.execute_batch("ROLLBACK");
            self.store.conn.flush_prepared_statement_cache();
        }
    }
}

#[cfg(test)]
mod tests;
