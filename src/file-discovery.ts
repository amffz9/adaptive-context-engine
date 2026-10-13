import { readdir } from "node:fs/promises";
import { extname, isAbsolute, join, relative, resolve, sep } from "node:path";

const IGNORED_DIRECTORY_NAMES = new Set([
  "node_modules",
  "dist",
  "build",
  ".git",
  "vendor",
  "__pycache__",
  "target",
  "venv",
  ".venv",
]);

const READDIR_CONCURRENCY = 32;
const CASE_INSENSITIVE_EXTENSIONS = process.platform === "darwin" || process.platform === "win32";

function extensionMatcher(extensions: readonly string[]): Set<string> {
  return new Set(
    extensions.map((extension) =>
      CASE_INSENSITIVE_EXTENSIONS ? extension.toLowerCase() : extension
    )
  );
}

function hasSupportedExtension(name: string, extensions: Set<string>): boolean {
  const extension = extname(name).slice(1);
  return extensions.has(CASE_INSENSITIVE_EXTENSIONS ? extension.toLowerCase() : extension);
}

export function isIgnoredDirectory(name: string): boolean {
  return IGNORED_DIRECTORY_NAMES.has(CASE_INSENSITIVE_EXTENSIONS ? name.toLowerCase() : name);
}

/**
 * Discover source paths with the same traversal semantics as the project's
 * previous recursive glob call: dot paths and ignored directories are
 * skipped, directory symlinks are not followed, and matching leaf symlinks
 * are retained for the validation pass.
 */
export async function discoverSourceFiles(
  root: string,
  extensions: readonly string[]
): Promise<string[]> {
  const supportedExtensions = extensionMatcher(extensions);
  if (supportedExtensions.size === 0) return [];

  const pendingDirectories = [resolve(root)];
  const discovered: string[] = [];

  while (pendingDirectories.length > 0) {
    const batch = pendingDirectories.splice(0, READDIR_CONCURRENCY);
    const listings = await Promise.all(
      batch.map(async (directory) => {
        try {
          return await readdir(directory, { withFileTypes: true });
        } catch (error) {
          const code = (error as NodeJS.ErrnoException).code;
          if (code === "ENOENT" || code === "ENOTDIR") return [];
          throw error;
        }
      })
    );

    for (let index = 0; index < batch.length; index++) {
      const directory = batch[index];
      for (const entry of listings[index]) {
        if (entry.name.startsWith(".")) continue;

        const entryPath = join(directory, entry.name);
        if (entry.isDirectory()) {
          if (isIgnoredDirectory(entry.name)) continue;
          pendingDirectories.push(entryPath);
        }

        if (hasSupportedExtension(entry.name, supportedExtensions)) {
          discovered.push(entryPath);
        }
      }
    }
  }

  return discovered.sort();
}

/**
 * Whether `discoverSourceFiles(root)` would list this path, judged by its name
 * alone: inside the root, no dot segments, no ignored directory, and a
 * supported extension. Whether it exists, and is a file, is the caller's check.
 */
export function isDiscoverablePath(root: string, filePath: string, extensions: readonly string[]): boolean {
  const rel = relative(resolve(root), resolve(filePath));
  if (!rel || rel.startsWith("..") || isAbsolute(rel)) return false;
  const segments = rel.split(sep);
  if (segments.some((segment) => segment.startsWith("."))) return false;
  if (segments.slice(0, -1).some(isIgnoredDirectory)) return false;
  return hasSupportedExtension(segments[segments.length - 1], extensionMatcher(extensions));
}
