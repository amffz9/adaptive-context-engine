import { readFile, stat } from "fs/promises";
import { resolve, relative, isAbsolute, sep } from "path";
import { glob } from "glob";
import type { FileIndex, SymbolInfo } from "./types.js";
import { hashContent, estimateTokens, getExtension } from "./util.js";
import { parseFile, supportedExtensions } from "./parser.js";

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
    query: string
  ): Array<{ file: FileIndex; symbol: SymbolInfo }> {
    const results: Array<{ file: FileIndex; symbol: SymbolInfo }> = [];
    const lowerQuery = query.toLowerCase();

    for (const file of this.files.values()) {
      for (const sym of file.symbols) {
        if (
          sym.name.toLowerCase().includes(lowerQuery) ||
          sym.signature.toLowerCase().includes(lowerQuery)
        ) {
          results.push({ file, symbol: sym });
        }
      }
    }

    // Sort: exact name matches first, then by name length (shorter = more relevant)
    results.sort((a, b) => {
      const aExact = a.symbol.name.toLowerCase() === lowerQuery ? 0 : 1;
      const bExact = b.symbol.name.toLowerCase() === lowerQuery ? 0 : 1;
      if (aExact !== bExact) return aExact - bExact;
      return a.symbol.name.length - b.symbol.name.length;
    });

    return results;
  }

  /**
   * Find files that import a given module path or symbol.
   */
  findReferences(
    symbolName: string
  ): Array<{ file: FileIndex; importInfo?: { source: string; line: number }; symbol?: SymbolInfo }> {
    const results: Array<{
      file: FileIndex;
      importInfo?: { source: string; line: number };
      symbol?: SymbolInfo;
    }> = [];
    const lower = symbolName.toLowerCase();

    for (const file of this.files.values()) {
      // Check imports
      for (const imp of file.imports) {
        if (
          imp.source.toLowerCase().includes(lower) ||
          imp.names.some((n) => n.toLowerCase().includes(lower))
        ) {
          results.push({
            file,
            importInfo: { source: imp.source, line: imp.line },
          });
        }
      }

      // Check symbol references in signatures (basic heuristic)
      for (const sym of file.symbols) {
        if (
          sym.signature.includes(symbolName) &&
          sym.name.toLowerCase() !== lower
        ) {
          results.push({ file, symbol: sym });
        }
      }
    }

    return results;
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
      version: 1,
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
      if (data.version !== 1) return false;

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
