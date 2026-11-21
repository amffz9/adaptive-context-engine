//! Schema DDL. The vector tables of `ace-rs-3` use an xxh3-128 text hash, vectors referenced by
//! id, no sign bits, and a cache keyed by `(model, dim, textHash)`. Tables, secondary indexes and
//! FTS triggers are kept apart so a bulk build can load rows with no secondary index or trigger
//! live and create them at the end.

/// Stored under meta key `version`. A different value drops and recreates every table.
pub const SCHEMA_VERSION: &str = "ace-rs-3";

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
  size         INTEGER NOT NULL DEFAULT 0,
  parsed       INTEGER NOT NULL DEFAULT 1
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

-- References (`refs_blob.rs`): one blob per file in extraction order, names and sources once.
CREATE TABLE IF NOT EXISTS ref_names (
  id       INTEGER PRIMARY KEY,
  name     TEXT NOT NULL UNIQUE,
  baseName TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ref_sources (
  id     INTEGER PRIMARY KEY,
  source TEXT NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS file_refs (
  fileId INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
  n      INTEGER NOT NULL,
  data   BLOB NOT NULL
);

-- Vectors: one row per (model, width, embed text); `symbol_vectors` links symbols of the current
-- model to them. `vector_cache` survives bulk rebuilds so unchanged texts relink on insert.
CREATE TABLE IF NOT EXISTS vector_cache (
  id       INTEGER PRIMARY KEY,
  model    TEXT    NOT NULL,
  dim      INTEGER NOT NULL,
  textHash BLOB    NOT NULL,
  vec      BLOB    NOT NULL,
  UNIQUE (model, dim, textHash)
);

CREATE TABLE IF NOT EXISTS symbol_vectors (
  symbolId INTEGER PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
  vectorId INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(
  name, signature, docComment,
  content=symbols, content_rowid=id
);
";

/// The words of each symbol's own lines (rowid = symbol id) and of the lines no symbol owns
/// (rowid = -file id). Contentless: only the words are searchable, nothing is stored.
/// Created apart from `TABLES` so indexes made before it existed gain it without a rebuild.
pub(crate) const BODY_TABLE: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS body_fts USING fts5(
  body,
  content='', contentless_delete=1
);
";

pub(crate) const INDEXES: &str = "
CREATE INDEX IF NOT EXISTS idx_files_relPath ON files(relativePath);
CREATE INDEX IF NOT EXISTS idx_sym_fileId ON symbols(fileId);
CREATE INDEX IF NOT EXISTS idx_sym_name ON symbols(name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_sym_baseName ON symbols(baseName COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_imp_fileId ON imports(fileId);
CREATE INDEX IF NOT EXISTS idx_rn_name ON ref_names(name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_rn_baseName ON ref_names(baseName COLLATE NOCASE);
";

pub(crate) const DROP_INDEXES: &str = "
DROP INDEX IF EXISTS idx_files_relPath;
DROP INDEX IF EXISTS idx_sym_fileId;
DROP INDEX IF EXISTS idx_sym_name;
DROP INDEX IF EXISTS idx_sym_baseName;
DROP INDEX IF EXISTS idx_imp_fileId;
DROP INDEX IF EXISTS idx_rn_name;
DROP INDEX IF EXISTS idx_rn_baseName;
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
CREATE TRIGGER IF NOT EXISTS body_sym_ad AFTER DELETE ON symbols BEGIN
  DELETE FROM body_fts WHERE rowid = old.id;
END;
CREATE TRIGGER IF NOT EXISTS body_file_ad AFTER DELETE ON files BEGIN
  DELETE FROM body_fts WHERE rowid = -old.id;
END;
";

pub(crate) const DROP_TRIGGERS: &str = "
DROP TRIGGER IF EXISTS sym_ai;
DROP TRIGGER IF EXISTS sym_ad;
DROP TRIGGER IF EXISTS sym_au;
DROP TRIGGER IF EXISTS body_sym_ad;
DROP TRIGGER IF EXISTS body_file_ad;
";

/// Everything a schema mismatch removes (children before parents), including
/// the per-reference `refs` table of schema `ace-rs-1`.
pub(crate) const DROP_ALL: &str = "
DROP TRIGGER IF EXISTS sym_ai;
DROP TRIGGER IF EXISTS sym_ad;
DROP TRIGGER IF EXISTS sym_au;
DROP TRIGGER IF EXISTS body_sym_ad;
DROP TRIGGER IF EXISTS body_file_ad;
DROP TRIGGER IF EXISTS vgen_links_ai;
DROP TRIGGER IF EXISTS vgen_links_au;
DROP TRIGGER IF EXISTS vgen_links_ad;
DROP TRIGGER IF EXISTS vgen_content_au;
DROP TRIGGER IF EXISTS vgen_content_ad;
DROP TABLE IF EXISTS body_fts;
DROP TABLE IF EXISTS symbols_fts;
DROP TABLE IF EXISTS symbol_vectors;
DROP TABLE IF EXISTS vector_cache;
DROP TABLE IF EXISTS file_refs;
DROP TABLE IF EXISTS ref_sources;
DROP TABLE IF EXISTS ref_names;
DROP TABLE IF EXISTS refs;
DROP TABLE IF EXISTS imports;
DROP TABLE IF EXISTS symbols;
DROP TABLE IF EXISTS files;
DROP TABLE IF EXISTS meta;
";
