//! Every statement the store prepares, so each is prepared lazily and at most once per connection.
//! Explicit `ORDER BY id` replaces the oracle's reliance on index scan order: within one file,
//! row-id order is extraction order.

macro_rules! symbol_columns {
    () => {
        "s.id, s.name, s.kind, s.lineStart, s.lineEnd, s.docComment, s.signature, s.tokens, s.signatureTokens, s.children, s.exported, s.parent"
    };
}
macro_rules! import_columns {
    () => {
        "i.source, i.names, i.bindings, i.line"
    };
}
macro_rules! file_columns {
    () => {
        "f.id, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed, f.parsed"
    };
}

// ── meta ──
pub(crate) const GET_META: &str = "SELECT value FROM meta WHERE key = ?1";
pub(crate) const SET_META: &str = "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)";

// ── writes ──
pub(crate) const INSERT_FILE: &str = "INSERT INTO files (filePath, relativePath, fileHash, totalTokens, lastIndexed, mtimeMs, size, parsed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";
pub(crate) const INSERT_SYMBOL: &str = "INSERT INTO symbols (fileId, name, baseName, kind, lineStart, lineEnd, docComment, signature, tokens, signatureTokens, children, exported, parent) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";
pub(crate) const INSERT_IMPORT: &str =
    "INSERT INTO imports (fileId, source, names, bindings, line) VALUES (?1, ?2, ?3, ?4, ?5)";
pub(crate) const INSERT_BODY: &str = "INSERT INTO body_fts (rowid, body) VALUES (?1, ?2)";
pub(crate) const BODY_MATCH: &str = "SELECT b.rowid, CASE WHEN b.rowid < 0 THEN -b.rowid ELSE s.fileId END \
     FROM (SELECT rowid, rank FROM body_fts WHERE body_fts MATCH ?1 ORDER BY rank LIMIT ?2) b \
     LEFT JOIN symbols s ON s.id = b.rowid ORDER BY b.rank";
pub(crate) const DELETE_FILE_BY_PATH: &str = "DELETE FROM files WHERE filePath = ?1";
pub(crate) const DELETE_FILE_BY_RELATIVE_PATH: &str = "DELETE FROM files WHERE relativePath = ?1";
pub(crate) const TOUCH_FILE: &str =
    "UPDATE files SET lastIndexed = ?1, mtimeMs = ?2, size = ?3 WHERE id = ?4";
pub(crate) const DELETE_ALL_FILES: &str = "DELETE FROM files";

// ── files ──
pub(crate) const ALL_FILE_STAMPS: &str =
    "SELECT id, relativePath, mtimeMs, size, fileHash FROM files ORDER BY id";
pub(crate) const FILE_BY_RELATIVE_PATH: &str = concat!(
    "SELECT ",
    file_columns!(),
    " FROM files f WHERE f.relativePath = ?1 ORDER BY f.id LIMIT 1"
);
pub(crate) const FILE_BY_ID: &str =
    concat!("SELECT ", file_columns!(), " FROM files f WHERE f.id = ?1");
pub(crate) const ALL_FILES_BY_ID: &str =
    concat!("SELECT ", file_columns!(), " FROM files f ORDER BY f.id");
pub(crate) const ALL_FILES_BY_PATH: &str = concat!(
    "SELECT ",
    file_columns!(),
    " FROM files f ORDER BY f.relativePath"
);

// ── per-file children, in extraction order ──
pub(crate) const SYMBOLS_BY_FILE: &str = concat!(
    "SELECT ",
    symbol_columns!(),
    " FROM symbols s WHERE s.fileId = ?1 ORDER BY s.id"
);
pub(crate) const IMPORTS_BY_FILE: &str = concat!(
    "SELECT ",
    import_columns!(),
    " FROM imports i WHERE i.fileId = ?1 ORDER BY i.id"
);

