import Database from "better-sqlite3";
import { resolveIndexLocation, prepareIndexLocation } from "./index-location.js";
import { realpathSync, unlinkSync } from "fs";
import { readFile, stat } from "fs/promises";
import { resolve, relative, isAbsolute, dirname, basename, sep } from "path";
import { discoverSourceFiles, fileLooksBinary, isDiscoverablePath, isGeneratedFileName, looksBinary, looksMinified } from "./file-discovery.js";
import type { FileIndex, SymbolInfo, SymbolKind, ImportInfo, ReferenceInfo } from "./types.js";
import type { FileCandidate, FileIdentity, QueryCandidate, ReferenceCandidate, SearchCandidate } from "./contracts.js";
import { compareCodePoints, hashContent, estimateTokens, getExtension } from "./util.js";
import { parseFile, supportedExtensions } from "./parser.js";
import {
  bitsToBuffer,
  bufferToFloat32,
  buildEmbedText,
  dot,
  EMBED_MODELS,
  float32ToBuffer,
  hashText,
  quantizeBits,
  EMBED_BATCH_SIZE,
  type EmbedDtype,
  type Embedder,
} from "./embeddings.js";
import {
  loadMacroConfig,
  macroRulesKey,
  mergeMacroRules,
  seedMacroRules,
  type MacroRule,
} from "./macros.js";
import {
  buildQueryTerms,
  escapeLikePattern,
  lastPathSegment as sharedLastPathSegment,
  lastQualifiedSegment as sharedLastQualifiedSegment,
  normalizePath as sharedNormalizePath,
  normalizeText,
  pathPrefixSimilarity as sharedPathPrefixSimilarity,
  requiredSemanticHits,
  tokenizeText,
} from "./relevance.js";

const CACHE_VERSION = 8;
const REFERENCE_EXTRACTOR_VERSION = 4;
// Bump when symbol extraction changes. Unlike the reference refresh, this
// reparses every file in full: symbol ids change, and vectors relink from
// vector_cache wherever a symbol's embed text is unchanged.
const SYMBOL_EXTRACTOR_VERSION = 5;
const extensionTokens = new Set(supportedExtensions().map((extension) => extension.toLowerCase()));

// ── Schema ────────────────────────────────────────────────────────

const SCHEMA_SQL = `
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
  lastIndexed  REAL NOT NULL,
  mtimeMs      REAL NOT NULL DEFAULT 0,
  size         INTEGER NOT NULL DEFAULT 0,
  parsed       INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_files_relPath ON files(relativePath);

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
CREATE INDEX IF NOT EXISTS idx_sym_fileId ON symbols(fileId);
CREATE INDEX IF NOT EXISTS idx_sym_name ON symbols(name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_sym_baseName ON symbols(baseName COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS imports (
  id     INTEGER PRIMARY KEY,
  fileId INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  source TEXT NOT NULL,
  names  TEXT NOT NULL DEFAULT '[]',
  bindings TEXT NOT NULL DEFAULT '[]',
  line   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_imp_fileId ON imports(fileId);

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
CREATE INDEX IF NOT EXISTS idx_ref_fileId ON refs(fileId);
CREATE INDEX IF NOT EXISTS idx_ref_name ON refs(name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_ref_baseName ON refs(baseName COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_ref_source ON refs(source COLLATE NOCASE);

-- Dense embeddings. symbol_vectors maps a symbol row to the hash of the text
-- that was embedded for it; vector_cache holds the actual vectors keyed by
-- (model, textHash) so re-indexed files reuse embeddings for unchanged symbols.
-- symbol_vectors.bits is a denormalized copy of vector_cache.bits for the
-- current model: the Hamming pre-filter scans this small table as a single
-- blob instead of paging through vector_cache's 1.5 KB float rows.
CREATE TABLE IF NOT EXISTS symbol_vectors (
  symbolId INTEGER PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
  textHash TEXT NOT NULL,
  bits     BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS vector_cache (
  model    TEXT NOT NULL,
  textHash TEXT NOT NULL,
  dim      INTEGER NOT NULL,
  bits     BLOB NOT NULL,
  vec      BLOB NOT NULL,
  PRIMARY KEY (model, textHash)
);

CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(
  name, signature, docComment,
  content=symbols, content_rowid=id
);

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
`;

// ── Scoring helpers (unchanged from v3) ───────────────────────────

function normalize(text: string): string {
  return normalizeText(text);
}

function lastQualifiedSegment(text: string): string {
  return sharedLastQualifiedSegment(text);
}

function tokenize(text: string): string[] {
  return tokenizeText(text);
}

function normalizePath(text: string): string {
  return sharedNormalizePath(text);
}

function lastPathSegment(text: string): string {
  return sharedLastPathSegment(text);
}

// Query tokens found as words of `text`. Short tokens must equal a word, so a
// "q" or "$t" from `$tQ` no longer matches inside `$query` or `$tiebreaker`;
// longer ones may also prefix a word ("statement" finds "statements"). A
// PHP-style `$query` word also counts as "query".
function matchingWords(queryTokens: string[], text: string): string[] {
  // Every word match is also a substring match, so most texts skip tokenizing.
  const lowerText = text.toLowerCase();
  const candidates = queryTokens.filter((token) => lowerText.includes(token.replace(/^\$/, "")));
  if (candidates.length === 0) return [];
  const words = tokenize(text).flatMap((word) =>
    word.startsWith("$") && word.length > 1 ? [word, word.slice(1)] : [word]
  );
  return candidates.filter((token) =>
    words.some((word) => word === token || (token.length >= 4 && word.startsWith(token)))
  );
}

function pathQueryTokens(query: string): string[] {
  const tokens = tokenize(query);
  if (tokens.length <= 1) {
    return tokens;
  }

  const filtered = tokens.filter((token) => !extensionTokens.has(token));
  return filtered.length > 0 ? filtered : tokens;
}

function pathPrefixSimilarity(a?: string, b?: string): number {
  return sharedPathPrefixSimilarity(a, b);
}

// How agents type symbol lookups: `class Asset`, `function db_fetchAll`,
// `Component::Select`, `Component->Select`, `App\Models\Asset`. A leading
// declaration keyword becomes a kind filter, and a qualifier becomes an owner
// that ranks matching members first.
const DECLARATION_KEYWORD_KINDS: Record<string, SymbolKind[]> = {
  class: ["class"],
  interface: ["interface"],
  trait: ["trait"],
  enum: ["enum"],
  struct: ["struct"],
  type: ["type"],
  namespace: ["namespace"],
  method: ["method"],
  function: ["function", "method"],
  func: ["function", "method"],
  def: ["function", "method"],
  fn: ["function", "method"],
  const: ["constant", "variable"],
};
const DECLARATION_MODIFIERS =
  /^(?:(?:export|default|public|private|protected|static|abstract|final|async|readonly)\s+)+/i;
const IDENTIFIER = /^[A-Za-z_$][\w$]*$/;
const OWNER_PATH = /^[A-Za-z_$\\][\w$\\:.>-]*$/;
const OWNER_MATCH_BONUS = 500;

interface SearchIntent {
  name: string;
  owner?: string;
  kinds?: SymbolKind[];
}

function parseSearchIntent(query: string): SearchIntent | null {
  let text = query.trim();
  let kinds: SymbolKind[] | undefined;
  const declaration = /^([a-z]+)\s+(\S+)$/i.exec(text.replace(DECLARATION_MODIFIERS, ""));
  if (declaration && DECLARATION_KEYWORD_KINDS[declaration[1].toLowerCase()]) {
    kinds = DECLARATION_KEYWORD_KINDS[declaration[1].toLowerCase()];
    text = declaration[2];
  }

  let owner: string | undefined;
  const qualified = /^(.+)(?:::|->|\\|\.)([A-Za-z_$][\w$]*)$/.exec(text);
  if (qualified && OWNER_PATH.test(qualified[1])) {
    owner = qualified[1];
    text = qualified[2];
  }

  if ((!kinds && !owner) || !IDENTIFIER.test(text)) return null;
  return { name: text, owner, kinds };
}

function ownerMatches(file: FileIndex, symbol: SymbolInfo, owner: string): boolean {
  const ownerName = normalize(lastQualifiedSegment(owner.replace(/->/g, "::")));
  // A C++ out-of-line definition carries its owner in its name: `Widget::draw`.
  const qualifier = symbol.name
    .slice(0, symbol.name.length - lastQualifiedSegment(symbol.name).length)
    .replace(/(?:::|\.|\\)$/, "");
  if (
    [symbol.parent, qualifier].some(
      (candidate) => candidate && normalize(lastQualifiedSegment(candidate)) === ownerName
    )
  ) {
    return true;
  }
  // A PHP class has no parent; its namespace is a file-level symbol.
  return (
    !symbol.parent &&
    file.symbols.some(
      (candidate) => candidate.kind === "namespace" && normalize(candidate.name) === normalize(owner)
    )
  );
}

function matchesExactName(name: string, query: string): boolean {
  const lowerName = normalize(name);
  const lowerQuery = normalize(query);
  return lowerName === lowerQuery || normalize(lastQualifiedSegment(name)) === lowerQuery;
}

function scoreSearchCandidate(
  file: FileIndex,
  symbol: SymbolInfo,
  query: string,
  exact: boolean,
  from?: string
): SearchCandidate | null {
  const lowerQuery = normalize(query);
  const name = normalize(symbol.name);
  const qualified = normalize(lastQualifiedSegment(symbol.name));
  const queryTokens = tokenize(query);
  const reasons: string[] = [];
  let score = 0;
  let nameHit = false;

  if (matchesExactName(symbol.name, query)) {
    score += 1000;
    reasons.push(name === lowerQuery ? "exact-name" : "exact-qualified-segment");
    nameHit = true;
  } else if (exact) {
    return null;
  } else if (name.startsWith(lowerQuery) || qualified.startsWith(lowerQuery)) {
    score += 900;
    reasons.push("prefix-name");
    nameHit = true;
  } else if (name.includes(lowerQuery) || qualified.includes(lowerQuery)) {
    score += 800;
    reasons.push("substring-name");
    nameHit = true;
  }

  const uniqueTokenHits = new Set<string>();
  if (!exact) {
    const signatureHits = matchingWords(queryTokens, symbol.signature);
    const docHits = matchingWords(queryTokens, symbol.docComment ?? "");
    const pathHits = matchingWords(queryTokens, file.relativePath);

    if (!reasons.length && signatureHits.length > 0) {
      score += 700 + signatureHits.length * 5;
      reasons.push("signature-token");
    }
    if (docHits.length > 0) {
      score += docHits.length * 15;
      reasons.push("doc-token");
    }
    if (pathHits.length > 0) {
      score += pathHits.length * 10;
      reasons.push("path-token");
    }

    for (const token of [...signatureHits, ...docHits, ...pathHits]) {
      uniqueTokenHits.add(token);
    }
  }

  // Name-less matches need full coverage for short queries (a lone
  // "alpha" hit must not satisfy a two-token query like "alphaTwo").
  const minimumHits = Math.max(
    requiredSemanticHits(queryTokens.length),
    Math.min(queryTokens.length, 2)
  );
  if (!nameHit && uniqueTokenHits.size < minimumHits) {
    return null;
  }

  if (!reasons.length) {
    return null;
  }

  if (symbol.exported) {
    score += 25;
    reasons.push("exported");
  }

  const pathBias = pathPrefixSimilarity(from, file.relativePath);
  if (pathBias > 0) {
    score += pathBias * 20;
    reasons.push("path-bias");
  }

  return {
    file,
    symbol,
    score,
    reasons: Array.from(new Set(reasons)),
  };
}

function matchesReference(referenceName: string, query: string, exact: boolean): boolean {
  if (exact) {
    return matchesExactName(referenceName, query);
  }

  const lowerName = normalize(referenceName);
  const lowerQuery = normalize(query);
  return (
    lowerName.includes(lowerQuery) ||
    normalize(lastQualifiedSegment(referenceName)).includes(lowerQuery)
  );
}

