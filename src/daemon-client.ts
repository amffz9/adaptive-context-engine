import { connect } from "node:net";
import { spawn } from "node:child_process";
import { chmodSync, closeSync, mkdirSync, openSync, readFileSync, statSync, truncateSync } from "node:fs";
import { dirname } from "node:path";
import { homedir } from "node:os";
import { parseArgs, hasFlag, getLastFlagValue, getFlagValues, ROUTED_COMMANDS } from "./arguments.js";
import { VALID_SYMBOL_KINDS } from "./types.js";
import {
  cliPath, endpoint, getBuildId, MAX_SOCKET_PATH_BYTES, PROTOCOL_VERSION, readMessages, requestEnv, send,
} from "./daemon-protocol.js";

class DaemonClientError extends Error {
  constructor(readonly kind: "busy" | "protocol" | "auth" | "restart" | "response_timeout", message: string) {
    super(message);
  }
}

function isImmediateFallback(error: Error): boolean {
  return error instanceof DaemonClientError && error.kind !== "restart";
}

function isRestart(error: Error): boolean {
  return error instanceof DaemonClientError && error.kind === "restart";
}

export const routedCommands = ROUTED_COMMANDS;
type Output = { write(text: string): unknown; isTTY?: boolean };
type Result = { handled: boolean; exitCode?: number; fallbackReason?: string };

// Detect syntax and value errors cheaply, then let the shared engine render them.
export function commandForRouting(argv: string[]): string | undefined {
  try {
    const args = parseArgs(argv);
    const needsTarget = ["query", "q", "search", "s", "refs", "r", "locate", "f", "inspect", "i"];
    if (needsTarget.includes(args.command) && !args.positional[0]) return undefined;
    if (args.command === "embed" && args.positional.length) return undefined;

    const max = getLastFlagValue(args, "max");
    if (max && (!Number.isFinite(Number.parseInt(max, 10)) || Number.parseInt(max, 10) <= 0)) return undefined;

    const level = getLastFlagValue(args, "level");
    if (["inspect", "i"].includes(args.command) && level && !["L0", "L1", "L2", "L3"].includes(level.toUpperCase())) {
      return undefined;
    }

    if (["query", "q", "search", "s", "inspect", "i"].includes(args.command)) {
      const kinds = [
        ...getFlagValues(args, "kinds").flatMap(value => value.split(",")),
        ...getFlagValues(args, "kind"),
      ].map(value => value.trim().toLowerCase()).filter(Boolean);
      if (kinds.some(kind => !(VALID_SYMBOL_KINDS as readonly string[]).includes(kind))) return undefined;
    }

    if (["query", "q"].includes(args.command) && (
      (hasFlag(args, "symbols-only") && hasFlag(args, "files-only")) ||
      (hasFlag(args, "no-embed") && hasFlag(args, "embed-only")) ||
      (hasFlag(args, "exact") && hasFlag(args, "embed-only"))
    )) {
      return undefined;
    }
    return args.command;
  } catch {
    return undefined;
  }
}

export function shouldRoute(argv: string[], env: NodeJS.ProcessEnv, platform: NodeJS.Platform = process.platform): boolean {
  if (platform === "win32" || env.ACE_NO_DAEMON === "1") return false;
  try {
    const args = parseArgs(argv);
    if (hasFlag(args, "no-daemon")) return false;
    // WebGPU runs in a short-lived worker process (see runWebGpuWorker), never the daemon.
    const device = getLastFlagValue(args, "device") ?? env.ACE_EMBED_DEVICE;
    if (device?.trim().toLowerCase() === "webgpu") return false;
  } catch {
    return false;
  }
  return routedCommands.has(commandForRouting(argv) || "");
}

export interface ExchangeHooks {
  /** A live progress line from a long request. */
  onProgress?: (text: string) => void;
}

