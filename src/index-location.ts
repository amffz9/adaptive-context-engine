import { createHash } from "crypto";
import { existsSync, readFileSync, realpathSync, mkdirSync, writeFileSync, renameSync, copyFileSync, unlinkSync, readdirSync, statSync, rmSync } from "fs";
import { homedir } from "os";
import { resolve, join, dirname, win32 } from "path";
import Database from "better-sqlite3";
import { compareCodePoints } from "./util.js";

export class IndexLocationUsageError extends Error {}
export interface LocationOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  home?: string;
  /** Base for relative environment-provided cache paths. */
  cwd?: string;
}
export interface IndexLocation { root: string; indexPath: string; repoLocal: boolean }
export interface RootMetadata { root: string; createdAt: string; lastUsedAt: string }
export interface CacheEntry extends RootMetadata { indexPath: string; sizeBytes: number; rootExists: boolean }

export function canonicalRoot(root: string): string {
  const absolute = resolve(root);
  try { return realpathSync.native(absolute); } catch { return absolute; }
}
export function rootKey(root: string): string {
  return createHash("sha256").update(canonicalRoot(root)).digest("hex").slice(0, 16);
}
export function cacheDirectory(options: LocationOptions = {}): string {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const home = options.home ?? homedir();
  const cwd = options.cwd ?? process.cwd();
  if (env.ACE_INDEX_DIR !== undefined) {
    return platform === "win32" ? win32.resolve(cwd, env.ACE_INDEX_DIR) : resolve(cwd, env.ACE_INDEX_DIR);
  }
  if (platform === "win32") {
    return win32.resolve(cwd, win32.join(env.LOCALAPPDATA ?? win32.join(home, "AppData", "Local"), "ace", "indexes"));
  }
  return resolve(cwd, join(env.XDG_CACHE_HOME || join(home, ".cache"), "ace", "indexes"));
}
export function resolveIndexLocation(root: string, options: LocationOptions = {}): IndexLocation {
  root = canonicalRoot(root);
  const env = options.env ?? process.env;
  let config: { indexDir?: unknown } | null = null;
  // Like embedModel, ignore missing/unreadable/invalid JSON here. The macro
  // loader retains responsibility for reporting invalid JSON during indexing.
  try { config = JSON.parse(readFileSync(join(root, ".ace.json"), "utf8")); } catch { /* optional config */ }
  if (config?.indexDir !== undefined && config.indexDir !== ".") {
    throw new IndexLocationUsageError('.ace.json: indexDir must be "." (repo-local mode)');
  }
  const repoLocal = env.ACE_INDEX_DIR === undefined && config?.indexDir === ".";
  const indexPath = repoLocal ? join(root, ".ace-index.db") :
    (options.platform === "win32" ? win32 : { join }).join(cacheDirectory(options), rootKey(root), "index.db");
  return { root, indexPath, repoLocal };
}

export function touchRootMetadata(location: IndexLocation, now = Date.now()): void {
  if (location.repoLocal) return;
  const path = join(dirname(location.indexPath), "root.json");
  let previous: RootMetadata | undefined;
  try { previous = JSON.parse(readFileSync(path, "utf8")); } catch { /* new index */ }
  if (previous?.root === location.root && now - Date.parse(previous.lastUsedAt) < 3600_000) return;
  const timestamp = new Date(now).toISOString();
  writeFileSync(path, JSON.stringify({ root: location.root, createdAt: previous?.createdAt ?? timestamp, lastUsedAt: timestamp }, null, 2) + "\n");
}

/** Checkpoint before relocating; retain the source until every copy succeeds. */
export function prepareIndexLocation(
  location: IndexLocation,
  quiet = false,
  stderr?: { write(chunk: string): unknown }
): void {
  if (location.repoLocal) return;
  mkdirSync(dirname(location.indexPath), { recursive: true, mode: 0o700 });
  const legacy = join(location.root, ".ace-index.db");
  const notice = (message: string) => {
    if (quiet) return;
    if (stderr) stderr.write(`[ace] ${message}\n`);
    else console.error(`[ace] ${message}`);
  };
  if (existsSync(legacy)) {
    if (existsSync(location.indexPath)) {
      notice(`Using cached index ${location.indexPath}; leaving ${legacy} untouched.`);
    } else {
      try {
        const db = new Database(legacy, { fileMustExist: true });
        try {
          const result = db.pragma("wal_checkpoint(TRUNCATE)") as Array<{ busy: number }>;
          if (result[0]?.busy) throw new Error("legacy index is busy");
        } finally { db.close(); }
        const suffixes = ["-wal", "-shm", ""].filter(suffix => existsSync(legacy + suffix));
        // Copy companions first; move the database last as the commit point.
        for (const suffix of suffixes.filter(s => s !== "")) copyFileSync(legacy + suffix, location.indexPath + suffix);
        try { renameSync(legacy, location.indexPath); }
        catch (error) {
          if ((error as NodeJS.ErrnoException).code !== "EXDEV") throw error;
          copyFileSync(legacy, location.indexPath);
          unlinkSync(legacy);
        }
        for (const suffix of suffixes.filter(s => s !== "")) unlinkSync(legacy + suffix);
      } catch (error) {
        // If the source is still present, discard any partial destination and rebuild.
        if (existsSync(legacy)) {
          for (const suffix of ["", "-wal", "-shm"]) rmSync(location.indexPath + suffix, { force: true });
        }
        notice(`Index migration failed: ${(error as Error).message}; ${existsSync(legacy) ? "original retained; rebuilding in cache" : "cached index retained"}.`);
      }
    }
  }
  touchRootMetadata(location);
}

export function listCachedIndexes(options: LocationOptions = {}): CacheEntry[] {
  const base = cacheDirectory(options);
  if (!existsSync(base)) return [];
  const entries: CacheEntry[] = [];
  for (const dir of readdirSync(base, { withFileTypes: true })) {
    if (!dir.isDirectory() || !/^[a-f0-9]{16}$/.test(dir.name)) continue;
    const directory = join(base, dir.name);
    try {
      const metadata: RootMetadata = JSON.parse(readFileSync(join(directory, "root.json"), "utf8"));
      if (typeof metadata.root !== "string" || typeof metadata.createdAt !== "string" || typeof metadata.lastUsedAt !== "string") continue;
      const indexPath = join(directory, "index.db");
      let sizeBytes = statSync(indexPath).size;
      if (existsSync(indexPath + "-wal")) sizeBytes += statSync(indexPath + "-wal").size;
      entries.push({ ...metadata, indexPath, sizeBytes, rootExists: existsSync(metadata.root) });
    } catch { /* unrelated or incomplete directory */ }
  }
  return entries.sort((a, b) => compareCodePoints(a.root, b.root));
}
export function removeCachedIndexes(entries: CacheEntry[]): void {
  for (const entry of entries) rmSync(dirname(entry.indexPath), { recursive: true, force: true });
}

/** Remove all ACE-owned hash directories, including interrupted creations. */
export function clearAllCachedIndexes(options: LocationOptions = {}): string[] {
  const base = cacheDirectory(options);
  if (!existsSync(base)) return [];
  const removed: string[] = [];
  for (const dir of readdirSync(base, { withFileTypes: true })) {
    if (!dir.isDirectory() || !/^[a-f0-9]{16}$/.test(dir.name)) continue;
    const directory = join(base, dir.name);
    rmSync(directory, { recursive: true, force: true });
    removed.push(join(directory, "index.db"));
  }
  return removed.sort();
}