function referenceScore(
  name: string,
  query: string,
  from: string | undefined,
  filePath: string,
  exact: boolean
): number {
  let score = matchesExactName(name, query) ? 100 : 0;
  if (!score && !exact) {
    const lowerName = normalize(name);
    const lowerQuery = normalize(query);
    if (lowerName.startsWith(lowerQuery)) score = 80;
    else if (lowerName.includes(lowerQuery)) score = 60;
  }
  return score + pathPrefixSimilarity(from, filePath) * 10;
}

function scoreFileCandidate(
  file: FileIdentity,
  query: string,
  exact: boolean,
  from?: string
): FileCandidate | null {
  const path = normalizePath(file.relativePath);
  const base = lastPathSegment(file.relativePath);
  const lowerQuery = normalizePath(query);
  const queryTokens = pathQueryTokens(query);
  const segments = path.split("/").filter(Boolean);
  const reasons: string[] = [];
  let score = 0;

  if (path === lowerQuery) {
    score += 1200;
    reasons.push("exact-path");
  } else if (base === lowerQuery) {
    score += 1000;
    reasons.push("exact-basename");
  } else if (exact) {
    return null;
  } else {
    if (path.startsWith(lowerQuery)) {
      score += 900;
      reasons.push("prefix-path");
    } else if (base.startsWith(lowerQuery)) {
      score += 850;
      reasons.push("prefix-basename");
    } else if (base.includes(lowerQuery)) {
      score += 775;
      reasons.push("substring-basename");
    } else if (path.includes(lowerQuery)) {
      score += 700;
      reasons.push("substring-path");
    }

    const basenameHits = queryTokens.filter((token) => base.includes(token));
    const segmentHits = queryTokens.filter((token) =>
      segments.some((segment) => segment.includes(token))
    );
    const pathHits = queryTokens.filter((token) => path.includes(token));

    if (basenameHits.length > 0) {
      score += basenameHits.length * 80;
      reasons.push("basename-token");
    }
    if (segmentHits.length > 0) {
      score += segmentHits.length * 40;
      reasons.push("segment-token");
    }
    if (pathHits.length > 0) {
      score += pathHits.length * 15;
      reasons.push("path-token");
    }
  }

  if (!reasons.length) {
    return null;
  }

  const pathBias = pathPrefixSimilarity(from, file.relativePath);
  if (pathBias > 0) {
    score += pathBias * 25;
    reasons.push("path-bias");
  }

  return {
    file,
    score,
    reasons: Array.from(new Set(reasons)),
  };
}

// ── Row-to-object helpers ─────────────────────────────────────────

interface FileRow {
  id: number;
  filePath: string;
  relativePath: string;
  fileHash: string;
  totalTokens: number;
  lastIndexed: number;
  mtimeMs: number;
  size: number;
  parsed: number;
}

interface SymbolRow {
  id: number;
  fileId: number;
  name: string;
  kind: string;
  lineStart: number;
  lineEnd: number;
  docComment: string | null;
  signature: string;
  tokens: number;
  signatureTokens: number;
  children: string;
  exported: number;
  parent: string | null;
}

interface ImportRow {
  id: number;
  fileId: number;
  source: string;
  names: string;
  bindings: string;
  line: number;
}

interface RefRow {
  id: number;
  fileId: number;
  kind: string;
  name: string;
  line: number;
  col: number;
  source: string | null;
  contextSymbol: string | null;
}

// ── Dense embedding types ─────────────────────────────────────────

const DEFAULT_EMBED_BATCH_SIZE = EMBED_BATCH_SIZE;
const DEFAULT_VECTOR_WRITE_BATCH_SIZE = 4096;
/** Stay well under SQLite's default SQLITE_MAX_VARIABLE_NUMBER (999 on old builds). */
const SQL_IN_CHUNK = 500;
/** Bound filesystem concurrency so large repositories avoid serial I/O without flooding the OS. */
const FILE_IO_BATCH_SIZE = 64;

interface FileStatSnapshot {
  mtimeMs: number;
  size: number;
}

interface MacroSourceSnapshot extends FileStatSnapshot {
  rules: MacroRule[];
}

export interface IndexStoreOptions {
  quiet?: boolean;
  /** Request-scoped environment used when resolving the index location. */
  env?: NodeJS.ProcessEnv;
  /** Base directory for relative index-location environment values. */
  cwd?: string;
  /** Destination for request diagnostics emitted by store-facing callers. */
  stderr?: IndexStoreOutput;
  /** Retain the packed sign-bit scan buffer between dense searches. */
  cacheDense?: boolean;
  onIndexProgress?: (done: number, total: number) => void;
  signal?: AbortSignal;
}

export interface IndexStoreRequestOptions {
  quiet?: boolean;
  stderr?: IndexStoreOutput;
  /** Called before each file a full validation checks. */
  onIndexProgress?: (done: number, total: number) => void;
  /** Stops a full validation between files; files already indexed stay indexed. */
  signal?: AbortSignal;
}

export interface IndexStoreOutput {
  write(chunk: string | Uint8Array): unknown;
}

export interface EmbeddingStatus {
  model: string | null;
  dtype: EmbedDtype | null;
  dim: number | null;
  /** symbol_vectors rows for the current model that still point at a live symbol. */
  embedded: number;
  /** Total symbols in the index. */
  total: number;
}

export interface EmbedProjectOptions {
  force?: boolean;
  onProgress?: (done: number, total: number) => void;
  batchSize?: number | "auto";
  writeBatchSize?: number;
}

export interface BatchTrial {
  batchSize: number;
  elapsedMs: number;
  symbolsPerSecond: number;
  error?: string;
}

export function selectAutoBatchSize(trials: BatchTrial[], tolerance = 0.03): number | undefined {
  const successful = trials.filter((trial) => !trial.error);
  if (successful.length === 0) return undefined;
  const fastest = Math.max(...successful.map((trial) => trial.symbolsPerSecond));
  return Math.min(
    ...successful
      .filter((trial) => trial.symbolsPerSecond >= fastest * (1 - tolerance))
      .map((trial) => trial.batchSize)
  );
}

export interface EmbedProjectTimings {
  prepareMs: number;
  cacheMs: number;
  tuneMs: number;
  inferenceMs: number;
  postProcessMs: number;
  writeMs: number;
}

export interface EmbedProjectResult {
  /** Symbols whose text was sent to the embedder in this run. */
  embedded: number;
  /** Symbols served from vector_cache (or deduped against an identical text in this run). */
  reused: number;
  /** Symbols that had no vector at the start of the run. */
  total: number;
  batchSize: number;
  writeBatchSize: number;
  batchTrials: BatchTrial[];
  timings: EmbedProjectTimings;
}

export interface DenseCandidate {
  symbolId: number;
  fileId: number;
  similarity: number;
  rank: number;
}

/** Subset of DenseCandidate that queryCandidates needs to seed files. */
export interface DenseSeed {
  symbolId: number;
  fileId: number;
  rank: number;
}

function popcount32(x: number): number {
  x = x - ((x >>> 1) & 0x55555555);
  x = (x & 0x33333333) + ((x >>> 2) & 0x33333333);
  return (((x + (x >>> 4)) & 0x0f0f0f0f) * 0x01010101) >>> 24;
}

/** Parse a comma-separated list of non-negative integers (group_concat output). */
function parseIdList(text: string, expected: number): Int32Array {
  const out = new Int32Array(expected);
  let count = 0;
  let current = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code === 44 /* , */) {
      out[count++] = current;
      current = 0;
    } else {
      current = current * 10 + (code - 48);
    }
  }
  out[count++] = current;
  if (count !== expected) {
    throw new Error(`symbol_vectors id list has ${count} entries; expected ${expected}`);
  }
  return out;
}

function symbolRowToInfo(row: SymbolRow): SymbolInfo {
  return {
    id: row.id,
    name: row.name,
    kind: row.kind as SymbolKind,
    lineStart: row.lineStart,
    lineEnd: row.lineEnd,
    docComment: row.docComment ?? undefined,
    signature: row.signature,
    tokens: row.tokens,
    signatureTokens: row.signatureTokens,
    children: JSON.parse(row.children),
    exported: row.exported === 1,
    parent: row.parent ?? undefined,
  };
}

function importRowToInfo(row: ImportRow): ImportInfo {
  return {
    source: row.source,
    names: JSON.parse(row.names),
    bindings: JSON.parse(row.bindings || "[]"),
    line: row.line,
  };
}

function refRowToInfo(row: RefRow): ReferenceInfo {
  return {
    kind: row.kind as ReferenceInfo["kind"],
    name: row.name,
    line: row.line,
    column: row.col,
    source: row.source ?? undefined,
    contextSymbol: row.contextSymbol ?? undefined,
  };
}

// ── IndexStore ────────────────────────────────────────────────────

export class IndexStore {
  private db: Database.Database;
  private projectRoot: string;
  private requestedRoot: string;
  private extractionRefreshPending = false;
  private symbolRefreshPending = false;
  // `model` is the vector_cache key, which includes a non-q8 dtype.
  private vectorRelinkConfig: { model: string; dim: number; maxChars: number } | null | undefined;

  // Prepared statements (initialized lazily after schema is ready)
  private stmts!: {
    getFileByPath: Database.Statement;
    getFileById: Database.Statement;
    getSymbolsByFileId: Database.Statement;
    getImportsByFileId: Database.Statement;
    getRefsByFileId: Database.Statement;
    insertFile: Database.Statement;
    updateFileTouch: Database.Statement;
    insertSymbol: Database.Statement;
    insertImport: Database.Statement;
    insertRef: Database.Statement;
    deleteFileById: Database.Statement;
    allFiles: Database.Statement;
    allSymbolsGrouped: Database.Statement;
    allImportsGrouped: Database.Statement;
    allRefsGrouped: Database.Statement;
    ftsMatch: Database.Statement;
    filesLikeRelPath: Database.Statement;
    fileIdBySymbolId: Database.Statement;
    fileIdsBySymbolNameLike: Database.Statement;
    fileIdsByRelPathLike: Database.Statement;
    symbolSeedInfoById: Database.Statement;
    fileIdsByImportLike: Database.Statement;
    refsExactName: Database.Statement;
    refsFuzzyName: Database.Statement;
    refsExactSource: Database.Statement;
    refsFuzzySource: Database.Statement;
    symbolsExactName: Database.Statement;
    symbolsFuzzyName: Database.Statement;
    cachedVectorBits: Database.Statement;
    insertSymbolVector: Database.Statement;
  };

  private readonly dbPath: string;
  private readonly cacheDense: boolean;
  private requestOptions: IndexStoreRequestOptions;
  private densePackedCache: {
    model: string;
    dim: number;
    bits: Buffer;
    ids: string;
    n: number;
  } | null = null;

  constructor(projectRoot: string, options: IndexStoreOptions = {}) {
    const resolvedRoot = resolve(projectRoot);
    this.requestedRoot = resolvedRoot;
    try {
      this.projectRoot = realpathSync.native(resolvedRoot);
    } catch {
      this.projectRoot = resolvedRoot;
    }
    const location = resolveIndexLocation(this.projectRoot, {
      env: options.env,
      home: options.env?.HOME,
      cwd: options.cwd,
    });
    prepareIndexLocation(location, options.quiet, options.stderr);
    const dbPath = this.dbPath = location.indexPath;
    this.cacheDense = options.cacheDense ?? false;
    this.requestOptions = {
      quiet: options.quiet,
      stderr: options.stderr,
      onIndexProgress: options.onIndexProgress,
      signal: options.signal,
    };
    try {
      this.db = new Database(dbPath);
    } catch {
      // Corrupt or non-SQLite file — delete and recreate
      try { unlinkSync(dbPath); } catch { /* ignore */ }
      this.db = new Database(dbPath);
    }
    this.db.pragma("journal_mode = WAL");
    this.db.pragma("foreign_keys = ON");
    this.db.pragma("busy_timeout = 5000");
    this.ensureSchema();
    this.migrateCanonicalRoot();
    this.extractionRefreshPending =
      this.getMeta("referenceExtractorVersion") !== String(REFERENCE_EXTRACTOR_VERSION);
    this.symbolRefreshPending =
      this.getMeta("symbolExtractorVersion") !== String(SYMBOL_EXTRACTOR_VERSION);
    this.prepareStatements();
  }