function formatDuration(ms: number): string {
  const seconds = Math.round(ms / 1000);
  return seconds < 60 ? `${seconds}s` : `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

export function exchange(env: NodeJS.ProcessEnv, cwd: string, request: object, hooks: ExchangeHooks = {}): Promise<any> {
  const location = endpoint(env, cwd);
  return new Promise((resolve, reject) => {
    let token: string;
    try {
      token = readFileSync(location.token, "utf8").trim();
    } catch (error) {
      reject(error);
      return;
    }
    const socket = connect(location.socket);
    let done = false;
    let ready = false;
    let timer = setTimeout(() => finish(new Error("daemon handshake timed out")), 500);
    const configuredTimeout = Number(env.ACE_DAEMON_REQUEST_TIMEOUT_MS);
    const responseTimeout = Number.isFinite(configuredTimeout) && configuredTimeout > 0 ? configuredTimeout : 1800000;
    // How long to wait behind another request for the same root before running
    // without the daemon, which is never much slower than waiting.
    const configuredQueueWait = Number(env.ACE_DAEMON_QUEUE_WAIT_MS);
    const queueWait = env.ACE_DAEMON_QUEUE_WAIT_MS !== undefined && Number.isFinite(configuredQueueWait) && configuredQueueWait >= 0
      ? configuredQueueWait : 2000;
    let queueTimer: NodeJS.Timeout | undefined;

    function finish(error?: Error, response?: unknown) {
      if (done) return;
      done = true;
      clearTimeout(timer);
      clearTimeout(queueTimer);
      socket.destroy();
      if (error) reject(error);
      else resolve(response);
    }

    socket.on("connect", () => {
      try {
        token = readFileSync(location.token, "utf8").trim();
        send(socket, { type: "hello", version: PROTOCOL_VERSION, buildId: getBuildId(), token });
      } catch (error) {
        finish(error as Error);
      }
    });
    socket.on("error", error => finish(error));
    socket.on("close", () => {
      if (!done) finish(new Error("daemon disconnected during request"));
    });

    readMessages(socket, message => {
      if (message.type === "restart") {
        finish(new DaemonClientError("restart", "daemon build mismatch; restart required"));
        return;
      }
      if (message.type === "error") {
        const kind = message.code === "busy" ? "busy" : message.code === "auth" ? "auth" : "protocol";
        const text = message.code === "busy" ? "daemon busy (retryable)" : `daemon protocol: ${message.message || message.code}`;
        finish(new DaemonClientError(kind, text));
        return;
      }
      if (!ready) {
        if (message.type !== "ready") {
          finish(new DaemonClientError("protocol", "invalid daemon handshake"));
          return;
        }
        ready = true;
        clearTimeout(timer);
        timer = setTimeout(
          () => finish(new DaemonClientError("response_timeout", "daemon response timed out")),
          responseTimeout
        );
        try {
          send(socket, request);
        } catch (error) {
          finish(new DaemonClientError("protocol", (error as Error).message));
        }
        return;
      }
      const id = (request as any).id;
      if (message.type === "queued" && message.id === id) {
        const behind = message.command ? `\`ace ${message.command}\`` : "another command";
        const ran = message.runningMs ? ` (running ${formatDuration(message.runningMs)})` : "";
        queueTimer ??= setTimeout(() => finish(new DaemonClientError(
          "busy", `daemon busy with ${behind} for this project${ran}`
        )), queueWait);
        return;
      }
      if (message.type === "started" && message.id === id) {
        clearTimeout(queueTimer);
        return;
      }
      if (message.type === "progress" && message.id === id && typeof message.text === "string") {
        hooks.onProgress?.(message.text);
        return;
      }
      if (message.type !== "response" || message.id !== id) {
        finish(new DaemonClientError("protocol", "invalid daemon response"));
        return;
      }
      finish(undefined, message);
    }, error => finish(new DaemonClientError("protocol", error.message)));
  });
}

function autoStart(env: NodeJS.ProcessEnv, cwd: string): void {
  const location = endpoint(env, cwd);
  if (!env.ACE_SOCKET) {
    mkdirSync(dirname(location.socket), { recursive: true, mode: 0o700 });
    chmodSync(dirname(location.socket), 0o700);
  }
  mkdirSync(dirname(location.log), { recursive: true, mode: 0o700 });
  try {
    if (statSync(location.log).size > 5 * 1024 * 1024) truncateSync(location.log);
  } catch { /* first start */ }
  const fd = openSync(location.log, "a", 0o600);
  chmodSync(location.log, 0o600);
  try {
    // Run from home, not the caller's directory, so a long-lived daemon never
    // pins a project directory; requests carry their own cwd.
    const child = spawn(process.execPath, [cliPath, "serve"], {
      cwd: homedir(),
      env: { ...env, ACE_SOCKET: location.socket, ACE_INDEX_DIR: location.indexBase, ACE_MODEL_CACHE: location.modelCache },
      detached: true,
      windowsHide: true,
      stdio: ["ignore", fd, fd],
    });
    child.on("error", () => {});
    child.unref();
  } finally {
    closeSync(fd);
  }
}