// ── every file at once (the oracle's `getAllFiles(false)`: `ORDER BY fileId, lineStart` and
// `ORDER BY fileId, line`; SQLite's sort keeps row-id order within ties) ──
pub(crate) const ALL_SYMBOLS_GROUPED: &str = concat!(
    "SELECT ",
    symbol_columns!(),
    ", s.fileId FROM symbols s ORDER BY s.fileId, s.lineStart, s.id"
);
pub(crate) const ALL_IMPORTS_GROUPED: &str = concat!(
    "SELECT ",
    import_columns!(),
    ", i.fileId FROM imports i ORDER BY i.fileId, i.line, i.id"
);

// ── search candidates (`index-store.ts:1575-1623`) ──
pub(crate) const FTS_MATCH: &str =
    "SELECT rowid, rank FROM symbols_fts WHERE symbols_fts MATCH ?1 ORDER BY rank LIMIT ?2";
pub(crate) const FILE_ID_BY_SYMBOL_ID: &str = "SELECT fileId FROM symbols WHERE id = ?1";
pub(crate) const FILE_IDS_BY_SYMBOL_NAME_LIKE: &str = "SELECT DISTINCT fileId FROM symbols WHERE name LIKE ?1 ESCAPE '\\' COLLATE NOCASE ORDER BY fileId";
pub(crate) const FILE_IDS_BY_RELATIVE_PATH_LIKE: &str =
    "SELECT id FROM files WHERE relativePath LIKE ?1 COLLATE NOCASE ORDER BY id";

// ── query seeds (`index-store.ts:1629-1726`) ──
pub(crate) const SYMBOL_SEED_BY_ID: &str =
    "SELECT fileId, name, signature, docComment FROM symbols WHERE id = ?1";
pub(crate) const FILE_IDS_BY_IMPORT_LIKE: &str = "SELECT DISTINCT fileId FROM imports WHERE source LIKE ?1 COLLATE NOCASE OR names LIKE ?1 COLLATE NOCASE ORDER BY fileId";
pub(crate) const SYMBOL_COUNT: &str = "SELECT COUNT(*) FROM symbols";
pub(crate) const ALL_FILE_PATHS: &str = "SELECT id, relativePath FROM files ORDER BY id";
pub(crate) const ALL_IMPORT_TEXTS: &str =
    "SELECT fileId, source, names FROM imports ORDER BY fileId, id";
/// Followed by a `WHERE` clause built at run time (an `IN` list of file ids).
pub(crate) const CANDIDATE_SYMBOLS: &str = "SELECT s.fileId, s.id, s.name, s.kind, s.lineStart, s.docComment, s.signature, s.exported FROM symbols s";
pub(crate) const CANDIDATE_IMPORTS: &str =
    "SELECT i.fileId, i.source, i.names, i.line FROM imports i";
pub(crate) const ALL_CANDIDATE_SYMBOLS: &str = "SELECT s.fileId, s.id, s.name, s.kind, s.lineStart, s.docComment, s.signature, s.exported FROM symbols s ORDER BY s.id";
pub(crate) const ALL_CANDIDATE_IMPORTS: &str =
    "SELECT i.fileId, i.source, i.names, i.line FROM imports i ORDER BY i.id";

// ── locate prefilter (`index-store.ts:1735-1758`): no ESCAPE, `_` and `%` are wildcards ──
pub(crate) const LOCATE_PATH_LIKE: &str =
    "SELECT id, relativePath FROM files WHERE relativePath LIKE ?1 ORDER BY id";
pub(crate) const LOCATE_TOKEN_LIKE: &str =
    "SELECT id, relativePath FROM files WHERE relativePath LIKE ?1 COLLATE NOCASE ORDER BY id";

// ── refs (`index-store.ts:1790-1840`) ──
pub(crate) const SYMBOLS_EXACT_NAME: &str = concat!(
    "SELECT ",
    symbol_columns!(),
    ", f.relativePath FROM symbols s JOIN files f ON s.fileId = f.id",
    " WHERE s.name = ?1 COLLATE NOCASE OR s.baseName = ?1 COLLATE NOCASE ORDER BY s.id"
);
pub(crate) const SYMBOLS_FUZZY_NAME: &str = concat!(
    "SELECT ",
    symbol_columns!(),
    ", f.relativePath FROM symbols s JOIN files f ON s.fileId = f.id",
    " WHERE s.name LIKE ?1 ESCAPE '\\' COLLATE NOCASE ORDER BY s.id"
);

