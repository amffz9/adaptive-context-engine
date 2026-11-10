//! Schema DDL. The logical layout is the oracle's (`src/index-store.ts:51-155`) without the
//! vector tables (milestone 3). Tables, secondary indexes and FTS triggers are kept apart so a
//! bulk build can load rows with no secondary index or trigger live and create them at the end.

/// Stored under meta key `version`. A different value drops and recreates every table.
pub const SCHEMA_VERSION: &str = "ace-rs-1";

pub(crate) const TABLES: &str = "
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS files (
  id           INTEGER PRIMARY KEY,
  filePath     TEXT NOT NULL UNIQUE,
  relativePath TEXT NOT NULL,
  fileHash     TEXT NOT NULL,
  totalTokens  INTEGER NOT NULL,
  lastIndexed  INTEGER NOT NULL,
  mtimeMs      REAL NOT NULL DEFAULT 0,
  size         INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS symbols (
  id              INTEGER PRIMARY KEY,
  fileId          INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  baseName        TEXT NOT NULL,
  kind            TEXT NOT NULL,
  lineStart       INTEGER NOT NULL,
  lineEnd         INTEGER NOT NULL,
  docComment      TEXT,
  signature       TEXT NOT NULL,
  tokens          INTEGER NOT NULL,
  signatureTokens INTEGER NOT NULL,
  children        TEXT NOT NULL DEFAULT '[]',
  exported        INTEGER NOT NULL DEFAULT 0,
  parent          TEXT
);

CREATE TABLE IF NOT EXISTS imports (
  id       INTEGER PRIMARY KEY,
  fileId   INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  source   TEXT NOT NULL,
  names    TEXT NOT NULL DEFAULT '[]',
  bindings TEXT NOT NULL DEFAULT '[]',
  line     INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS refs (
  id            INTEGER PRIMARY KEY,
  fileId        INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  kind          TEXT NOT NULL,
  name          TEXT NOT NULL,
  baseName      TEXT NOT NULL,
  line          INTEGER NOT NULL,
  col           INTEGER NOT NULL,
  source        TEXT,
  contextSymbol TEXT
);

CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(
  name, signature, docComment,
  content=symbols, content_rowid=id
);
";

pub(crate) const INDEXES: &str = "
CREATE INDEX IF NOT EXISTS idx_files_relPath ON files(relativePath);
CREATE INDEX IF NOT EXISTS idx_sym_fileId ON symbols(fileId);
CREATE INDEX IF NOT EXISTS idx_sym_name ON symbols(name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_sym_baseName ON symbols(baseName COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_imp_fileId ON imports(fileId);
CREATE INDEX IF NOT EXISTS idx_ref_fileId ON refs(fileId);
CREATE INDEX IF NOT EXISTS idx_ref_name ON refs(name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_ref_baseName ON refs(baseName COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_ref_source ON refs(source COLLATE NOCASE);
";

pub(crate) const DROP_INDEXES: &str = "
DROP INDEX IF EXISTS idx_files_relPath;
DROP INDEX IF EXISTS idx_sym_fileId;
DROP INDEX IF EXISTS idx_sym_name;
DROP INDEX IF EXISTS idx_sym_baseName;
DROP INDEX IF EXISTS idx_imp_fileId;
DROP INDEX IF EXISTS idx_ref_fileId;
DROP INDEX IF EXISTS idx_ref_name;
DROP INDEX IF EXISTS idx_ref_baseName;
DROP INDEX IF EXISTS idx_ref_source;
";

pub(crate) const TRIGGERS: &str = "
CREATE TRIGGER IF NOT EXISTS sym_ai AFTER INSERT ON symbols BEGIN
  INSERT INTO symbols_fts(rowid, name, signature, docComment)
  VALUES (new.id, new.name, new.signature, new.docComment);
END;
CREATE TRIGGER IF NOT EXISTS sym_ad AFTER DELETE ON symbols BEGIN
  INSERT INTO symbols_fts(symbols_fts, rowid, name, signature, docComment)
  VALUES ('delete', old.id, old.name, old.signature, old.docComment);
END;
CREATE TRIGGER IF NOT EXISTS sym_au AFTER UPDATE ON symbols BEGIN
  INSERT INTO symbols_fts(symbols_fts, rowid, name, signature, docComment)
  VALUES ('delete', old.id, old.name, old.signature, old.docComment);
  INSERT INTO symbols_fts(rowid, name, signature, docComment)
  VALUES (new.id, new.name, new.signature, new.docComment);
END;
";

pub(crate) const DROP_TRIGGERS: &str = "
DROP TRIGGER IF EXISTS sym_ai;
DROP TRIGGER IF EXISTS sym_ad;
DROP TRIGGER IF EXISTS sym_au;
";

/// Everything a schema mismatch removes (children before parents, as the oracle does).
pub(crate) const DROP_ALL: &str = "
DROP TRIGGER IF EXISTS sym_ai;
DROP TRIGGER IF EXISTS sym_ad;
DROP TRIGGER IF EXISTS sym_au;
DROP TABLE IF EXISTS symbols_fts;
DROP TABLE IF EXISTS symbol_vectors;
DROP TABLE IF EXISTS vector_cache;
DROP TABLE IF EXISTS refs;
DROP TABLE IF EXISTS imports;
DROP TABLE IF EXISTS symbols;
DROP TABLE IF EXISTS files;
DROP TABLE IF EXISTS meta;
";