async function routedExchange(env: NodeJS.ProcessEnv, cwd: string, request: object, hooks: ExchangeHooks): Promise<any> {
  let last: Error;
  try {
    return await exchange(env, cwd, request, hooks);
  } catch (error) {
    last = error as Error;
    if (isImmediateFallback(last)) throw last;
  }
  const deadline = Date.now() + 2000;
  let started = false;
  let restartRetried = isRestart(last!);
  let delay = 10;
  while (Date.now() < deadline) {
    if (!started) {
      autoStart(env, cwd);
      started = true;
    }
    await new Promise(resolve => setTimeout(resolve, delay));
    delay = Math.min(100, delay * 2);
    try {
      return await exchange(env, cwd, request, hooks);
    } catch (error) {
      last = error as Error;
      if (isImmediateFallback(last) && !(last instanceof DaemonClientError && last.kind === "auth")) throw last;
      if (isRestart(last)) {
        if (restartRetried) throw last;
        restartRetried = true;
        started = false;
      }
    }
  }
  throw last!;
}

function formatStatus(data: any, action: string, socket: string): string {
  if (data.running === false || action === "stop") return `ACE daemon stopped (${socket})\n`;
  return [
    `Endpoint: ${data.endpoint}`,
    `PID: ${data.pid}`,
    `Build: ${data.buildId}`,
    `Uptime: ${data.uptimeMs}ms`,
    `Roots open: ${data.rootsOpen}`,
    `Model loaded: ${data.modelLoaded}`,
    `RSS: ${data.rss}`,
  ].join("\n") + "\n";
}

export async function tryDaemon(
  argv: string[],
  cwd: string,
  env: NodeJS.ProcessEnv,
  stdout: Output,
  stderr: Output
): Promise<Result> {
  const command = commandForRouting(argv);
  let parsed;
  try {
    parsed = parseArgs(argv);
  } catch { /* the engine reports argument errors */ }
  const jsonMode = !!parsed && hasFlag(parsed, "json");

  if (command === "serve") {
    if (process.platform === "win32") {
      stderr.write("ace: daemon unavailable on Windows\n");
      return { handled: true, exitCode: 2 };
    }
    const { serve } = await import("./daemon-server.js");
    if (parsed!.positional.length) {
      stderr.write("Usage: ace serve [--foreground]\n");
      return { handled: true, exitCode: 2 };
    }
    await serve(env, cwd, hasFlag(parsed!, "foreground"));
    return { handled: true, exitCode: 0 };
  }

  if (command === "daemon") {
    const action = parsed!.positional[0];
    if (!["status", "stop"].includes(action || "") || parsed!.positional.length !== 1) {
      stderr.write("Usage: ace daemon status [--json] | stop\n");
      return { handled: true, exitCode: 2 };
    }
    const location = endpoint(env, cwd);
    let data: any;
    try {
      data = process.platform === "win32"
        ? { running: false, endpoint: "unavailable on Windows" }
        : (await exchange(env, cwd, { type: action, id: "lifecycle" })).data;
    } catch {
      data = { running: false, endpoint: location.socket };
    }
    stdout.write(jsonMode ? JSON.stringify(data, null, 2) + "\n" : formatStatus(data, action, location.socket));
    return { handled: true, exitCode: 0 };
  }

  if (!shouldRoute(argv, env)) return { handled: false };
  try {
    // A daemon cannot bind an over-long path; fail now instead of waiting out the auto-start retries.
    if (Buffer.byteLength(endpoint(env, cwd).socket) > MAX_SOCKET_PATH_BYTES) {
      throw new Error(`socket path exceeds ${MAX_SOCKET_PATH_BYTES} bytes; shorten ACE_SOCKET`);
    }
    const response = await routedExchange(env, cwd, {
      type: "request",
      id: "command",
      argv,
      cwd,
      env: requestEnv(env),
      stdoutTTY: !!stdout.isTTY,
      stderrTTY: !!stderr.isTTY,
    }, { onProgress: text => stderr.write(text) });
    if (typeof response.stdout !== "string" || typeof response.stderr !== "string" || !Number.isInteger(response.exitCode)) {
      throw new Error("invalid daemon response fields");
    }
    stdout.write(response.stdout);
    stderr.write(response.stderr);
    return { handled: true, exitCode: response.exitCode };
  } catch (error) {
    const reason = (error as Error).message;
    const quiet = !!parsed && hasFlag(parsed, "quiet");
    if (error instanceof DaemonClientError && error.kind === "busy" && !quiet && !jsonMode) {
      stderr.write(`[ace] ${reason}; running without the daemon\n`);
    } else if (env.ACE_DEBUG && !jsonMode) {
      stderr.write(`[ace] daemon fallback: ${reason}\n`);
    }
    return { handled: false, fallbackReason: reason };
  }
}
