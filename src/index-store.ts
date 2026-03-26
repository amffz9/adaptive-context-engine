import { readFile, stat } from "fs/promises";
import { resolve, relative, isAbsolute, sep } from "path";
import { glob } from "glob";
import type { FileIndex, SymbolInfo, SymbolKind } from "./types.js";
import type { FileCandidate, ReferenceCandidate, SearchCandidate } from "./contracts.js";
import { hashContent, estimateTokens, getExtension } from "./util.js";
import { parseFile, supportedExtensions } from "./parser.js";

const CACHE_VERSION = 3;
const extensionTokens = new Set(supportedExtensions().map((extension) => extension.toLowerCase()));

function normalize(text: string): string {
  return text.toLowerCase();
}

function lastQualifiedSegment(text: string): string {
  const parts = text.split(/[.\\]/).filter(Boolean);
  return parts.at(-1) ?? text;
}

function tokenize(text: string): string[] {
  return text
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9$]+/)
    .map((part) => part.trim().toLowerCase())
    .filter(Boolean);
}

function normalizePath(text: string): string {
  return normalize(text).replace(/\\/g, "/");
}

function lastPathSegment(text: string): string {
  const parts = normalizePath(text).split("/").filter(Boolean);
  return parts.at(-1) ?? normalizePath(text);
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
  if (!a || !b) return 0;

  const aParts = a.split(/[\\/]+/).filter(Boolean);
  const bParts = b.split(/[\\/]+/).filter(Boolean);
  let count = 0;

  while (count < aParts.length && count < bParts.length && aParts[count] === bParts[count]) {
    count++;
  }

  return count;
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

  if (matchesExactName(symbol.name, query)) {
    score += 1000;
    reasons.push(name === lowerQuery ? "exact-name" : "exact-qualified-segment");
  } else if (exact) {
    return null;
  } else if (name.startsWith(lowerQuery) || qualified.startsWith(lowerQuery)) {
    score += 900;
    reasons.push("prefix-name");
  } else if (name.includes(lowerQuery) || qualified.includes(lowerQuery)) {
    score += 800;
    reasons.push("substring-name");
  }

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

export class IndexStore {
  private files = new Map<string, FileIndex>();
  private projectRoot: string;

  constructor(projectRoot: string) {
    this.projectRoot = resolve(projectRoot);
  }

  // ── Indexing ───────────────────────────────────────────────────

  async indexProject(): Promise<{ indexed: number; skipped: number; removed: number }> {
    const exts = supportedExtensions();
    const patterns = exts.map((e) => `**/*.${e}`);

    const paths = await glob(patterns, {
      cwd: this.projectRoot,
      ignore: [
        "**/node_modules/**",
        "**/dist/**",
        "**/build/**",
        "**/.git/**",
        "**/vendor/**",
        "**/__pycache__/**",
        "**/target/**", // Rust
        "**/venv/**",
        "**/.venv/**",
      ],
      absolute: true,
    });

    const currentPaths = new Set(paths.map((filePath) => resolve(filePath)));
    let removed = 0;
    for (const filePath of this.files.keys()) {
      if (!currentPaths.has(filePath)) {
        this.files.delete(filePath);
        removed++;
      }
    }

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
    this.files.clear();
    return this.indexProject();
  }

  async indexFile(filePath: string): Promise<boolean> {
    const absPath = resolve(filePath);

    // Check if re-index is needed
    const existing = this.files.get(absPath);
    let fileStat;
    try {
      fileStat = await stat(absPath);
    } catch {
      // File deleted — remove from index
      this.files.delete(absPath);
      return false;
    }

    if (existing && existing.lastIndexed > fileStat.mtimeMs) {
      return false; // already up to date
    }

    const content = await readFile(absPath, "utf-8");
    const hash = hashContent(content);

    // Skip re-parse if content unchanged
    if (existing && existing.fileHash === hash) {
      existing.lastIndexed = Date.now();
      return false;
    }

    const parsed = await parseFile(content, absPath);
    if (!parsed) return false;

    const index: FileIndex = {
      filePath: absPath,
      relativePath: relative(this.projectRoot, absPath),
      fileHash: hash,
      totalTokens: estimateTokens(content),
      symbols: parsed.symbols,
      imports: parsed.imports,
      references: parsed.references,
      lastIndexed: Date.now(),
    };

    this.files.set(absPath, index);
    return true;
  }

  // ── Queries ────────────────────────────────────────────────────

  getFile(filePath: string): FileIndex | undefined {
    const abs = resolve(filePath);
    return this.files.get(abs);
  }

  getAllFiles(): FileIndex[] {
    return Array.from(this.files.values());
  }

  /**
   * Find all symbols matching a name (or pattern) across the project.
   */
  findSymbol(name: string): Array<{ file: FileIndex; symbol: SymbolInfo }> {
    const results: Array<{ file: FileIndex; symbol: SymbolInfo }> = [];
    const lowerName = name.toLowerCase();

    for (const file of this.files.values()) {
      for (const sym of file.symbols) {
        if (sym.name.toLowerCase() === lowerName) {
          results.push({ file, symbol: sym });
        }
      }
    }
    return results;
  }

  /**
   * Search symbols by substring match.
   */
  searchSymbols(
    query: string,
    kindFilter?: SymbolKind[]
  ): Array<{ file: FileIndex; symbol: SymbolInfo }> {
    return this.searchSymbolsDetailed(query, { kindFilter }).map(({ file, symbol }) => ({
      file,
      symbol,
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
    const results: SearchCandidate[] = [];

    for (const file of this.files.values()) {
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

  searchFilesDetailed(
    query: string,
    options: {
      exact?: boolean;
      from?: string;
    } = {}
  ): FileCandidate[] {
    const results: FileCandidate[] = [];

    for (const file of this.files.values()) {
      const candidate = scoreFileCandidate(
        file,
        query,
        options.exact ?? false,
        options.from
      );
      if (candidate) {
        results.push(candidate);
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

  /**
   * Find files that import a given module path or symbol.
   */
  findReferences(
    symbolName: string
  ): Array<{ file: FileIndex; importInfo?: { source: string; line: number }; symbol?: SymbolInfo }> {
    const detailed = this.findReferencesDetailed(symbolName);
    return [
      ...detailed.imports.map(({ file, line, source }) => ({
        file,
        importInfo: { source: source ?? "", line },
      })),
      ...detailed.usages.map(({ file, contextSymbol }) => {
        const symbol = contextSymbol
          ? file.symbols.find((candidate) => candidate.name === contextSymbol)
          : undefined;
        return { file, symbol };
      }),
    ];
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
  } {
    const exact = options.exact ?? false;
    const definitions: Array<{ file: FileIndex; symbol: SymbolInfo }> = [];
    const exports: ReferenceCandidate[] = [];
    const imports: ReferenceCandidate[] = [];
    const usages: ReferenceCandidate[] = [];

    for (const file of this.files.values()) {
      for (const symbol of file.symbols) {
        if (matchesReference(symbol.name, symbolName, exact)) {
          definitions.push({ file, symbol });
        }
      }

      for (const reference of file.references) {
        if (
          !matchesReference(reference.name, symbolName, exact) &&
          !(reference.source && normalize(reference.source).includes(normalize(symbolName)))
        ) {
          continue;
        }

        const candidate: ReferenceCandidate = {
          file,
          line: reference.line,
          column: reference.column,
          kind: reference.kind,
          name: reference.name,
          source: reference.source,
          contextSymbol: reference.contextSymbol,
          score: referenceScore(
            reference.name,
            symbolName,
            options.from,
            file.relativePath,
            exact
          ),
        };

        if (reference.kind === "export") exports.push(candidate);
        else if (reference.kind === "import") imports.push(candidate);
        else usages.push(candidate);
      }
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

    return { definitions, exports, imports, usages };
  }

  /**
   * List files in a directory path with symbol counts.
   */
  listDirectory(dirPath: string): Array<{
    relativePath: string;
    symbolCount: number;
    totalTokens: number;
    symbols: string[];
  }> {
    const absDir = resolve(dirPath);
    const results: Array<{
      relativePath: string;
      symbolCount: number;
      totalTokens: number;
      symbols: string[];
    }> = [];

    for (const file of this.files.values()) {
      const relativeToDir = relative(absDir, file.filePath);
      const isWithinDir =
        relativeToDir !== "" &&
        relativeToDir !== ".." &&
        !relativeToDir.startsWith(`..${sep}`) &&
        !isAbsolute(relativeToDir);

      if (isWithinDir) {
        results.push({
          relativePath: file.relativePath,
          symbolCount: file.symbols.length,
          totalTokens: file.totalTokens,
          symbols: file.symbols.map(
            (s) => `${s.kind} ${s.name}${s.exported ? " (exported)" : ""}`
          ),
        });
      }
    }

    results.sort((a, b) => a.relativePath.localeCompare(b.relativePath));
    return results;
  }

  get projectPath(): string {
    return this.projectRoot;
  }

  get fileCount(): number {
    return this.files.size;
  }

  get totalSymbols(): number {
    let count = 0;
    for (const f of this.files.values()) count += f.symbols.length;
    return count;
  }

  // ── Disk cache ──────────────────────────────────────────────────

  private get cachePath(): string {
    return resolve(this.projectRoot, ".ace-index.json");
  }

  /** Save index to disk for fast warm starts. */
  async saveToDisk(): Promise<void> {
    const { writeFile } = await import("fs/promises");
    const data = {
      version: CACHE_VERSION,
      projectRoot: this.projectRoot,
      savedAt: Date.now(),
      files: Array.from(this.files.entries()),
    };
    await writeFile(this.cachePath, JSON.stringify(data), "utf-8");
  }

  /** Load index from disk. Returns true if cache was valid. */
  async loadFromDisk(): Promise<boolean> {
    const { readFile: rf } = await import("fs/promises");
    try {
      const raw = await rf(this.cachePath, "utf-8");
      const data = JSON.parse(raw);
      if (data.version !== CACHE_VERSION) return false;

      this.files = new Map(data.files);
      return true;
    } catch {
      return false;
    }
  }

  /**
   * Smart init: load from disk cache, then incrementally update
   * only files that have changed (by mtime). Much faster than full reindex.
   */
  async initWithCache(): Promise<{ indexed: number; cached: number; elapsed: number }> {
    const start = Date.now();
    const hadCache = await this.loadFromDisk();
    const cachedCount = hadCache ? this.files.size : 0;

    const { indexed, removed } = await this.indexProject();

    if (indexed > 0 || removed > 0 || !hadCache) {
      await this.saveToDisk().catch(() => {}); // best-effort
    }

    return {
      indexed,
      cached: cachedCount,
      elapsed: Date.now() - start,
    };
  }
}
