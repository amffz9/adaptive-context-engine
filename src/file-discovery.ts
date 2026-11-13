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

// `null` extensions mean "every file": ACE indexes unsupported types for their
// token count only.
function extensionMatcher(extensions: readonly string[] | null): Set<string> | null {
  if (extensions === null) return null;
  return new Set(
    extensions.map((extension) =>
      CASE_INSENSITIVE_EXTENSIONS ? extension.toLowerCase() : extension
    )
  );
}

function hasSupportedExtension(name: string, extensions: Set<string> | null): boolean {
  if (extensions === null) return true;
  const extension = extname(name).slice(1);
  return extensions.has(CASE_INSENSITIVE_EXTENSIONS ? extension.toLowerCase() : extension);
}

// Build output agents never navigate: `app.min.js`, `editor.bundle.js`.
const GENERATED_FILE_NAME = /\.(?:min|bundle)\.[^.]+$/i;

export function isGeneratedFileName(name: string): boolean {
  return GENERATED_FILE_NAME.test(name);
}

const MINIFIED_CHECK_EXTENSIONS = new Set(["js", "mjs", "cjs", "css"]);
const MINIFIED_SAMPLE_CHARS = 64 * 1024;
const MINIFIED_LONG_LINE_CHARS = 2000;
const MINIFIED_AVERAGE_LINE_CHARS = 500;

/**
 * Whether a JS/CSS file is minified output under an ordinary name. Judged on
 * the first 64 KB: a very long line alone is not enough (a hand-written file
 * may hold one long data line), but a long line plus a high average is.
 */
export function looksMinified(extension: string, content: string): boolean {
  if (!MINIFIED_CHECK_EXTENSIONS.has(extension.toLowerCase())) return false;
  const sample = content.slice(0, MINIFIED_SAMPLE_CHARS);
  const lines = sample.split("\n");
  if (!lines.some((line) => line.length > MINIFIED_LONG_LINE_CHARS)) return false;
  return sample.length / lines.length > MINIFIED_AVERAGE_LINE_CHARS;
}

export function isIgnoredDirectory(name: string): boolean {
  return IGNORED_DIRECTORY_NAMES.has(CASE_INSENSITIVE_EXTENSIONS ? name.toLowerCase() : name);
}

/**
 * Discover source paths with the same traversal semantics as the project's
 * previous recursive glob call: dot paths, ignored directories, and generated
 * `.min`/`.bundle` files are skipped, directory symlinks are not followed, and matching leaf symlinks
 * are retained for the validation pass.
 */
export async function discoverSourceFiles(
  root: string,
  extensions: readonly string[] | null
): Promise<string[]> {
  const supportedExtensions = extensionMatcher(extensions);
  if (supportedExtensions?.size === 0) return [];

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
          // Without an extension filter a directory is never a candidate file.
          if (supportedExtensions === null) continue;
        }

        if (hasSupportedExtension(entry.name, supportedExtensions) && !isGeneratedFileName(entry.name)) {
          discovered.push(entryPath);
        }
      }
    }
  }

  return discovered.sort();
}

/**
 * Whether `discoverSourceFiles(root)` would list this path, judged by its name
 * alone: inside the root, no dot segments, no ignored directory, a supported
 * extension, and not a generated (`.min`/`.bundle`) name. Whether it exists,
 * and is a file, is the caller's check.
 */
export function isDiscoverablePath(
  root: string,
  filePath: string,
  extensions: readonly string[] | null
): boolean {
  const rel = relative(resolve(root), resolve(filePath));
  if (!rel || rel.startsWith("..") || isAbsolute(rel)) return false;
  const segments = rel.split(sep);
  if (segments.some((segment) => segment.startsWith("."))) return false;
  if (segments.slice(0, -1).some(isIgnoredDirectory)) return false;
  const name = segments[segments.length - 1];
  return hasSupportedExtension(name, extensionMatcher(extensions)) && !isGeneratedFileName(name);
}
