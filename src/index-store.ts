import Database from "better-sqlite3";
import { unlinkSync } from "fs";
import { readFile, stat } from "fs/promises";
import { resolve, relative, isAbsolute, sep } from "path";
import { glob } from "glob";
import type { FileIndex, SymbolInfo, SymbolKind, ImportInfo, ReferenceInfo } from "./types.js";
import type { FileCandidate, QueryCandidate, ReferenceCandidate, SearchCandidate } from "./contracts.js";
import { hashContent, estimateTokens, getExtension } from "./util.js";
import { parseFile, supportedExtensions } from "./parser.js";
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

const CACHE_VERSION = 7;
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
  size         INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_files_relPath ON files(relativePath);

CREATE TABLE IF NOT EXISTS symbols (
  id              INTEGER PRIMARY KEY,
  fileId          INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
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

CREATE TABLE IF NOT EXISTS imports (
  id     INTEGER PRIMARY KEY,
  fileId INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  source TEXT NOT NULL,
  names  TEXT NOT NULL DEFAULT '[]',
  line   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_imp_fileId ON imports(fileId);

CREATE TABLE IF NOT EXISTS refs (
  id            INTEGER PRIMARY KEY,
  fileId        INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  kind          TEXT NOT NULL,
  name          TEXT NOT NULL,
  line          INTEGER NOT NULL,
  col           INTEGER NOT NULL,
  source        TEXT,
  contextSymbol TEXT
);
CREATE INDEX IF NOT EXISTS idx_ref_fileId ON refs(fileId);
CREATE INDEX IF NOT EXISTS idx_ref_name ON refs(name COLLATE NOCASE);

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
  const signature = normalize(symbol.signature);
  const doc = normalize(symbol.docComment ?? "");
  const path = normalize(file.relativePath);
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
    const signatureHits = queryTokens.filter((token) => signature.includes(token));
    const docHits = queryTokens.filter((token) => doc.includes(token));
    const pathHits = queryTokens.filter((token) => path.includes(token));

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
  file: FileIndex,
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

function symbolRowToInfo(row: SymbolRow): SymbolInfo {
  return {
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
    refsLikeName: Database.Statement;
    symbolsLikeName: Database.Statement;
    fileIdBySymbolId: Database.Statement;
    fileIdsBySymbolNameLike: Database.Statement;
    fileIdsByRelPathLike: Database.Statement;
    symbolSeedInfoById: Database.Statement;
    fileIdsByImportLike: Database.Statement;
  };

  constructor(projectRoot: string) {
    this.projectRoot = resolve(projectRoot);
    const dbPath = resolve(this.projectRoot, ".ace-index.db");
    try {
      this.db = new Database(dbPath);
    } catch {
      // Corrupt or non-SQLite file — delete and recreate
      try { unlinkSync(dbPath); } catch { /* ignore */ }
      this.db = new Database(dbPath);
    }
    this.db.pragma("journal_mode = WAL");
    this.db.pragma("foreign_keys = ON");
    this.ensureSchema();
    this.prepareStatements();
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
      return;
    }

    // Version mismatch or fresh DB — recreate schema
    this.db.exec(`
      DROP TABLE IF EXISTS symbols_fts;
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
  }

  private prepareStatements(): void {
    this.stmts = {
      getFileByPath: this.db.prepare("SELECT * FROM files WHERE filePath = ?"),
      getFileById: this.db.prepare("SELECT * FROM files WHERE id = ?"),
      getSymbolsByFileId: this.db.prepare("SELECT * FROM symbols WHERE fileId = ?"),
      getImportsByFileId: this.db.prepare("SELECT * FROM imports WHERE fileId = ?"),
      getRefsByFileId: this.db.prepare("SELECT * FROM refs WHERE fileId = ?"),
      insertFile: this.db.prepare(
        "INSERT INTO files (filePath, relativePath, fileHash, totalTokens, lastIndexed, mtimeMs, size) VALUES (?, ?, ?, ?, ?, ?, ?)"
      ),
      updateFileTouch: this.db.prepare(
        "UPDATE files SET lastIndexed = ?, mtimeMs = ?, size = ? WHERE id = ?"
      ),
      insertSymbol: this.db.prepare(
        "INSERT INTO symbols (fileId, name, kind, lineStart, lineEnd, docComment, signature, tokens, signatureTokens, children, exported, parent) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
      ),
      insertImport: this.db.prepare(
        "INSERT INTO imports (fileId, source, names, line) VALUES (?, ?, ?, ?)"
      ),
      insertRef: this.db.prepare(
        "INSERT INTO refs (fileId, kind, name, line, col, source, contextSymbol) VALUES (?, ?, ?, ?, ?, ?, ?)"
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
      // Two patterns: the query itself, and `%::query` so C++-style qualified
      // names (`Widget::mount`) match a bare `mount` in exact mode.
      refsLikeName: this.db.prepare("SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.name LIKE ? ESCAPE '\\' COLLATE NOCASE OR r.name LIKE ? ESCAPE '\\' COLLATE NOCASE"),
      symbolsLikeName: this.db.prepare("SELECT s.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM symbols s JOIN files f ON s.fileId = f.id WHERE s.name LIKE ? ESCAPE '\\' COLLATE NOCASE OR s.name LIKE ? ESCAPE '\\' COLLATE NOCASE"),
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

  private reconstructFile(row: FileRow): FileIndex {
    const symbols = (this.stmts.getSymbolsByFileId.all(row.id) as SymbolRow[]).map(symbolRowToInfo);
    const imports = (this.stmts.getImportsByFileId.all(row.id) as ImportRow[]).map(importRowToInfo);
    const references = (this.stmts.getRefsByFileId.all(row.id) as RefRow[]).map(refRowToInfo);

    return {
      filePath: row.filePath,
      relativePath: row.relativePath,
      fileHash: row.fileHash,
      totalTokens: row.totalTokens,
      symbols,
      imports,
      references,
      lastIndexed: row.lastIndexed,
    };
  }

  // ── Indexing ───────────────────────────────────────────────────

  private static readonly globIgnore = [
    "**/node_modules/**",
    "**/dist/**",
    "**/build/**",
    "**/.git/**",
    "**/vendor/**",
    "**/__pycache__/**",
    "**/target/**",
    "**/venv/**",
    "**/.venv/**",
  ];

  private static readonly cFamilyExtensions = ["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"];

  private macroRules: MacroRule[] | null = null;

  // C/C++ macro rules = explicit `.ace.json` ignoreMacros + macros the
  // project itself defines as empty/identity. Computed once per store; a
  // changed rule set invalidates every cached file because it changes how
  // sources parse.
  private async ensureMacroRules(): Promise<MacroRule[]> {
    if (this.macroRules) return this.macroRules;

    const configured = loadMacroConfig(this.projectRoot);
    const seeded: MacroRule[] = [];
    const headerPaths = await glob(
      IndexStore.cFamilyExtensions.map((e) => `**/*.${e}`),
      { cwd: this.projectRoot, ignore: IndexStore.globIgnore, absolute: true }
    );
    for (const filePath of headerPaths) {
      try {
        const content = await readFile(filePath, "utf-8");
        if (content.includes("#define")) seeded.push(...seedMacroRules(content));
      } catch {
        // unreadable file: skip
      }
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
    }

    return this.macroRules;
  }

  getMacroRules(): MacroRule[] {
    return this.macroRules ?? [];
  }

  async indexProject(): Promise<{ indexed: number; skipped: number; removed: number }> {
    const exts = supportedExtensions();
    const patterns = exts.map((e) => `**/*.${e}`);

    const paths = await glob(patterns, {
      cwd: this.projectRoot,
      ignore: IndexStore.globIgnore,
      absolute: true,
    });

    const currentPaths = new Set(paths.map((filePath) => resolve(filePath)));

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

    let indexed = 0;
    let skipped = 0;

    for (const filePath of paths) {
      try {
        const updated = await this.indexFile(filePath);
        if (updated) indexed++;
        else skipped++;
      } catch {
        skipped++;
      }
    }

    return { indexed, skipped, removed };
  }

  async rebuildProject(): Promise<{ indexed: number; skipped: number; removed: number }> {
    this.db.exec("DELETE FROM files");
    return this.indexProject();
  }

  async indexFile(filePath: string): Promise<boolean> {
    const absPath = resolve(filePath);

    // Must run before the cache lookup: a changed rule set clears the cache.
    const macroRules = await this.ensureMacroRules();

    const existing = this.stmts.getFileByPath.get(absPath) as FileRow | undefined;
    let fileStat;
    try {
      fileStat = await stat(absPath);
    } catch {
      if (existing) {
        this.stmts.deleteFileById.run(existing.id);
      }
      return false;
    }

    if (existing && existing.mtimeMs === fileStat.mtimeMs && existing.size === fileStat.size) {
      return false;
    }

    const content = await readFile(absPath, "utf-8");
    const hash = hashContent(content);

    if (existing && existing.fileHash === hash) {
      this.stmts.updateFileTouch.run(Date.now(), fileStat.mtimeMs, fileStat.size, existing.id);
      return false;
    }

    const parsed = await parseFile(content, absPath, { macroRules });
    if (!parsed) {
      if (existing) {
        this.stmts.deleteFileById.run(existing.id);
      }
      return false;
    }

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
        fileStat.size
      );
      const fileId = result.lastInsertRowid;

      for (const sym of parsed.symbols) {
        this.stmts.insertSymbol.run(
          fileId,
          sym.name,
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
      }

      for (const imp of parsed.imports) {
        this.stmts.insertImport.run(fileId, imp.source, JSON.stringify(imp.names), imp.line);
      }

      for (const ref of parsed.references) {
        this.stmts.insertRef.run(
          fileId,
          ref.kind,
          ref.name,
          ref.line,
          ref.column,
          ref.source ?? null,
          ref.contextSymbol ?? null
        );
      }
    });
    insertAll();

    return true;
  }

  // ── Queries ────────────────────────────────────────────────────

  getFile(filePath: string): FileIndex | undefined {
    const abs = resolve(filePath);
    const row = this.stmts.getFileByPath.get(abs) as FileRow | undefined;
    if (!row) return undefined;
    return this.reconstructFile(row);
  }

  getAllFiles(): FileIndex[] {
    const fileRows = this.stmts.allFiles.all() as FileRow[];
    if (fileRows.length === 0) return [];

    // Batch-load all child rows and group by fileId for efficiency
    const allSymbols = this.stmts.allSymbolsGrouped.all() as SymbolRow[];
    const allImports = this.stmts.allImportsGrouped.all() as ImportRow[];
    const allRefs = this.stmts.allRefsGrouped.all() as RefRow[];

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
      references: refsByFile.get(row.id) ?? [],
      lastIndexed: row.lastIndexed,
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
      const pathCmp = a.file.relativePath.localeCompare(b.file.relativePath);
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
      return this.getAllFiles();
    }

    // Reconstruct FileIndex objects for candidates
    const results: FileIndex[] = [];
    for (const id of fileIds) {
      const row = this.stmts.getFileById.get(id) as FileRow | undefined;
      if (row) results.push(this.reconstructFile(row));
    }
    return results;
  }

  /**
   * Get candidate files narrowed by FTS5 for query command.
   */
  queryCandidates(query: string, max: number): QueryCandidate[] {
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
      return this.getAllFiles().map((file) => ({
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
        file: this.reconstructFile(row),
        seedScore: seed.score,
        reasons: Array.from(seed.reasons),
        matchedTokens: Array.from(seed.matchedTokens),
      });
    }

    results.sort((a, b) => {
      if (b.seedScore !== a.seedScore) return b.seedScore - a.seedScore;
      return a.file.relativePath.localeCompare(b.file.relativePath);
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
      const file = this.reconstructFile(row);
      const candidate = scoreFileCandidate(file, query, options.exact ?? false, options.from);
      if (candidate) results.push(candidate);
    }

    // If no SQL results, fall back to full scan (handles edge cases)
    if (results.length === 0 && !options.exact) {
      const allRows = this.stmts.allFiles.all() as FileRow[];
      for (const row of allRows) {
        if (fileIds.has(row.id)) continue;
        const file = this.reconstructFile(row);
        const candidate = scoreFileCandidate(file, query, false, options.from);
        if (candidate) results.push(candidate);
      }
    }

    results.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      if (a.file.relativePath.length !== b.file.relativePath.length) {
        return a.file.relativePath.length - b.file.relativePath.length;
      }
      return a.file.relativePath.localeCompare(b.file.relativePath);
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
    definitions: Array<{ file: FileIndex; symbol: SymbolInfo }>;
    exports: ReferenceCandidate[];
    imports: ReferenceCandidate[];
    usages: ReferenceCandidate[];
    members: ReferenceCandidate[];
  } {
    const exact = options.exact ?? false;
    const definitions: Array<{ file: FileIndex; symbol: SymbolInfo }> = [];
    const exports: ReferenceCandidate[] = [];
    const imports: ReferenceCandidate[] = [];
    const usages: ReferenceCandidate[] = [];
    const members: ReferenceCandidate[] = [];

    // Pre-filter candidates from SQL
    const lowerName = normalize(symbolName);
    const escapedName = escapeLikePattern(lowerName);
    const likePattern = exact ? escapedName : `%${escapedName}%`;
    const qualifiedPattern = exact ? `%::${escapedName}` : likePattern;

    // Find definitions from symbols table
    const symRows = this.stmts.symbolsLikeName.all(likePattern, qualifiedPattern) as (SymbolRow & { filePath: string; relativePath: string; fileHash: string; totalTokens: number; lastIndexed: number })[];
    const fileCache = new Map<string, FileIndex>();

    for (const row of symRows) {
      if (!matchesReference(row.name, symbolName, exact)) continue;
      let file = fileCache.get(row.filePath);
      if (!file) {
        file = this.getFile(row.filePath);
        if (!file) continue;
        fileCache.set(row.filePath, file);
      }
      const symbol = file.symbols.find((s) => s.name === row.name && s.lineStart === row.lineStart);
      if (symbol) definitions.push({ file, symbol });
    }

    // Find references from refs table
    const refRows = this.stmts.refsLikeName.all(likePattern, qualifiedPattern) as (RefRow & { filePath: string; relativePath: string; fileHash: string; totalTokens: number; lastIndexed: number })[];

    // Also check source field
    const sourceRefRows = this.db.prepare(
      "SELECT r.*, f.filePath, f.relativePath, f.fileHash, f.totalTokens, f.lastIndexed FROM refs r JOIN files f ON r.fileId = f.id WHERE r.source LIKE ? ESCAPE '\\' COLLATE NOCASE"
    ).all(likePattern) as typeof refRows;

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

      let file = fileCache.get(row.filePath);
      if (!file) {
        file = this.getFile(row.filePath);
        if (!file) continue;
        fileCache.set(row.filePath, file);
      }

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
      const pathCmp = a.file.relativePath.localeCompare(b.file.relativePath);
      if (pathCmp !== 0) return pathCmp;
      if (a.line !== b.line) return a.line - b.line;
      return a.column - b.column;
    };

    definitions.sort((a, b) => {
      const pathCmp = a.file.relativePath.localeCompare(b.file.relativePath);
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
  }> {
    const absDir = resolve(dirPath);
    const results: Array<{
      relativePath: string;
      symbolCount: number;
      totalTokens: number;
      symbols: string[];
      depth: number;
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
      });
    }

    results.sort((a, b) => a.relativePath.localeCompare(b.relativePath));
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

  // ── Lifecycle ───────────────────────────────────────────────────

  get cachePath(): string {
    return resolve(this.projectRoot, ".ace-index.db");
  }

  async init(): Promise<{ indexed: number; cached: number; elapsed: number }> {
    const start = Date.now();
    const cachedCount = this.fileCount;
    const { indexed, removed } = await this.indexProject();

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
