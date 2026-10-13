// Deliberately built-ins only: this module is also on the cold client path.
import { createHash } from "node:crypto";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import type { Socket } from "node:net";

export const PROTOCOL_VERSION = 1;
export const MAX_MESSAGE_BYTES = 16 * 1024 * 1024;
// sun_path holds 104 bytes on macOS (108 on Linux), including the terminating NUL.
export const MAX_SOCKET_PATH_BYTES = 103;
const distDir = dirname(decodeURIComponent(new URL(import.meta.url).pathname));
export const cliPath = join(distDir, "cli.js");

let buildId: string | undefined;
export function getBuildId(): string {
  if (buildId) return buildId;
  const version = JSON.parse(readFileSync(join(distDir, "../package.json"), "utf8")).version;
  const hash = createHash("sha256");
  for (const name of readdirSync(distDir).filter(n => n.endsWith(".js")).sort()) {
    const info = statSync(join(distDir, name));
    hash.update(JSON.stringify([name, info.size, info.mtimeMs]));
  }
  return buildId = `${version}:${hash.digest("hex").slice(0, 16)}`;
}

export function endpoint(env: NodeJS.ProcessEnv, cwd = process.cwd(), platform = process.platform) {
  const home = env.HOME ? resolve(cwd, env.HOME) : homedir();
  const indexHome = env.HOME === undefined ? homedir() : resolve(cwd, env.HOME);
  const indexBase = resolve(cwd, env.ACE_INDEX_DIR ?? join(env.XDG_CACHE_HOME || join(indexHome, ".cache"), "ace", "indexes"));
  const modelCache = resolve(cwd, env.ACE_MODEL_CACHE || join(home, ".cache", "ace", "models"));
  const identity = [indexBase, modelCache, env.ACE_EMBEDDER || "", env.ACE_EMBED_MODEL || "Snowflake/snowflake-arctic-embed-xs"];
  const hash = createHash("sha256").update(JSON.stringify(identity)).digest("hex").slice(0, 16);

  const runtimeDir = platform === "linux" && env.XDG_RUNTIME_DIR;
  let socket = env.ACE_SOCKET
    ? resolve(cwd, env.ACE_SOCKET)
    : join(runtimeDir ? env.XDG_RUNTIME_DIR! : join(home, ".cache", "ace", "run"), ...(runtimeDir ? ["ace"] : []), `${hash}.sock`);
  // Keep default paths well under MAX_SOCKET_PATH_BYTES; fall back to a short per-user temp path.
  if (!env.ACE_SOCKET && Buffer.byteLength(socket) > 100) {
    socket = join(tmpdir(), `ace-${process.getuid?.() ?? "user"}-${hash}`, `${hash}.sock`);
  }
  return {
    socket,
    token: socket.endsWith(".sock") ? socket.slice(0, -5) + ".token" : socket + ".token",
    log: join(home, ".cache", "ace", "daemon.log"),
    indexBase,
    modelCache,
  };
}

export function requestEnv(env: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  return Object.fromEntries(Object.entries(env).filter(([key, value]) =>
    value !== undefined &&
    (key.startsWith("ACE_") || key.startsWith("XDG_") || key === "HOME" || key === "LOCALAPPDATA")
  ));
}

export function send(socket: Socket, value: unknown): void {
  const message = JSON.stringify(value) + "\n";
  if (Buffer.byteLength(message) > MAX_MESSAGE_BYTES) throw new Error("message exceeds 16 MB");
  socket.write(message);
}

export function readMessages(socket: Socket, receive: (message: any) => void, fail: (error: Error) => void): void {
  let pending = Buffer.alloc(0);
  let failed = false;

  function reject(error: Error) {
    if (failed) return;
    failed = true;
    pending = Buffer.alloc(0);
    socket.removeListener("data", onData);
    fail(error);
  }

  function onData(data: Buffer | string) {
    if (failed) return;
    pending = Buffer.concat([pending, typeof data === "string" ? Buffer.from(data) : data]);
    while (!failed && !socket.destroyed) {
      const end = pending.indexOf(10);
      if (end < 0) {
        if (pending.length > MAX_MESSAGE_BYTES) reject(new Error("message exceeds 16 MB"));
        return;
      }
      if (end > MAX_MESSAGE_BYTES) {
        reject(new Error("message exceeds 16 MB"));
        return;
      }
      const line = pending.subarray(0, end);
      pending = pending.subarray(end + 1);
      try {
        receive(JSON.parse(line.toString("utf8")));
      } catch (error) {
        reject(error instanceof Error ? error : new Error(String(error)));
        return;
      }
    }
  }

  socket.on("data", onData);
}