  private canonicalFilePath(filePath: string): string {
    const absolute = resolve(filePath);
    const rel = relative(this.requestedRoot, absolute);
    if (rel === "" || (rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel))) {
      return resolve(this.projectRoot, rel);
    }
    const canonicalRelative = relative(this.projectRoot, absolute);
    if (
      canonicalRelative === "" ||
      (canonicalRelative !== ".." && !canonicalRelative.startsWith(`..${sep}`) && !isAbsolute(canonicalRelative))
    ) {
      return absolute;
    }
    try {
      // Canonicalize directory aliases, but preserve a file symlink's own
      // identity and extension, matching discovery and cache removal paths.
      return resolve(realpathSync.native(dirname(absolute)), basename(absolute));
    } catch {
      return absolute;
    }
  }

  private ensureSchema(): void {
    const versionRow = (() => {
      try {
        return this.db.prepare("SELECT value FROM meta WHERE key = 'version'").get() as
          | { value: string }
          | undefined;
      } catch {
        return undefined;
      }
    })();

    if (versionRow && Number(versionRow.value) === CACHE_VERSION) {
      this.migrateSchemaAdditions();
      return;
    }

    // Version mismatch or fresh DB — recreate schema
    this.db.exec(`
      DROP TABLE IF EXISTS symbols_fts;
      DROP TABLE IF EXISTS symbol_vectors;
      DROP TABLE IF EXISTS vector_cache;
      DROP TABLE IF EXISTS refs;
      DROP TABLE IF EXISTS imports;
      DROP TABLE IF EXISTS symbols;
      DROP TABLE IF EXISTS files;
      DROP TABLE IF EXISTS meta;
      DROP TRIGGER IF EXISTS sym_ai;
      DROP TRIGGER IF EXISTS sym_ad;
      DROP TRIGGER IF EXISTS sym_au;
    `);
    this.db.exec(SCHEMA_SQL);
    this.db.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES ('version', ?)").run(
      String(CACHE_VERSION)
    );
    this.db.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES ('projectRoot', ?)").run(
      this.projectRoot
    );
    this.db.prepare(
      "INSERT OR REPLACE INTO meta (key, value) VALUES ('referenceExtractorVersion', ?)"
    ).run(String(REFERENCE_EXTRACTOR_VERSION));
    this.db.prepare(
      "INSERT OR REPLACE INTO meta (key, value) VALUES ('symbolExtractorVersion', ?)"
    ).run(String(SYMBOL_EXTRACTOR_VERSION));
  }

  /** Additive migrations preserve file/symbol ids and the vector cache. */
  private migrateSchemaAdditions(): void {
    const columns = (table: string): Set<string> =>
      new Set(
        (this.db.prepare(`PRAGMA table_info(${table})`).all() as Array<{ name: string }>).map(
          (row) => row.name
        )
      );
    const symbolColumns = columns("symbols");
    const refColumns = columns("refs");
    const importColumns = columns("imports");
    const fileColumns = columns("files");

    const addSymbolBaseName = !symbolColumns.has("baseName");
    const addRefBaseName = !refColumns.has("baseName");
    const addImportBindings = !importColumns.has("bindings");
    const addFileParsed = !fileColumns.has("parsed");
    if (!addSymbolBaseName && !addRefBaseName && !addImportBindings && !addFileParsed) return;
    this.db.transaction(() => {
      if (addFileParsed) {
        // Before raw-file indexing, every stored file was parsed.
        this.db.exec("ALTER TABLE files ADD COLUMN parsed INTEGER NOT NULL DEFAULT 1");
      }
      if (addSymbolBaseName) {
        this.db.exec("ALTER TABLE symbols ADD COLUMN baseName TEXT NOT NULL DEFAULT ''");
      }
      if (addRefBaseName) {
        this.db.exec("ALTER TABLE refs ADD COLUMN baseName TEXT NOT NULL DEFAULT ''");
      }
      if (addImportBindings) {
        this.db.exec("ALTER TABLE imports ADD COLUMN bindings TEXT NOT NULL DEFAULT '[]'");
      }

      if (addSymbolBaseName) {
        const updateSymbol = this.db.prepare("UPDATE symbols SET baseName = ? WHERE id = ?");
        for (const row of this.db.prepare("SELECT id, name FROM symbols").all() as Array<{ id: number; name: string }>) {
          updateSymbol.run(lastQualifiedSegment(row.name), row.id);
        }
      }
      if (addRefBaseName) {
        const updateRef = this.db.prepare("UPDATE refs SET baseName = ? WHERE id = ?");
        for (const row of this.db.prepare("SELECT id, name FROM refs").all() as Array<{ id: number; name: string }>) {
          updateRef.run(lastQualifiedSegment(row.name), row.id);
        }
      }
      this.db.exec("CREATE INDEX IF NOT EXISTS idx_sym_baseName ON symbols(baseName COLLATE NOCASE)");
      this.db.exec("CREATE INDEX IF NOT EXISTS idx_ref_baseName ON refs(baseName COLLATE NOCASE)");
      this.db.exec("CREATE INDEX IF NOT EXISTS idx_ref_source ON refs(source COLLATE NOCASE)");
    })();
  }

  /** Rewrite absolute cache identities when the same root is opened through an OS alias. */
  private migrateCanonicalRoot(): void {
    const storedRoot = this.getMeta("projectRoot");
    if (storedRoot === this.projectRoot) return;

    this.db.transaction(() => {
      const update = this.db.prepare("UPDATE files SET filePath = ? WHERE id = ?");
      for (const row of this.db.prepare("SELECT id, relativePath FROM files").all() as Array<{ id: number; relativePath: string }>) {
        if (row.relativePath === ".." || row.relativePath.startsWith("../")) continue;
        update.run(resolve(this.projectRoot, row.relativePath), row.id);
      }

      const snapshot = this.getMeta("macroSourceSnapshot");
      if (snapshot) {
        try {
          const parsed = JSON.parse(snapshot) as Record<string, MacroSourceSnapshot>;
          const migrated: Record<string, MacroSourceSnapshot> = {};
          for (const [oldPath, value] of Object.entries(parsed)) {
            const rel = storedRoot ? relative(storedRoot, oldPath) : relative(this.projectRoot, oldPath);
            if (rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel)) {
              migrated[resolve(this.projectRoot, rel)] = value;
            }
          }
          this.setMeta("macroSourceSnapshot", JSON.stringify(migrated));
        } catch {
          this.setMeta("macroSourceSnapshot", "{}");
        }
      }
      this.setMeta("projectRoot", this.projectRoot);
    })();
  }

  private prepareStatements(): void {
    this.stmts = {
      getFileByPath: this.db.prepare("SELECT * FROM files WHERE filePath = ?"),
      getFileById: this.db.prepare("SELECT * FROM files WHERE id = ?"),
      getSymbolsByFileId: this.db.prepare("SELECT * FROM symbols WHERE fileId = ?"),
      getImportsByFileId: this.db.prepare("SELECT * FROM imports WHERE fileId = ?"),
      getRefsByFileId: this.db.prepare("SELECT * FROM refs WHERE fileId = ?"),
      insertFile: this.db.prepare(
        "INSERT INTO files (filePath, relativePath, fileHash, totalTokens, lastIndexed, mtimeMs, size, parsed) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
      ),
      updateFileTouch: this.db.prepare(
        "UPDATE files SET lastIndexed = ?, mtimeMs = ?, size = ? WHERE id = ?"
      ),
      insertSymbol: this.db.prepare(
        "INSERT INTO symbols (fileId, name, baseName, kind, lineStart, lineEnd, docComment, signature, tokens, signatureTokens, children, exported, parent) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
      ),
      insertImport: this.db.prepare(
        "INSERT INTO imports (fileId, source, names, bindings, line) VALUES (?, ?, ?, ?, ?)"
      ),
      insertRef: this.db.prepare(
        "INSERT INTO refs (fileId, kind, name, baseName, line, col, source, contextSymbol) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
      ),
      deleteFileById: this.db.prepare("DELETE FROM files WHERE id = ?"),
      allFiles: this.db.prepare("SELECT * FROM files"),
      allSymbolsGrouped: this.db.prepare("SELECT * FROM symbols ORDER BY fileId, lineStart"),
      allImportsGrouped: this.db.prepare("SELECT * FROM imports ORDER BY fileId, line"),
      allRefsGrouped: this.db.prepare("SELECT * FROM refs ORDER BY fileId, line"),
      ftsMatch: this.db.prepare(
        "SELECT rowid, rank FROM symbols_fts WHERE symbols_fts MATCH ? ORDER BY rank LIMIT ?"
      ),
      filesLikeRelPath: this.db.prepare("SELECT * FROM files WHERE relativePath LIKE ?"),
      refsExactName: this.db.prepare("SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.name = ? COLLATE NOCASE UNION SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.baseName = ? COLLATE NOCASE"),
      refsFuzzyName: this.db.prepare("SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.name LIKE ? ESCAPE '\\' COLLATE NOCASE"),
      refsExactSource: this.db.prepare("SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.source = ? COLLATE NOCASE"),
      refsFuzzySource: this.db.prepare("SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.source LIKE ? ESCAPE '\\' COLLATE NOCASE"),
      symbolsExactName: this.db.prepare("SELECT s.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM symbols s JOIN files f ON s.fileId = f.id WHERE s.name = ? COLLATE NOCASE UNION SELECT s.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM symbols s JOIN files f ON s.fileId = f.id WHERE s.baseName = ? COLLATE NOCASE"),
      symbolsFuzzyName: this.db.prepare("SELECT s.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM symbols s JOIN files f ON s.fileId = f.id WHERE s.name LIKE ? ESCAPE '\\' COLLATE NOCASE"),
      cachedVectorBits: this.db.prepare("SELECT bits FROM vector_cache WHERE model = ? AND textHash = ? AND dim = ?"),
      insertSymbolVector: this.db.prepare("INSERT OR REPLACE INTO symbol_vectors (symbolId, textHash, bits) VALUES (?, ?, ?)"),
      fileIdBySymbolId: this.db.prepare("SELECT fileId FROM symbols WHERE id = ?"),
      fileIdsBySymbolNameLike: this.db.prepare(
        "SELECT DISTINCT fileId FROM symbols WHERE name LIKE ? ESCAPE '\\' COLLATE NOCASE"
      ),
      fileIdsByRelPathLike: this.db.prepare(
        "SELECT id FROM files WHERE relativePath LIKE ? COLLATE NOCASE"
      ),
      symbolSeedInfoById: this.db.prepare(
        "SELECT fileId, name, signature, docComment FROM symbols WHERE id = ?"
      ),
      fileIdsByImportLike: this.db.prepare(
        "SELECT DISTINCT fileId FROM imports WHERE source LIKE ? COLLATE NOCASE OR names LIKE ? COLLATE NOCASE"
      ),
    };
  }

  // ── File reconstruction ─────────────────────────────────────────

  private reconstructFile(row: FileRow, includeReferences = true): FileIndex {
    const symbols = (this.stmts.getSymbolsByFileId.all(row.id) as SymbolRow[]).map(symbolRowToInfo);
    const imports = (this.stmts.getImportsByFileId.all(row.id) as ImportRow[]).map(importRowToInfo);
    const references = includeReferences
      ? (this.stmts.getRefsByFileId.all(row.id) as RefRow[]).map(refRowToInfo)
      : [];

    return {
      filePath: row.filePath,
      relativePath: row.relativePath,
      fileHash: row.fileHash,
      totalTokens: row.totalTokens,
      symbols,
      imports,
      references,
      lastIndexed: row.lastIndexed,
      parsed: row.parsed === 1,
    };
  }

  private fileIdentity(
    row: Pick<FileRow, "filePath" | "relativePath" | "fileHash" | "totalTokens" | "lastIndexed">
  ): FileIdentity {
    return {
      filePath: row.filePath,
      relativePath: row.relativePath,
      fileHash: row.fileHash,
      totalTokens: row.totalTokens,
      lastIndexed: row.lastIndexed,
    };
  }

  // ── Indexing ───────────────────────────────────────────────────

  private static readonly cFamilyExtensions = ["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"];

  private macroRules: MacroRule[] | null = null;

  // C/C++ macro rules = explicit `.ace.json` ignoreMacros + macros the
  // project itself defines as empty/identity. Computed once per store; a
  // changed rule set invalidates every cached file because it changes how
  // sources parse.
  private async ensureMacroRules(
    knownPaths?: string[],
    knownStats?: Map<string, FileStatSnapshot | null>
  ): Promise<MacroRule[]> {
    if (this.macroRules) return this.macroRules;

    const configured = loadMacroConfig(this.projectRoot);
    const seeded: MacroRule[] = [];
    const headerExtensions = new Set(IndexStore.cFamilyExtensions);
    const headerPaths = (
      knownPaths?.filter((filePath) => headerExtensions.has(getExtension(filePath))) ??
      await discoverSourceFiles(this.projectRoot, IndexStore.cFamilyExtensions)
    ).map((filePath) => resolve(filePath)).sort((a, b) => compareCodePoints(a, b));

    const storedSnapshotText = this.db
      .prepare("SELECT value FROM meta WHERE key = 'macroSourceSnapshot'")
      .pluck(true)
      .get() as string | undefined;
    let storedSnapshot: Record<string, MacroSourceSnapshot> = {};
    if (storedSnapshotText) {
      try {
        const parsed = JSON.parse(storedSnapshotText) as Record<string, MacroSourceSnapshot>;
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) storedSnapshot = parsed;
      } catch {
        // Invalid cache metadata is recoverable: rescan headers below.
      }
    }

    const nextSnapshot: Record<string, MacroSourceSnapshot> = {};
    for (let start = 0; start < headerPaths.length; start += FILE_IO_BATCH_SIZE) {
      const batch = headerPaths.slice(start, start + FILE_IO_BATCH_SIZE);
      const sources = await Promise.all(
        batch.map(async (filePath) => {
          let fileStat = knownStats?.get(filePath);
          if (fileStat === undefined) {
            try {
              const current = await stat(filePath);
              fileStat = { mtimeMs: current.mtimeMs, size: current.size };
            } catch {
              fileStat = null;
            }
          }
          if (!fileStat) return null;

          const cached = storedSnapshot[filePath];
          if (
            cached &&
            typeof cached.mtimeMs === "number" &&
            typeof cached.size === "number" &&
            Array.isArray(cached.rules) &&
            cached.mtimeMs === fileStat.mtimeMs &&
            cached.size === fileStat.size
          ) {
            return { filePath, ...cached };
          }

          try {
            const content = await readFile(filePath, "utf-8");
            const rules = content.includes("#define") ? seedMacroRules(content) : [];
            return { filePath, ...fileStat, rules };
          } catch {
            return null;
          }
        })
      );
      for (const source of sources) {
        if (!source) continue;
        nextSnapshot[source.filePath] = {
          mtimeMs: source.mtimeMs,
          size: source.size,
          rules: source.rules,
        };
        seeded.push(...source.rules);
      }
    }

    const nextSnapshotText = JSON.stringify(nextSnapshot);
    if (nextSnapshotText !== storedSnapshotText) {
      this.db.prepare(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('macroSourceSnapshot', ?)"
      ).run(nextSnapshotText);
    }

    this.macroRules = mergeMacroRules(configured, seeded);

    const key = macroRulesKey(this.macroRules);
    const stored = this.db.prepare("SELECT value FROM meta WHERE key = 'macroRules'").get() as
      | { value: string }
      | undefined;
    if (stored?.value !== key) {
      // Rules changed (or were never recorded for an existing cache):
      // everything must re-parse.
      this.db.exec("DELETE FROM files");
      this.db.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES ('macroRules', ?)").run(key);
      this.invalidateCaches();
    }

    return this.macroRules;
  }

  getMacroRules(): MacroRule[] {
    return this.macroRules ?? [];
  }

  async indexProject(): Promise<{ indexed: number; skipped: number; removed: number }> {
    // A long-lived store (the daemon) must notice header and .ace.json changes, so
    // recompute macro rules on every full validation. The header snapshot keeps
    // this cheap: unchanged headers are not re-read.
    this.macroRules = null;
    // Every file is discovered: unsupported types are indexed for their token count.
    const discoveredPaths = await discoverSourceFiles(this.projectRoot, null);
    const paths: string[] = [];
    const currentPaths = new Set<string>();
    const failures: string[] = [];

    // One bounded-concurrency stat pass feeds both macro discovery and normal
    // cache validation. This avoids two full filesystem walks per CLI call.
    const fileStats = new Map<string, FileStatSnapshot | null>();
    for (let start = 0; start < discoveredPaths.length; start += FILE_IO_BATCH_SIZE) {
      const batch = discoveredPaths.slice(start, start + FILE_IO_BATCH_SIZE);
      const stats = await Promise.all(
        batch.map(async (filePath) => {
          try {
            const current = await stat(filePath);
            if (!current.isFile()) return { kind: "nonfile" as const };
            return {
              kind: "file" as const,
              snapshot: { mtimeMs: current.mtimeMs, size: current.size },
            };
          } catch (error) {
            const code = (error as NodeJS.ErrnoException).code;
            if (code === "ENOENT" || code === "ENOTDIR") {
              return { kind: "absent" as const };
            }
            return { kind: "error" as const, error };
          }
        })
      );
      for (let i = 0; i < batch.length; i++) {
        const filePath = batch[i];
        const resolvedPath = resolve(filePath);
        const outcome = stats[i];
        if (outcome.kind === "file") {
          paths.push(filePath);
          currentPaths.add(resolvedPath);
          fileStats.set(resolvedPath, outcome.snapshot);
        } else if (outcome.kind === "error") {
          // An unreadable path may still be live. Retain its cached row rather
          // than treating a transient filesystem error as deletion.
          currentPaths.add(resolvedPath);
          const message = outcome.error instanceof Error
            ? outcome.error.message
            : String(outcome.error);
          failures.push(`${relative(this.projectRoot, filePath)}: ${message}`);
        }
      }
    }

    // Remove files no longer on disk
    const existingFiles = this.stmts.allFiles.all() as FileRow[];
    let removed = 0;
    const removeTransaction = this.db.transaction(() => {
      for (const row of existingFiles) {
        if (!currentPaths.has(row.filePath)) {
          this.stmts.deleteFileById.run(row.id);
          removed++;
        }
      }
    });
    removeTransaction();
    if (removed > 0) this.invalidateCaches();

    // Resolve macro rules once before file checks. indexFile also
    // calls this method, but it is then an immediate in-memory return.
    await this.ensureMacroRules(paths, fileStats);

    let indexed = 0;
    let skipped = discoveredPaths.length - paths.length;
    const { onIndexProgress, signal } = this.requestOptions;
    // File stats above are parallel; parsing stays sequential because several
    // tree-sitter native grammars are not reliable under concurrent parsing.
    for (let done = 0; done < paths.length; done++) {
      const filePath = paths[done];
      signal?.throwIfAborted();
      onIndexProgress?.(done, paths.length);
      try {
        const updated = await this.indexFile(filePath, fileStats.get(resolve(filePath)) ?? null);
        if (updated) indexed++;
        else skipped++;
      } catch (error) {
        skipped++;
        failures.push(`${relative(this.projectRoot, filePath)}: ${(error as Error).message}`);
      }
    }

    if (this.extractionRefreshPending && failures.length > 0) {
      throw new Error(
        `Reference index refresh failed for ${failures.length} file(s); retry after resolving the errors.\n` +
        failures.slice(0, 5).join("\n")
      );
    }
    if (this.extractionRefreshPending) {
      this.setMeta("referenceExtractorVersion", String(REFERENCE_EXTRACTOR_VERSION));
      this.extractionRefreshPending = false;
    }
    if (this.symbolRefreshPending) {
      // Files that failed keep their old rows and reparse when they next change.
      this.setMeta("symbolExtractorVersion", String(SYMBOL_EXTRACTOR_VERSION));
      this.symbolRefreshPending = false;
    }

    return { indexed, skipped, removed };
  }

  /**
   * Revalidate only the paths a file watcher reported. Returns null when the
   * change needs a full validation instead: C/C++ macro inputs, directories
   * that appeared or vanished, pending extractor refreshes, or unexpected errors.
   */
  async refreshPaths(filePaths: string[]): Promise<{ indexed: number } | null> {
    if (this.extractionRefreshPending || this.symbolRefreshPending) return null;
    let indexed = 0;
    for (const filePath of filePaths) {
      const absPath = resolve(filePath);
      let current: Awaited<ReturnType<typeof stat>> | null = null;
      try {
        current = await stat(absPath);
      } catch (error) {
        const code = (error as NodeJS.ErrnoException).code;
        if (code !== "ENOENT" && code !== "ENOTDIR") return null;
      }
      if (current?.isDirectory()) return null;
      if (!current && this.hasIndexedFilesUnder(absPath)) return null;
      if (!isDiscoverablePath(this.projectRoot, absPath, null)) continue;
      if (IndexStore.cFamilyExtensions.includes(getExtension(absPath))) return null;
      const snapshot = current?.isFile() ? { mtimeMs: current.mtimeMs, size: current.size } : null;
      if (await this.indexFile(absPath, snapshot)) indexed++;
    }
    return { indexed };
  }

  private hasIndexedFilesUnder(directory: string): boolean {
    const prefix = this.canonicalFilePath(directory) + sep;
    // Every path below `prefix` sorts between it and the next separator byte.
    const upper = prefix.slice(0, -1) + String.fromCharCode(sep.charCodeAt(0) + 1);
    return !!this.db
      .prepare("SELECT 1 FROM files WHERE filePath >= ? AND filePath < ? LIMIT 1")
      .get(prefix, upper);
  }

  async rebuildProject(): Promise<{ indexed: number; skipped: number; removed: number }> {
    // Cascades through symbols -> symbol_vectors; vector_cache is deliberately
    // kept so indexFile can relink unchanged symbol texts as rows are rebuilt.
    this.db.exec("DELETE FROM files");
    this.invalidateCaches();
    return this.indexProject();
  }

  async indexFile(filePath: string, knownStat?: FileStatSnapshot | null): Promise<boolean> {
    return this.indexFileContent(filePath, knownStat);
  }

  private async indexFileContent(
    filePath: string,
    knownStat?: FileStatSnapshot | null,
    suppliedContent?: string
  ): Promise<boolean> {
    const absPath = this.canonicalFilePath(filePath);

    // Macro preprocessing only affects C-family files. Other explicit-file
    // inspections should not need a corpus walk.
    const macroRules = IndexStore.cFamilyExtensions.includes(getExtension(absPath))
      ? await this.ensureMacroRules()
      : [];

    const existing = this.stmts.getFileByPath.get(absPath) as FileRow | undefined;
    let fileStat = knownStat;
    if (fileStat === undefined) {
      try {
        const current = await stat(absPath);
        fileStat = { mtimeMs: current.mtimeMs, size: current.size };
      } catch {
        fileStat = null;
      }
    }
    if (!fileStat) {
      if (existing) {
        this.stmts.deleteFileById.run(existing.id);
        this.invalidateCaches();
      }
      return false;
    }

    if (
      suppliedContent === undefined &&
      !this.extractionRefreshPending &&
      !this.symbolRefreshPending &&
      existing &&
      existing.mtimeMs === fileStat.mtimeMs &&
      existing.size === fileStat.size
    ) {
      return false;
    }

    const binary = suppliedContent === undefined ? await fileLooksBinary(absPath) : looksBinary(suppliedContent);
    const content = binary ? "" : suppliedContent ?? await readFile(absPath, "utf-8");
    if (binary || isGeneratedFileName(basename(absPath)) || looksMinified(getExtension(absPath), content)) {
      if (existing) {
        this.stmts.deleteFileById.run(existing.id);
        this.invalidateCaches();
      }
      return false;
    }
    const hash = hashContent(content);

    if (existing && existing.fileHash === hash && !this.symbolRefreshPending) {
      if (this.extractionRefreshPending) {
        const parsed = await parseFile(content, absPath, { macroRules });
        if (!parsed && extensionTokens.has(getExtension(absPath))) {
          throw new Error(`Unable to refresh extracted references for ${absPath}`);
        }
        this.db.transaction(() => {
          this.db.prepare("DELETE FROM imports WHERE fileId = ?").run(existing.id);
          this.db.prepare("DELETE FROM refs WHERE fileId = ?").run(existing.id);
          for (const imp of parsed?.imports ?? []) {
            this.stmts.insertImport.run(
              existing.id,
              imp.source,
              JSON.stringify(imp.names),
              JSON.stringify((imp as ImportInfo & { bindings?: unknown[] }).bindings ?? []),
              imp.line
            );
          }
          for (const ref of parsed?.references ?? []) {
            this.stmts.insertRef.run(
              existing.id,
              ref.kind,
              ref.name,
              lastQualifiedSegment(ref.name),
              ref.line,
              ref.column,
              ref.source ?? null,
              ref.contextSymbol ?? null
            );
          }
          this.stmts.updateFileTouch.run(Date.now(), fileStat.mtimeMs, fileStat.size, existing.id);
        })();
        return true;
      }
      this.stmts.updateFileTouch.run(Date.now(), fileStat.mtimeMs, fileStat.size, existing.id);
      return false;
    }

    const parsed = await parseFile(content, absPath, { macroRules });
    if (!parsed && this.extractionRefreshPending && extensionTokens.has(getExtension(absPath))) {
      throw new Error(`Unable to refresh extracted references for ${absPath}`);
    }
    // Files ace can't parse are still indexed, for their token count only.
    const isParsed = parsed !== null;
    const symbols = parsed?.symbols ?? [];
    const imports = parsed?.imports ?? [];
    const references = parsed?.references ?? [];

    const relPath = relative(this.projectRoot, absPath).split(sep).join("/");
    const totalTokens = estimateTokens(content);

    const insertAll = this.db.transaction(() => {
      if (existing) {
        this.stmts.deleteFileById.run(existing.id);
      }

      const result = this.stmts.insertFile.run(
        absPath,
        relPath,
        hash,
        totalTokens,
        Date.now(),
        fileStat.mtimeMs,
        fileStat.size,
        isParsed ? 1 : 0
      );
      const fileId = result.lastInsertRowid;

      for (const sym of symbols) {
        const inserted = this.stmts.insertSymbol.run(
          fileId,
          sym.name,
          lastQualifiedSegment(sym.name),
          sym.kind,
          sym.lineStart,
          sym.lineEnd,
          sym.docComment ?? null,
          sym.signature,
          sym.tokens,
          sym.signatureTokens,
          JSON.stringify(sym.children),
          sym.exported ? 1 : 0,
          sym.parent ?? null
        );
        this.relinkCachedVector(
          Number(inserted.lastInsertRowid),
          sym,
          relPath
        );
      }

      for (const imp of imports) {
        this.stmts.insertImport.run(
          fileId,
          imp.source,
          JSON.stringify(imp.names),
          JSON.stringify((imp as ImportInfo & { bindings?: unknown[] }).bindings ?? []),
          imp.line
        );
      }

      for (const ref of references) {
        this.stmts.insertRef.run(
          fileId,
          ref.kind,
          ref.name,
          lastQualifiedSegment(ref.name),
          ref.line,
          ref.column,
          ref.source ?? null,
          ref.contextSymbol ?? null
        );
      }
    });
    insertAll();
    this.invalidateCaches();

    return true;
  }

  // ── Queries ────────────────────────────────────────────────────

  getFile(filePath: string): FileIndex | undefined {
    const abs = this.canonicalFilePath(filePath);
    const row = this.stmts.getFileByPath.get(abs) as FileRow | undefined;
    if (!row) return undefined;
    return this.reconstructFile(row);
  }

  getAllFiles(includeReferences = true): FileIndex[] {
    const fileRows = this.stmts.allFiles.all() as FileRow[];
    if (fileRows.length === 0) return [];

    // Batch-load all child rows and group by fileId for efficiency
    const allSymbols = this.stmts.allSymbolsGrouped.all() as SymbolRow[];
    const allImports = this.stmts.allImportsGrouped.all() as ImportRow[];
    const allRefs = includeReferences ? this.stmts.allRefsGrouped.all() as RefRow[] : [];

    const symbolsByFile = new Map<number, SymbolInfo[]>();
    for (const row of allSymbols) {
      let arr = symbolsByFile.get(row.fileId);
      if (!arr) {
        arr = [];
        symbolsByFile.set(row.fileId, arr);
      }
      arr.push(symbolRowToInfo(row));
    }

    const importsByFile = new Map<number, ImportInfo[]>();
    for (const row of allImports) {
      let arr = importsByFile.get(row.fileId);
      if (!arr) {
        arr = [];
        importsByFile.set(row.fileId, arr);
      }
      arr.push(importRowToInfo(row));
    }

    const refsByFile = new Map<number, ReferenceInfo[]>();
    for (const row of allRefs) {
      let arr = refsByFile.get(row.fileId);
      if (!arr) {
        arr = [];
        refsByFile.set(row.fileId, arr);
      }
      arr.push(refRowToInfo(row));
    }

    return fileRows.map((row) => ({
      filePath: row.filePath,
      relativePath: row.relativePath,
      fileHash: row.fileHash,
      totalTokens: row.totalTokens,
      symbols: symbolsByFile.get(row.id) ?? [],
      imports: importsByFile.get(row.id) ?? [],
      references: includeReferences ? refsByFile.get(row.id) ?? [] : [],
      lastIndexed: row.lastIndexed,
      parsed: row.parsed === 1,
    }));
  }

  searchSymbolsDetailed(
    query: string,
    options: {
      kindFilter?: SymbolKind[];
      exact?: boolean;
      from?: string;
    } = {}
  ): SearchCandidate[] {
    const intent = parseSearchIntent(query);
    if (intent) {
      const kindFilter = intent.kinds && options.kindFilter?.length
        ? intent.kinds.filter((kind) => options.kindFilter!.includes(kind))
        : intent.kinds ?? options.kindFilter;
      if (!intent.kinds || kindFilter?.length) {
        const results = this.rankSymbolCandidates(intent.name, { ...options, kindFilter }, intent.owner);
        if (results.some((result) => result.reasons.some((reason) => reason.startsWith("exact-")))) {
          return results;
        }
      }
    }
    return this.rankSymbolCandidates(query, options);
  }

  private rankSymbolCandidates(
    query: string,
    options: {
      kindFilter?: SymbolKind[];
      exact?: boolean;
      from?: string;
    },
    owner?: string
  ): SearchCandidate[] {
    // Use FTS5 to narrow candidates, then score in JS
    const candidateFiles = this.getCandidateFilesForSymbolSearch(query);
    const results: SearchCandidate[] = [];

    for (const file of candidateFiles) {
      for (const symbol of file.symbols) {
        if (options.kindFilter?.length && !options.kindFilter.includes(symbol.kind)) {
          continue;
        }

        const candidate = scoreSearchCandidate(
          file,
          symbol,
          query,
          options.exact ?? false,
          options.from
        );
        if (candidate && owner && ownerMatches(file, symbol, owner)) {
          candidate.score += OWNER_MATCH_BONUS;
          candidate.reasons.push("owner");
        }
        if (candidate) {
          results.push(candidate);
        }
      }
    }

    results.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      if (a.symbol.name.length !== b.symbol.name.length) {
        return a.symbol.name.length - b.symbol.name.length;
      }
      const pathCmp = compareCodePoints(a.file.relativePath, b.file.relativePath);
      if (pathCmp !== 0) return pathCmp;
      return a.symbol.lineStart - b.symbol.lineStart;
    });

    return results;
  }

  private getCandidateFilesForSymbolSearch(query: string): FileIndex[] {
    const tokens = tokenize(query);
    const lowerQuery = normalize(query);

    // Collect candidate file IDs from FTS5
    const fileIds = new Set<number>();

    // FTS5 match on symbol name/signature/docComment
    const ftsQuery = tokens.map((t) => `"${t.replace(/"/g, '""')}"`).join(" OR ");
    if (ftsQuery) {
      try {
        const ftsRows = this.stmts.ftsMatch.all(ftsQuery, 500) as Array<{ rowid: number; rank: number }>;
        // Get fileIds for matched symbols
        for (const row of ftsRows) {
          const symRow = this.stmts.fileIdBySymbolId.get(row.rowid) as { fileId: number } | undefined;
          if (symRow) fileIds.add(symRow.fileId);
        }
      } catch {
        // FTS query syntax error — fall through to full scan
      }
    }

    // Also match by symbol name LIKE (catches cases FTS might miss)
    const likeRows = this.stmts.fileIdsBySymbolNameLike.all(`%${escapeLikePattern(lowerQuery)}%`) as Array<{ fileId: number }>;
    for (const row of likeRows) fileIds.add(row.fileId);

    // Also match by file path containing query tokens
    for (const token of tokens) {
      const pathRows = this.stmts.fileIdsByRelPathLike.all(`%${token}%`) as Array<{ id: number }>;
      for (const row of pathRows) fileIds.add(row.id);
    }

    // If we found no candidates, fall back to all files
    if (fileIds.size === 0) {
      return this.getAllFiles(false);
    }

    // Reconstruct FileIndex objects for candidates
    const results: FileIndex[] = [];
    for (const id of fileIds) {
      const row = this.stmts.getFileById.get(id) as FileRow | undefined;
      if (row) results.push(this.reconstructFile(row, false));
    }
    return results;
  }

  /**
   * Get candidate files narrowed by FTS5 for query command.
   */
  queryCandidates(query: string, max: number, dense?: DenseSeed[]): QueryCandidate[] {
    const terms = buildQueryTerms(query);
    const queryTokens = terms.semanticTokens.length > 0 ? terms.semanticTokens : terms.rawTokens;
    const candidateLimit = Math.max(max * 20, 100);
    const seeds = new Map<number, { score: number; reasons: Set<string>; matchedTokens: Set<string> }>();

    const getSeed = (fileId: number) => {
      let seed = seeds.get(fileId);
      if (!seed) {
        seed = { score: 0, reasons: new Set<string>(), matchedTokens: new Set<string>() };
        seeds.set(fileId, seed);
      }
      return seed;
    };

    const ftsQuery = queryTokens.map((token) => `"${token.replace(/"/g, '""')}"`).join(" OR ");
    if (ftsQuery) {
      try {
        const ftsRows = this.stmts.ftsMatch.all(ftsQuery, candidateLimit) as Array<{
          rowid: number;
          rank: number;
        }>;
        for (const row of ftsRows) {
          const symRow = this.stmts.symbolSeedInfoById.get(row.rowid) as
            | { fileId: number; name: string; signature: string; docComment: string | null }
            | undefined;
          if (!symRow) continue;
          const seed = getSeed(symRow.fileId);
          seed.score += seed.reasons.has("seed-fts") ? 12 : 70;
          seed.reasons.add("seed-fts");
          const haystack = normalizeText(
            `${symRow.name} ${symRow.signature} ${symRow.docComment ?? ""}`
          );
          for (const token of queryTokens) {
            if (haystack.includes(token)) {
              seed.matchedTokens.add(token);
            }
          }
        }
      } catch {
        // Fall through
      }
    }

    if (dense && dense.length > 0) {
      // Mirror seed-fts: first dense hit per file is a strong seed, later
      // hits in the same file add a little. `dense` is already rank-ordered.
      const ordered = [...dense].sort((a, b) => a.rank - b.rank);
      for (const hit of ordered) {
        const seed = getSeed(hit.fileId);
        seed.score += seed.reasons.has("seed-dense") ? 12 : 70;
        seed.reasons.add("seed-dense");
      }
    }

    for (const token of queryTokens) {
      const pathRows = this.stmts.fileIdsByRelPathLike.all(`%${token}%`) as Array<{ id: number }>;
      for (const row of pathRows) {
        const seed = getSeed(row.id);
        seed.score += 28;
        seed.reasons.add("seed-path");
        seed.matchedTokens.add(token);
      }
    }

    for (const token of queryTokens) {
      const impRows = this.stmts.fileIdsByImportLike.all(`%${token}%`, `%${token}%`) as Array<{ fileId: number }>;
      for (const row of impRows) {
        const seed = getSeed(row.fileId);
        seed.score += 20;
        seed.reasons.add("seed-import");
        seed.matchedTokens.add(token);
      }
    }

    if (seeds.size === 0) {
      return this.getAllFiles(false).map((file) => ({
        file,
        seedScore: 0,
        reasons: [],
        matchedTokens: [],
      }));
    }

    const results: QueryCandidate[] = [];
    for (const [id, seed] of seeds) {
      const row = this.stmts.getFileById.get(id) as FileRow | undefined;
      if (!row) continue;
      results.push({
        // Query ranking uses symbols and imports, never the often much larger
        // reference list. Avoiding that read matters on large C++ projects.
        file: this.reconstructFile(row, false),
        seedScore: seed.score,
        reasons: Array.from(seed.reasons),
        matchedTokens: Array.from(seed.matchedTokens),
      });
    }

    results.sort((a, b) => {
      if (b.seedScore !== a.seedScore) return b.seedScore - a.seedScore;
      return compareCodePoints(a.file.relativePath, b.file.relativePath);
    });

    return results;
  }

  searchFilesDetailed(
    query: string,
    options: {
      exact?: boolean;
      from?: string;
    } = {}
  ): FileCandidate[] {
    // Pre-filter by path LIKE, then score in JS
    const lowerQuery = normalizePath(query);
    const fileRows = this.stmts.filesLikeRelPath.all(`%${lowerQuery}%`) as FileRow[];

    // Also try token-based matching for broader coverage
    const tokens = pathQueryTokens(query);
    const fileIds = new Set(fileRows.map((r) => r.id));
    for (const token of tokens) {
      const rows = this.db.prepare(
        "SELECT * FROM files WHERE relativePath LIKE ? COLLATE NOCASE"
      ).all(`%${token}%`) as FileRow[];
      for (const row of rows) {
        if (!fileIds.has(row.id)) {
          fileRows.push(row);
          fileIds.add(row.id);
        }
      }
    }

    const results: FileCandidate[] = [];
    for (const row of fileRows) {
      const file = this.fileIdentity(row);
      const candidate = scoreFileCandidate(file, query, options.exact ?? false, options.from);
      if (candidate) results.push(candidate);
    }

    // If no SQL results, fall back to full scan (handles edge cases)
    if (results.length === 0 && !options.exact) {
      const allRows = this.stmts.allFiles.all() as FileRow[];
      for (const row of allRows) {
        if (fileIds.has(row.id)) continue;
        const file = this.fileIdentity(row);
        const candidate = scoreFileCandidate(file, query, false, options.from);
        if (candidate) results.push(candidate);
      }
    }

    results.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      if (a.file.relativePath.length !== b.file.relativePath.length) {
        return a.file.relativePath.length - b.file.relativePath.length;
      }
      return compareCodePoints(a.file.relativePath, b.file.relativePath);
    });

    return results;
  }

  findReferencesDetailed(
    symbolName: string,
    options: {
      exact?: boolean;
      from?: string;
    } = {}
  ): {
    definitions: Array<{ file: FileIdentity; symbol: SymbolInfo }>;
    exports: ReferenceCandidate[];
    imports: ReferenceCandidate[];
    usages: ReferenceCandidate[];
    members: ReferenceCandidate[];
  } {
    const exact = options.exact ?? false;
    const definitions: Array<{ file: FileIdentity; symbol: SymbolInfo }> = [];
    const exports: ReferenceCandidate[] = [];
    const imports: ReferenceCandidate[] = [];
    const usages: ReferenceCandidate[] = [];
    const members: ReferenceCandidate[] = [];

    // Pre-filter candidates from SQL
    const lowerName = normalize(symbolName);
    const escapedName = escapeLikePattern(lowerName);
    const likePattern = exact ? escapedName : `%${escapedName}%`;

    // Find definitions from symbols table
    const symRows = (exact
      ? this.stmts.symbolsExactName.all(lowerName, lowerName)
      : this.stmts.symbolsFuzzyName.all(likePattern)) as (SymbolRow & { filePath: string; relativePath: string; fileHash: string; totalTokens: number; lastIndexed: number })[];

    for (const row of symRows) {
      if (!matchesReference(row.name, symbolName, exact)) continue;
      const file = this.fileIdentity(row);
      definitions.push({ file, symbol: symbolRowToInfo(row) });
    }

    // Find references from refs table
    const refRows = (exact
      ? this.stmts.refsExactName.all(lowerName, lowerName)
      : this.stmts.refsFuzzyName.all(likePattern)) as (RefRow & { filePath: string; relativePath: string; fileHash: string; totalTokens: number; lastIndexed: number })[];

    // Also check source field
    const sourceRefRows = (exact
      ? this.stmts.refsExactSource.all(lowerName)
      : this.stmts.refsFuzzySource.all(likePattern)) as typeof refRows;

    const allRefRows = [...refRows];
    const seenRefIds = new Set(refRows.map((r) => r.id));
    for (const row of sourceRefRows) {
      if (!seenRefIds.has(row.id)) allRefRows.push(row);
    }

    for (const row of allRefRows) {
      if (
        !matchesReference(row.name, symbolName, exact) &&
        !(row.source && normalize(row.source).includes(lowerName))
      ) {
        continue;
      }

      const file = this.fileIdentity(row);

      const candidate: ReferenceCandidate = {
        file,
        line: row.line,
        column: row.col,
        kind: row.kind as ReferenceCandidate["kind"],
        name: row.name,
        source: row.source ?? undefined,
        contextSymbol: row.contextSymbol ?? undefined,
        score: referenceScore(
          row.name,
          symbolName,
          options.from,
          file.relativePath,
          exact
        ),
      };

      if (row.kind === "export") exports.push(candidate);
      else if (row.kind === "import") imports.push(candidate);
      else if (row.kind === "member") members.push(candidate);
      else usages.push(candidate);
    }

    const sortReferences = (a: ReferenceCandidate, b: ReferenceCandidate): number => {
      const pathCmp = compareCodePoints(a.file.relativePath, b.file.relativePath);
      if (pathCmp !== 0) return pathCmp;
      if (a.line !== b.line) return a.line - b.line;
      if (a.column !== b.column) return a.column - b.column;
      // Ties used to follow SQL row order (name-matched rows, then source-only rows), which
      // depends on the query plan and on re-indexing. Order by content instead.
      return (
        compareCodePoints(a.kind, b.kind) ||
        compareCodePoints(a.name, b.name) ||
        compareCodePoints(a.source ?? "", b.source ?? "") ||
        compareCodePoints(a.contextSymbol ?? "", b.contextSymbol ?? "")
      );
    };

    definitions.sort((a, b) => {
      const pathCmp = compareCodePoints(a.file.relativePath, b.file.relativePath);
      if (pathCmp !== 0) return pathCmp;
      return a.symbol.lineStart - b.symbol.lineStart;
    });
    exports.sort(sortReferences);
    imports.sort(sortReferences);
    usages.sort(sortReferences);
    members.sort(sortReferences);

    return { definitions, exports, imports, usages, members };
  }

  listDirectory(
    dirPath: string,
    options: { recursive?: boolean } = {}
  ): Array<{
    relativePath: string;
    symbolCount: number;
    totalTokens: number;
    symbols: string[];
    depth: number;
    parsed: boolean;
  }> {
    const absDir = resolve(dirPath);
    const results: Array<{
      relativePath: string;
      symbolCount: number;
      totalTokens: number;
      symbols: string[];
      depth: number;
      parsed: boolean;
    }> = [];

    // Use relative path prefix for SQL filtering
    const relDir = relative(this.projectRoot, absDir).split(sep).join("/");
    const likePattern = relDir ? `${relDir}/%` : "%";
    const fileRows = this.stmts.filesLikeRelPath.all(likePattern) as FileRow[];
    const baseParts = relDir ? relDir.split("/").filter(Boolean).length : 0;

    for (const row of fileRows) {
      const relativeToDir = relative(absDir, row.filePath);
      const isWithinDir =
        relativeToDir !== "" &&
        relativeToDir !== ".." &&
        !relativeToDir.startsWith(`..${sep}`) &&
        !isAbsolute(relativeToDir);

      if (!isWithinDir) continue;

      const fileParts = row.relativePath.split("/").filter(Boolean).length;
      const depth = fileParts - baseParts - 1;

      // Non-recursive: only include immediate children (depth 0)
      if (!options.recursive && depth > 0) continue;

      const symbols = (this.stmts.getSymbolsByFileId.all(row.id) as SymbolRow[]).map((s) =>
        `${s.kind} ${s.name}${s.exported ? " (exported)" : ""}`
      );
      results.push({
        relativePath: row.relativePath,
        symbolCount: symbols.length,
        totalTokens: row.totalTokens,
        symbols,
        depth,
        parsed: row.parsed === 1,
      });
    }

    results.sort((a, b) => compareCodePoints(a.relativePath, b.relativePath));
    return results;
  }

  get projectPath(): string {
    return this.projectRoot;
  }

  get fileCount(): number {
    const row = this.db.prepare("SELECT COUNT(*) as cnt FROM files").get() as { cnt: number };
    return row.cnt;
  }

  get totalSymbols(): number {
    const row = this.db.prepare("SELECT COUNT(*) as cnt FROM symbols").get() as { cnt: number };
    return row.cnt;
  }

  getStatsSummary(): {
    indexedFiles: number;
    totalSymbols: number;
    fullReadTokens: number;
    signatureTokens: number;
    languages: Array<{ extension: string; files: number }>;
    parsedFiles: number;
    rawFiles: number;
    rawFileTokens: number;
  } {
    const totals = this.db.prepare(
      `SELECT
         (SELECT COUNT(*) FROM files) AS indexedFiles,
         (SELECT COUNT(*) FROM symbols) AS totalSymbols,
         COALESCE((SELECT SUM(totalTokens) FROM files), 0) AS fullReadTokens,
         COALESCE((SELECT SUM(signatureTokens) FROM symbols), 0) AS signatureTokens,
         (SELECT COUNT(*) FROM files WHERE parsed = 0) AS rawFiles,
         COALESCE((SELECT SUM(totalTokens) FROM files WHERE parsed = 0), 0) AS rawFileTokens`
    ).get() as {
      indexedFiles: number;
      totalSymbols: number;
      fullReadTokens: number;
      signatureTokens: number;
      rawFiles: number;
      rawFileTokens: number;
    };
    const counts = new Map<string, number>();
    // Languages count parsed files only; raw files are summarized separately.
    for (const row of this.db.prepare("SELECT relativePath FROM files WHERE parsed = 1").all() as Array<{ relativePath: string }>) {
      const name = row.relativePath.split("/").at(-1) ?? row.relativePath;
      const dot = name.lastIndexOf(".");
      const extension = dot >= 0 && dot < name.length - 1 ? name.slice(dot + 1) : "?";
      counts.set(extension, (counts.get(extension) ?? 0) + 1);
    }
    return {
      ...totals,
      parsedFiles: totals.indexedFiles - totals.rawFiles,
      languages: [...counts.entries()]
        .sort((a, b) => b[1] - a[1] || compareCodePoints(a[0], b[0]))
        .map(([extension, files]) => ({ extension, files })),
    };
  }

  // ── Dense embeddings ───────────────────────────────────────────

  private getMeta(key: string): string | null {
    const row = this.db.prepare("SELECT value FROM meta WHERE key = ?").get(key) as
      | { value: string }
      | undefined;
    return row ? row.value : null;
  }

  private setMeta(key: string, value: string): void {
    this.db.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)").run(key, value);
  }

  private currentEmbedModel(): {
    model: string | null;
    dtype: EmbedDtype | null;
    dim: number | null;
  } {
    const model = this.getMeta("embedModel");
    const dtypeRaw = this.getMeta("embedDtype");
    // Indexes created before dtype selection existed contain q8 vectors.
    const dtype = model === null ? null : (dtypeRaw ?? "q8") as EmbedDtype;
    const dimRaw = this.getMeta("embedDim");
    const dim = dimRaw === null ? null : Number(dimRaw);
    return { model, dtype, dim: dim !== null && Number.isFinite(dim) ? dim : null };
  }

  /** Reattach a recreated symbol row to an unchanged cached embedding. */
  private relinkCachedVector(symbolId: number, symbol: SymbolInfo, relativePath: string): void {
    if (this.vectorRelinkConfig === undefined) {
      const { model, dtype, dim } = this.currentEmbedModel();
      // Indexes embedded before embedMaxChars was recorded used the model's
      // configured limit, so fall back to it rather than dropping every link.
      const maxCharsRaw = this.getMeta("embedMaxChars");
      const maxChars = maxCharsRaw !== null
        ? Number(maxCharsRaw)
        : (model !== null ? EMBED_MODELS[model]?.maxChars ?? null : null);
      this.vectorRelinkConfig =
        model !== null && dim !== null && maxChars !== null && Number.isFinite(maxChars)
          ? { model: this.vectorCacheModel(model, dtype ?? "q8"), dim, maxChars }
          : null;
    }
    if (!this.vectorRelinkConfig) return;
    const { model, dim, maxChars } = this.vectorRelinkConfig;

    const text = buildEmbedText(
      {
        kind: symbol.kind,
        name: symbol.name,
        signature: symbol.signature,
        docComment: symbol.docComment ?? null,
        relativePath,
      },
      maxChars
    );
    const textHash = hashText(text);
    const cached = this.stmts.cachedVectorBits.get(model, textHash, dim) as { bits: Buffer } | undefined;
    if (cached) {
      this.stmts.insertSymbolVector.run(symbolId, textHash, cached.bits);
    }
  }

  getEmbeddingStatus(): EmbeddingStatus {
    const { model, dtype, dim } = this.currentEmbedModel();
    const total = this.totalSymbols;
    if (model === null || dim === null) {
      return { model, dtype, dim, embedded: 0, total };
    }
    // symbol_vectors only ever holds rows for the current model/dim
    // (ensureEmbedModel clears it on any switch), so no vector_cache join.
    const row = this.db
      .prepare(
        `SELECT COUNT(*) AS cnt
           FROM symbol_vectors sv
           JOIN symbols s ON s.id = sv.symbolId`
      )
      .get() as { cnt: number };
    return { model, dtype, dim, embedded: row.cnt, total };
  }

  /**
   * Record the active embedding model. Switching model or dimensionality
   * invalidates every symbol->vector mapping (the cached vectors for other
   * models stay on disk but are never read).
   */
  ensureEmbedModel(model: string, dim: number, dtype: EmbedDtype = "q8"): void {
    const current = this.currentEmbedModel();
    if (current.model === model && current.dim === dim && current.dtype === dtype) return;
    this.db.transaction(() => {
      this.db.exec("DELETE FROM symbol_vectors");
      this.setMeta("embedModel", model);
      this.setMeta("embedDtype", dtype);
      this.setMeta("embedDim", String(dim));
    })();
    this.invalidateCaches();
  }

  private vectorCacheModel(model: string, dtype: EmbedDtype): string {
    // Preserve compatibility with q8 cache rows written by older ACE versions.
    return dtype === "q8" ? model : `${model}#dtype=${dtype}`;
  }

  /** Drop every stored vector for a model/dtype pair (used by `embed --force`). */
  clearVectors(model: string, dtype: EmbedDtype = "q8"): void {
    const cacheModel = this.vectorCacheModel(model, dtype);
    this.db.transaction(() => {
      this.db.exec("DELETE FROM symbol_vectors");
      this.db.prepare("DELETE FROM vector_cache WHERE model = ?").run(cacheModel);
    })();
    this.invalidateCaches();
  }

  /** Build an evenly distributed, length-bucketed symbol-text sample for benchmarks. */
  getEmbeddingSample(limit: number, maxChars: number): string[] {
    const rows = this.db
      .prepare(
        `SELECT s.name, s.kind, s.signature, s.docComment, f.relativePath
           FROM symbols s
           JOIN files f ON f.id = s.fileId
          ORDER BY s.id`
      )
      .all() as Array<{
      name: string;
      kind: string;
      signature: string;
      docComment: string | null;
      relativePath: string;
    }>;
    if (rows.length === 0) return [];
    const count = Math.min(Math.max(1, Math.floor(limit)), rows.length);
    const sample = Array.from({ length: count }, (_, index) => {
      const row = rows[Math.floor((index * rows.length) / count)];
      return buildEmbedText(
        {
          kind: row.kind,
          name: row.name,
          signature: row.signature,
          docComment: row.docComment,
          relativePath: row.relativePath,
        },
        maxChars
      );
    });
    return sample.sort((a, b) => a.length - b.length);
  }

  /**
   * Embed every symbol that has no vector yet. Texts already present in
   * vector_cache for this model are mapped without calling the embedder;
   * identical texts within a run are embedded once.
   */
  async embedProject(embedder: Embedder, opts: EmbedProjectOptions = {}): Promise<EmbedProjectResult> {
    const { model, dim } = embedder;
    const dtype = embedder.dtype ?? "q8";
    const requestedBatchSize = opts.batchSize ?? DEFAULT_EMBED_BATCH_SIZE;
    const writeBatchSize = Math.max(1, opts.writeBatchSize ?? DEFAULT_VECTOR_WRITE_BATCH_SIZE);
    const cacheModel = this.vectorCacheModel(model, dtype);
    const timings: EmbedProjectTimings = {
      prepareMs: 0,
      cacheMs: 0,
      tuneMs: 0,
      inferenceMs: 0,
      postProcessMs: 0,
      writeMs: 0,
    };
    const batchTrials: BatchTrial[] = [];
    const prepareStart = performance.now();

    this.ensureEmbedModel(model, dim, dtype);
    this.setMeta("embedMaxChars", String(embedder.maxChars));
    this.vectorRelinkConfig = { model: cacheModel, dim, maxChars: embedder.maxChars };
    if (opts.force) this.clearVectors(model, dtype);

    const pending = this.db
      .prepare(
        `SELECT s.id, s.name, s.kind, s.signature, s.docComment, f.relativePath
           FROM symbols s
           JOIN files f ON f.id = s.fileId
           LEFT JOIN symbol_vectors sv ON sv.symbolId = s.id
          WHERE sv.symbolId IS NULL
          ORDER BY s.id`
      )
      .all() as Array<{
      id: number;
      name: string;
      kind: string;
      signature: string;
      docComment: string | null;
      relativePath: string;
    }>;

    const total = pending.length;
    const report = (done: number) => {
      if (opts.onProgress) opts.onProgress(done, total);
    };
    if (total === 0) {
      report(0);
      timings.prepareMs = performance.now() - prepareStart;
      return {
        embedded: 0,
        reused: 0,
        total,
        batchSize: requestedBatchSize === "auto" ? DEFAULT_EMBED_BATCH_SIZE : requestedBatchSize,
        writeBatchSize,
        batchTrials,
        timings,
      };
    }

    const cacheBits = this.db
      .prepare("SELECT bits FROM vector_cache WHERE model = ? AND textHash = ? AND dim = ?")
      .pluck(true);
    const insertSymbolVector = this.db.prepare(
      "INSERT OR REPLACE INTO symbol_vectors (symbolId, textHash, bits) VALUES (?, ?, ?)"
    );
    const insertCache = this.db.prepare(
      "INSERT OR REPLACE INTO vector_cache (model, textHash, dim, bits, vec) VALUES (?, ?, ?, ?, ?)"
    );

    // Group symbols by text hash so identical texts are embedded once.
    const byHash = new Map<string, { text: string; symbolIds: number[] }>();
    for (const row of pending) {
      const text = buildEmbedText(
        {
          kind: row.kind,
          name: row.name,
          signature: row.signature,
          docComment: row.docComment,
          relativePath: row.relativePath,
        },
        embedder.maxChars
      );
      const hash = hashText(text);
      const group = byHash.get(hash);
      if (group) group.symbolIds.push(row.id);
      else byHash.set(hash, { text, symbolIds: [row.id] });
    }
    timings.prepareMs = performance.now() - prepareStart;

    // Phase 1: everything already in the cache is just a mapping insert.
    let reused = 0;
    let done = 0;
    const toEmbed: Array<{ hash: string; text: string; symbolIds: number[] }> = [];
    const cacheStart = performance.now();
    this.db.transaction(() => {
      for (const [hash, group] of byHash) {
        const bits = cacheBits.get(cacheModel, hash, dim) as Buffer | undefined;
        if (bits) {
          for (const symbolId of group.symbolIds) insertSymbolVector.run(symbolId, hash, bits);
          reused += group.symbolIds.length;
          done += group.symbolIds.length;
        } else {
          toEmbed.push({ hash, text: group.text, symbolIds: group.symbolIds });
        }
      }
    })();
    timings.cacheMs = performance.now() - cacheStart;
    if (reused > 0) this.invalidateCaches();
    report(done);

    // Another process may rewrite a symbol while its text is being embedded, and
    // symbol ids can be reused, so only attach a vector to a symbol whose current
    // text still hashes the same. A skipped symbol stays pending for the next run.
    const currentSymbol = this.db.prepare(
      `SELECT s.name, s.kind, s.signature, s.docComment, f.relativePath
         FROM symbols s
         JOIN files f ON f.id = s.fileId
        WHERE s.id = ?`
    );
    const isCurrent = (symbolId: number, hash: string): boolean => {
      const row = currentSymbol.get(symbolId) as Parameters<typeof buildEmbedText>[0] | undefined;
      return !!row && hashText(buildEmbedText(row, embedder.maxChars)) === hash;
    };

    // Similar-length inputs minimize padding inside each transformer batch.
    toEmbed.sort((a, b) => a.text.length - b.text.length || a.hash.localeCompare(b.hash));

    const metricsBefore = embedder.getMetrics?.() ?? { inferenceMs: 0, postProcessMs: 0 };
    let batchSize =
      requestedBatchSize === "auto"
        ? DEFAULT_EMBED_BATCH_SIZE
        : Math.max(1, Math.floor(requestedBatchSize));

    if (requestedBatchSize === "auto" && toEmbed.length > 0) {
      const tuneStart = performance.now();
      const sampleSize = Math.min(1024, toEmbed.length);
      const sample = Array.from({ length: sampleSize }, (_, index) => {
        const sourceIndex = Math.floor((index * toEmbed.length) / sampleSize);
        return toEmbed[sourceIndex].text;
      });
      const warmupSize = Math.min(8, sample.length);
      if (warmupSize > 0) {
        const warmup = Array.from({ length: warmupSize }, (_, index) =>
          sample[Math.floor((index * sample.length) / warmupSize)]
        );
        await embedder.embedDocs(warmup);
      }

      const candidates = [1, 64, 128, 256].filter((size) => size <= sample.length);
      if (candidates.length === 0) candidates.push(sample.length);
      for (const candidate of candidates) {
        const started = performance.now();
        try {
          for (let offset = 0; offset < sample.length; offset += candidate) {
            await embedder.embedDocs(sample.slice(offset, offset + candidate));
          }
          const elapsedMs = Math.max(0.01, performance.now() - started);
          batchTrials.push({
            batchSize: candidate,
            elapsedMs,
            symbolsPerSecond: (sample.length * 1000) / elapsedMs,
          });
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          batchTrials.push({
            batchSize: candidate,
            elapsedMs: performance.now() - started,
            symbolsPerSecond: 0,
            error: message,
          });
          if (/out of memory|allocation|resource exhausted|E_OUTOFMEMORY/i.test(message)) break;
          throw error;
        }
      }
      const successful = batchTrials.filter((trial) => !trial.error);
      if (successful.length > 0) {
        // Prefer the smallest near-optimal batch: tiny benchmark differences
        // are noisy, while smaller batches use less memory and fail less often.
        batchSize = selectAutoBatchSize(successful) as number;
      }
      timings.tuneMs = performance.now() - tuneStart;
    }

    // Phase 2: infer in length-bucketed batches. Database writes are accumulated
    // independently so GPU batch tuning does not force tiny SQLite transactions.
    let embedded = 0;
    const writeBatch = this.db.transaction(
      (batch: typeof toEmbed, vectors: Float32Array[]) => {
        for (let i = 0; i < batch.length; i++) {
          const entry = batch[i];
          const vec = vectors[i];
          if (!vec || vec.length !== dim) {
            throw new Error(
              `Embedder returned a ${vec ? vec.length : 0}-dim vector; expected ${dim}`
            );
          }
          const bits = bitsToBuffer(quantizeBits(vec));
          insertCache.run(cacheModel, entry.hash, dim, bits, float32ToBuffer(vec));
          // First symbol counts as embedded; duplicates of the same text reuse it.
          let first = true;
          for (const symbolId of entry.symbolIds) {
            if (!isCurrent(symbolId, entry.hash)) continue;
            insertSymbolVector.run(symbolId, entry.hash, bits);
            if (first) embedded++;
            else reused++;
            first = false;
          }
          done += entry.symbolIds.length;
        }
      }
    );

    let pendingWriteEntries: typeof toEmbed = [];
    let pendingWriteVectors: Float32Array[] = [];
    const flushWrites = () => {
      if (pendingWriteEntries.length === 0) return;
      const writeStart = performance.now();
      writeBatch(pendingWriteEntries, pendingWriteVectors);
      this.invalidateCaches();
      timings.writeMs += performance.now() - writeStart;
      pendingWriteEntries = [];
      pendingWriteVectors = [];
      report(done);
    };

    let start = 0;
    while (start < toEmbed.length) {
      const batch = toEmbed.slice(start, start + batchSize);
      let vectors: Float32Array[];
      try {
        vectors = await embedder.embedDocs(batch.map((entry) => entry.text));
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (batchSize > 1 && /out of memory|allocation|resource exhausted|E_OUTOFMEMORY/i.test(message)) {
          batchSize = Math.max(1, Math.floor(batchSize / 2));
          continue;
        }
        throw error;
      }
      if (vectors.length !== batch.length) {
        throw new Error(`Embedder returned ${vectors.length} vectors for ${batch.length} texts`);
      }
      pendingWriteEntries.push(...batch);
      pendingWriteVectors.push(...vectors);
      start += batch.length;
      if (pendingWriteEntries.length >= writeBatchSize) flushWrites();
    }
    flushWrites();

    const metricsAfter = embedder.getMetrics?.() ?? { inferenceMs: 0, postProcessMs: 0 };
    timings.inferenceMs = metricsAfter.inferenceMs - metricsBefore.inferenceMs;
    timings.postProcessMs = metricsAfter.postProcessMs - metricsBefore.postProcessMs;

    return {
      embedded,
      reused,
      total,
      batchSize,
      writeBatchSize,
      batchTrials,
      timings,
    };
  }

  /**
   * Nearest symbols to `queryVec`: a Hamming pre-filter over sign-quantized
   * bits, then exact cosine over the survivors. Vectors are unit-normalized
   * so the dot product is the cosine similarity.
   */
  denseCandidates(queryVec: Float32Array, k: number): DenseCandidate[] {
    if (k <= 0) return [];
    const { model, dtype, dim } = this.currentEmbedModel();
    if (model === null || dim === null) return [];
    if (queryVec.length !== dim) {
      throw new Error(`Query vector is ${queryVec.length}-dim; index is ${dim}-dim`);
    }

    // Pull every sign-bit signature as ONE blob. Materializing 150k separate
    // Buffers through the driver costs ~90 ms; a server-side concat is ~10 ms.
    // The two aggregates are stepped together over the same scan, so the id
    // list is aligned with the bit rows regardless of scan order (an explicit
    // ORDER BY would add two temp B-trees for nothing).
    let packed: { bits: Buffer | null; ids: string | null; n: number };
    const cached = this.densePackedCache;
    if (this.cacheDense && cached && cached.model === model && cached.dim === dim) {
      packed = cached;
    } else {
      packed = this.db
        .prepare(
          `SELECT CAST(group_concat(bits, '') AS BLOB) AS bits,
                  group_concat(symbolId, ',') AS ids,
                  COUNT(*) AS n
             FROM symbol_vectors`
        )
        .get() as { bits: Buffer | null; ids: string | null; n: number };
      if (this.cacheDense && packed.bits && packed.ids) {
        this.densePackedCache = { model, dim, bits: packed.bits, ids: packed.ids, n: packed.n };
      }
    }
    const n = packed.n;
    if (n === 0 || !packed.bits || !packed.ids) return [];

    const qbits = quantizeBits(queryVec);
    const words = qbits.length;
    if (packed.bits.byteLength !== n * words * 4) {
      throw new Error("symbol_vectors bit width does not match the index dim; re-run embed");
    }

    // Aligned copy so we can walk the blob as 32-bit words.
    const all = new Uint32Array(n * words);
    new Uint8Array(all.buffer).set(packed.bits);

    const symbolIds = parseIdList(packed.ids, n);

    // Hamming distance per row, plus a histogram so the top-N cutoff is
    // found in O(n + dim) without sorting every row.
    const dist = new Uint16Array(n);
    const hist = new Int32Array(dim + 2);
    for (let i = 0, base = 0; i < n; i++, base += words) {
      let d = 0;
      for (let w = 0; w < words; w++) d += popcount32((all[base + w] ^ qbits[w]) >>> 0);
      dist[i] = d;
      hist[d]++;
    }

    const shortlist = Math.min(n, Math.max(4 * k, 200));
    let cutoff = 0;
    let seen = 0;
    while (cutoff < hist.length && seen + hist[cutoff] < shortlist) {
      seen += hist[cutoff];
      cutoff++;
    }
    // Rows with dist < cutoff all survive; rows at exactly `cutoff` fill the rest.
    let slotsAtCutoff = shortlist - seen;
    const survivors: number[] = [];
    for (let i = 0; i < n && survivors.length < shortlist; i++) {
      const d = dist[i];
      if (d < cutoff) survivors.push(symbolIds[i]);
      else if (d === cutoff && slotsAtCutoff > 0) {
        survivors.push(symbolIds[i]);
        slotsAtCutoff--;
      }
    }

    // Exact cosine over the survivors only: fetch fileId + full vector, chunked
    // to stay under SQLite's bound-parameter limit.
    const scored: Array<{ symbolId: number; fileId: number; similarity: number }> = [];
    for (let start = 0; start < survivors.length; start += SQL_IN_CHUNK) {
      const chunk = survivors.slice(start, start + SQL_IN_CHUNK);
      const placeholders = chunk.map(() => "?").join(",");
      const vecRows = this.db
        .prepare(
          `SELECT sv.symbolId, s.fileId, vc.vec
             FROM symbol_vectors sv
             JOIN symbols s ON s.id = sv.symbolId
             JOIN vector_cache vc ON vc.model = ? AND vc.dim = ? AND vc.textHash = sv.textHash
            WHERE sv.symbolId IN (${placeholders})`
        )
        .raw(true)
        .all(this.vectorCacheModel(model, dtype ?? "q8"), dim, ...chunk) as Array<[number, number, Buffer]>;
      for (const [symbolId, fileId, vec] of vecRows) {
        scored.push({ symbolId, fileId, similarity: dot(queryVec, bufferToFloat32(vec)) });
      }
    }
    scored.sort((a, b) => {
      if (b.similarity !== a.similarity) return b.similarity - a.similarity;
      return a.symbolId - b.symbolId;
    });

    return scored.slice(0, k).map((entry, index) => ({ ...entry, rank: index + 1 }));
  }

  // ── Lifecycle ───────────────────────────────────────────────────

  /** Update per-request output settings while this root's serialized lease is held. */
  configureRequest(options: IndexStoreRequestOptions): void {
    this.requestOptions = { ...this.requestOptions, ...options };
  }

  /** SQLite generation for commits made by other connections. */
  get dataVersion(): number {
    return this.db.pragma("data_version", { simple: true }) as number;
  }

  /** Drop all state derived from database contents after an external or local write. */
  invalidateCaches(): void {
    this.densePackedCache = null;
    this.vectorRelinkConfig = undefined;
  }

  get indexPath(): string {
    return this.dbPath;
  }

  get cachePath(): string {
    return this.dbPath;
  }

  /**
   * Read and index one coherent source snapshot. The returned source is the
   * exact string whose hash and symbol ranges were stored, so inspect can
   * render it without a second, potentially racing read.
   */
  async validateFile(filePath: string): Promise<{ source: string; indexed: boolean }> {
    const absPath = this.canonicalFilePath(filePath);
    if (IndexStore.cFamilyExtensions.includes(getExtension(absPath))) {
      // Project-defined macros can affect any C/C++ parse.
      await this.indexProject();
    }

    for (let attempt = 0; attempt < 3; attempt++) {
      const before = await stat(absPath);
      const source = await readFile(absPath, "utf-8");
      const after = await stat(absPath);
      if (
        before.mtimeMs !== after.mtimeMs ||
        before.size !== after.size ||
        before.ino !== after.ino
      ) {
        continue;
      }
      const indexed = await this.indexFileContent(
        absPath,
        { mtimeMs: after.mtimeMs, size: after.size },
        source
      );
      return { source, indexed };
    }
    throw new Error(`File changed repeatedly while reading: ${absPath}`);
  }

  async init(options: { filePath?: string } = {}): Promise<{ indexed: number; cached: number; elapsed: number }> {
    const start = Date.now();
    const cachedCount = this.fileCount;
    if (options.filePath) {
      const result = await this.validateFile(options.filePath);
      return {
        indexed: result.indexed ? 1 : 0,
        cached: cachedCount,
        elapsed: Date.now() - start,
      };
    }
    const { indexed } = await this.indexProject();

    return {
      indexed,
      cached: cachedCount,
      elapsed: Date.now() - start,
    };
  }

  close(): void {
    this.db.close();
  }
}
