import { readdirSync, statSync, unlinkSync, watch, writeFileSync, type FSWatcher } from "node:fs";
import { basename, join, sep } from "node:path";
import { isIgnoredDirectory } from "./file-discovery.js";

const COOKIE_PREFIX = ".ace-cookie-";
// Beyond this many pending paths, a full validation is cheaper and memory stays bounded.
const MAX_CHANGED_PATHS = 10_000;

/**
 * Tracks which paths under a project root may have changed since the last
 * validation, so the daemon can revalidate those paths instead of walking the
 * whole tree.
 *
 * Watcher silence alone does not prove nothing changed: events arrive after a
 * delay (about 30 ms with macOS FSEvents). Before trusting the change set,
 * `sync` writes a cookie file into the watched tree and waits for its event.
 * Events are delivered in order, so every change made before the cookie has
 * been recorded once the cookie's event arrives (the Watchman technique).
 *
 * FSEvents delivers the first event after a quiet period at once (~13 ms) but
 * holds events in the following 50 ms until that window ends. Deleting each
 * cookie after its sync would open such a window right before the next
 * request, so the previous cookie is removed only when the next one is
 * written, and both events arrive together.
 */
export class RootWatcher {
  private watcher: FSWatcher | null = null;
  private readonly changed = new Set<string>();
  private full = true;
  private failed = false;
  private readonly cookies = new Map<string, (arrived: boolean) => void>();
  private cookieSeq = 0;
  private lastCookie: string | null = null;
  private readonly cookieDir: string;

  constructor(readonly root: string) {
    // Prefer the Git directory, which ACE never indexes and editors ignore.
    let gitDir = false;
    try {
      gitDir = statSync(join(root, ".git")).isDirectory();
    } catch { /* not a Git work tree root */ }
    this.cookieDir = gitDir ? join(root, ".git") : root;
  }

  /** Start watching; false when this platform or tree cannot be watched. */
  start(): boolean {
    this.removeOrphanedCookies();
    try {
      this.watcher = watch(this.root, { recursive: true }, (_event, filename) => this.record(filename));
      this.watcher.on("error", () => this.fail());
      return true;
    } catch {
      this.fail();
      return false;
    }
  }

  /** True while events are being delivered; false after a watcher error. */
  get active(): boolean {
    return this.watcher !== null && !this.failed;
  }

  /** Wait until every change made before this call has been recorded. */
  async sync(timeoutMs: number): Promise<boolean> {
    if (!this.active) return false;
    const name = `${COOKIE_PREFIX}${process.pid}-${++this.cookieSeq}`;
    const path = join(this.cookieDir, name);
    const arrived = new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        this.cookies.delete(name);
        resolve(false);
      }, timeoutMs);
      this.cookies.set(name, (ok) => {
        clearTimeout(timer);
        resolve(ok);
      });
    });
    try {
      writeFileSync(path, "", { flag: "wx" });
    } catch {
      // Read-only or otherwise unwritable tree: fall back to full validation.
      this.cookies.delete(name);
      this.fail();
      return false;
    }
    this.removeLastCookie();
    this.lastCookie = path;
    return arrived;
  }

  /** Whether anything was recorded since the last `takeChanges`. */
  get hasChanges(): boolean {
    return this.full || this.failed || this.changed.size > 0;
  }

  /** The paths to revalidate, or full when only a full validation is safe. Resets the set. */
  takeChanges(): { full: boolean; paths: string[] } {
    const result = { full: this.full || this.failed, paths: [...this.changed].map((rel) => join(this.root, rel)) };
    this.changed.clear();
    this.full = false;
    return result;
  }

  close(): void {
    this.removeLastCookie();
    this.watcher?.close();
    this.watcher = null;
    for (const resolve of this.cookies.values()) resolve(false);
    this.cookies.clear();
  }

  private removeLastCookie(): void {
    if (!this.lastCookie) return;
    try {
      unlinkSync(this.lastCookie);
    } catch { /* already removed */ }
    this.lastCookie = null;
  }

  /** Remove cookies left behind by daemons that exited without cleaning up. */
  private removeOrphanedCookies(): void {
    let names: string[] = [];
    try {
      names = readdirSync(this.cookieDir);
    } catch {
      return;
    }
    for (const name of names) {
      const pid = Number(/^\.ace-cookie-(\d+)-\d+$/.exec(name)?.[1]);
      if (!pid || pid === process.pid || isAlive(pid)) continue;
      try {
        unlinkSync(join(this.cookieDir, name));
      } catch { /* removed concurrently */ }
    }
  }

  private fail(): void {
    this.failed = true;
    this.full = true;
    this.watcher?.close();
    for (const resolve of this.cookies.values()) resolve(false);
    this.cookies.clear();
  }

  private record(filename: string | Buffer | null): void {
    if (filename === null) {
      this.full = true;
      return;
    }
    const rel = filename.toString();
    const name = basename(rel);
    if (name.startsWith(COOKIE_PREFIX)) {
      this.cookies.get(name)?.(true);
      this.cookies.delete(name);
      return;
    }
    if (rel === "" || rel === ".ace.json") {
      // The root itself changed, or the configuration (macro rules) did.
      this.full = true;
      return;
    }
    const segments = rel.split(sep);
    // Discovery never lists dot paths or anything inside an ignored directory.
    if (segments.some((segment) => segment.startsWith("."))) return;
    if (segments.some(isIgnoredDirectory)) return;
    if (this.full) return;
    this.changed.add(rel);
    if (this.changed.size > MAX_CHANGED_PATHS) {
      this.changed.clear();
      this.full = true;
    }
  }
}

function isAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
}