// ── ls (`index-store.ts:1920-1935`): no ESCAPE, as in the oracle ──
pub(crate) const FILES_LIKE_RELATIVE_PATH: &str = concat!(
    "SELECT ",
    file_columns!(),
    " FROM files f WHERE f.relativePath LIKE ?1 ORDER BY f.relativePath"
);

// ── stats (`index-store.ts:1975-2000`) ──
pub(crate) const STATS_TOTALS: &str = "SELECT
  (SELECT COUNT(*) FROM files),
  (SELECT COUNT(*) FROM symbols),
  COALESCE((SELECT SUM(totalTokens) FROM files), 0),
  COALESCE((SELECT SUM(signatureTokens) FROM symbols), 0),
  (SELECT COUNT(*) FROM files WHERE parsed = 0),
  COALESCE((SELECT SUM(totalTokens) FROM files WHERE parsed = 0), 0)";
/// Languages count parsed files only; unparsed ("raw") files are summarised separately.
pub(crate) const ALL_RELATIVE_PATHS: &str =
    "SELECT relativePath FROM files WHERE parsed = 1 ORDER BY id";

// ── vectors (`index-store.ts:2021-2366`, contract `embeddings.md` section 4) ──
pub(crate) const VECTOR_ID_BY_HASH: &str =
    "SELECT id FROM vector_cache WHERE model = ?1 AND dim = ?2 AND textHash = ?3";
pub(crate) const VECTOR_IDS_OF_MODEL: &str =
    "SELECT textHash, id FROM vector_cache WHERE model = ?1 AND dim = ?2";
pub(crate) const UPSERT_VECTOR: &str = "INSERT INTO vector_cache (model, dim, textHash, vec) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (model, dim, textHash) DO UPDATE SET vec = excluded.vec RETURNING id";
pub(crate) const LINK_SYMBOL_VECTOR: &str =
    "INSERT OR REPLACE INTO symbol_vectors (symbolId, vectorId) VALUES (?1, ?2)";
/// Links only a symbol that still exists (phase 1 runs after the pending list was read).
pub(crate) const LINK_EXISTING_SYMBOL_VECTOR: &str = "INSERT OR REPLACE INTO symbol_vectors (symbolId, vectorId) SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM symbols WHERE id = ?1)";
pub(crate) const DELETE_ALL_SYMBOL_VECTORS: &str = "DELETE FROM symbol_vectors";
pub(crate) const DELETE_MODEL_VECTORS: &str = "DELETE FROM vector_cache WHERE model = ?1";
pub(crate) const EMBEDDED_COUNT: &str =
    "SELECT COUNT(*) FROM symbol_vectors sv JOIN symbols s ON s.id = sv.symbolId";
pub(crate) const PENDING_EMBED_SYMBOLS: &str = "SELECT s.id, s.kind, s.name, s.signature, s.docComment, f.relativePath FROM symbols s JOIN files f ON f.id = s.fileId LEFT JOIN symbol_vectors sv ON sv.symbolId = s.id WHERE sv.symbolId IS NULL ORDER BY s.id";
pub(crate) const ALL_EMBED_SYMBOLS: &str = "SELECT s.id, s.kind, s.name, s.signature, s.docComment, f.relativePath FROM symbols s JOIN files f ON f.id = s.fileId ORDER BY s.id";
pub(crate) const CURRENT_EMBED_SOURCE: &str = "SELECT s.name, s.kind, s.signature, s.docComment, f.relativePath FROM symbols s JOIN files f ON f.id = s.fileId WHERE s.id = ?1";
pub(crate) const VECTOR_MATRIX: &str = "SELECT sv.symbolId, s.fileId, vc.vec FROM symbol_vectors sv JOIN symbols s ON s.id = sv.symbolId JOIN vector_cache vc ON vc.id = sv.vectorId ORDER BY sv.symbolId";
