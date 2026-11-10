import { createServer, connect, type Socket } from "node:net";
import { chmodSync, existsSync, mkdirSync, statSync, unlinkSync, writeFileSync, renameSync } from "node:fs";
import { dirname } from "node:path";
import { randomBytes, timingSafeEqual } from "node:crypto";
import { runAce, resolveRequestRoot } from "./engine.js";
import { IndexStore } from "./index-store.js";
import { ModelPool } from "./model-pool.js";
import { RootWatcher } from "./root-watcher.js";
import { createFakeEmbedder, createTransformersEmbedder } from "./embeddings.js";
import { endpoint, getBuildId, PROTOCOL_VERSION, readMessages, send } from "./daemon-protocol.js";
import { parseArgs } from "./arguments.js";

interface RootState {
  store: IndexStore;
  identity: string;
  version: number;
  lastUsed: number;
  active: boolean;
  /** Null where watching is unsupported or disabled; every request then validates the whole tree. */
  watcher: RootWatcher | null;
  /** When the last full validation finished. */
  lastFullScan: number;
}

/** Read-only commands, which are safe to run again if their first answer may be stale. */
const READ_COMMANDS = new Set(["query", "q", "search", "s", "refs", "r", "locate", "f", "ls", "stats"]);

function isReadCommand(argv: string[]): boolean {
  try {
    return READ_COMMANDS.has(parseArgs(argv).command);
  } catch {
    return false;
  }
}

function closeRoot(state: RootState): void {
  state.watcher?.close();
  state.store.close();
}

function identity(path: string): string {
  try {
    const info = statSync(path);
    return `${info.dev}:${info.ino}`;
  } catch {
    return "";
  }
}

function duration(env: NodeJS.ProcessEnv, key: string, fallback: number): number {
  const value = Number(env[key]);
  return Number.isFinite(value) && value >= 0 && env[key] !== undefined ? value : fallback;
}

function probe(path: string): Promise<boolean> {
  return new Promise(resolve => {
    const socket = connect(path);
    const timer = setTimeout(() => finish(false), 250);
    function finish(live: boolean) {
      clearTimeout(timer);
      socket.destroy();
      resolve(live);
    }
    socket.once("connect", () => finish(true));
    socket.once("error", () => finish(false));
  });
}

function isValidRequest(message: any): boolean {
  return message.type === "request" &&
    typeof message.id === "string" &&
    Array.isArray(message.argv) &&
    message.argv.every((arg: unknown) => typeof arg === "string") &&
    typeof message.cwd === "string" &&
    !!message.env &&
    typeof message.env === "object" &&
    !Array.isArray(message.env) &&
    Object.values(message.env).every(value => typeof value === "string");
}

export async function serve(
  env: NodeJS.ProcessEnv,
  cwd: string,
  foreground = false,
  options: { buildId?: string } = {}
): Promise<void> {
  const location = endpoint(env, cwd);
  mkdirSync(dirname(location.socket), { recursive: true, mode: 0o700 });
  if (!env.ACE_SOCKET) chmodSync(dirname(location.socket), 0o700);
  else if ((statSync(dirname(location.socket)).mode & 0o077) !== 0) {
    throw new Error("ACE socket directory must be private (mode 0700)");
  }

  const token = randomBytes(32).toString("hex");
  const roots = new Map<string, RootState>();
  const queues = new Map<string, Promise<void>>();
  /** The request currently running for each root, so a queued client can say what it waits for. */
  const running = new Map<string, { command: string; started: number }>();
  const sockets = new Set<Socket>();
  const activeSockets = new Set<Socket>();
  const model = new ModelPool({
    env,
    factory: async (name, options) =>
      options.env?.ACE_EMBEDDER === "fake" ? createFakeEmbedder(16) : createTransformersEmbedder(name, options),
    idleMs: duration(env, "ACE_DAEMON_MODEL_IDLE_MS", 300000),
  });
  const buildId = options.buildId ?? getBuildId();
  const started = Date.now();
  let lastRequest = started;
  let active = 0;
  let pending = 0;
  let stopping = false;
  let boundIdentity = "";
  let maxActivePerRoot = 0;
  const rootActiveCounts = new Map<string, number>();
  let validationEntries = 0;
  let validationExits = 0;
  let fastValidations = 0;
  let fullValidations = 0;
  let speculativeReruns = 0;
  const maxPending = duration(env, "ACE_DAEMON_MAX_PENDING", 64);
  let complete!: () => void;
  const done = new Promise<void>(resolve => complete = resolve);

  function startWatcher(root: string): RootWatcher | null {
    // Linux recursive fs.watch registers directories asynchronously and can miss
    // early events; it stays on full validation until a watcher is evaluated there.
    if (process.platform !== "darwin" || env.ACE_DAEMON_WATCH === "0") return null;
    const watcher = new RootWatcher(root);
    return watcher.start() ? watcher : null;
  }

  /**
   * Bring the index up to date for a request. With a live watcher, wait until
   * every earlier file event has arrived, then revalidate only the reported
   * paths. Everything else, and anything uncertain, gets a full validation:
   * the first request, a periodic reconcile, a watcher failure or timeout,
   * directory and configuration changes, and trees small enough that a full
   * walk is faster than the event round trip.
   */
  async function validate(state: RootState, requestEnv: NodeJS.ProcessEnv, speculation: Speculation | null) {
    // Test-only: a write immediately before validation, inside the event delivery
    // delay, which only the cookie wait can observe.
    if (env.ACE_EMBEDDER === "fake" && requestEnv.ACE_TEST_WRITE_BEFORE_VALIDATE) {
      const { path, content } = JSON.parse(requestEnv.ACE_TEST_WRITE_BEFORE_VALIDATE);
      writeFileSync(path, content);
    }
    const start = Date.now();
    const cached = state.store.fileCount;
    const watcher = state.watcher;
    const fastAllowed = !!watcher?.active &&
      requestEnv.ACE_FRESHNESS !== "strict" &&
      state.lastFullScan > 0 &&
      start - state.lastFullScan < duration(env, "ACE_DAEMON_RECONCILE_MS", 300000) &&
      // Below ~1,000 files a full walk (about 14 µs per file on CppSample) beats the
      // cookie round trip. File count is stable, unlike the first, cold scan time.
      cached >= duration(env, "ACE_DAEMON_FAST_MIN_FILES", 1000);
    if (fastAllowed && speculation?.confirmed) {
      const changes = watcher!.takeChanges();
      if (!changes.full) {
        const refreshed = await state.store.refreshPaths(changes.paths);
        if (refreshed) {
          fastValidations++;
          return { indexed: refreshed.indexed, cached, elapsed: Date.now() - start };
        }
      }
    } else if (fastAllowed && speculation) {
      // Answer from the changes recorded so far while the cookie is in flight;
      // the caller reruns the command if the cookie reveals anything newer.
      const synced = watcher!.sync(1000);
      const changes = watcher!.takeChanges();
      if (!changes.full) {
        const refreshed = await state.store.refreshPaths(changes.paths);
        if (refreshed) {
          fastValidations++;
          speculation.pending = { watcher: watcher!, synced };
          return { indexed: refreshed.indexed, cached, elapsed: Date.now() - start };
        }
      }
    } else if (fastAllowed && await watcher!.sync(1000)) {
      const changes = watcher!.takeChanges();
      if (!changes.full) {
        const refreshed = await state.store.refreshPaths(changes.paths);
        if (refreshed) {
          fastValidations++;
          return { indexed: refreshed.indexed, cached, elapsed: Date.now() - start };
        }
      }
    }
    // The full walk below covers every change recorded so far.
    watcher?.takeChanges();
    fullValidations++;
    const init = await state.store.init();
    state.lastFullScan = Date.now();
    return init;
  }

  interface Speculation {
    /** Set by validate when it answered before the cookie arrived. */
    pending?: { watcher: RootWatcher; synced: Promise<boolean> };
    /** A rerun after the cookie arrived: every earlier event is already recorded. */
    confirmed?: boolean;
  }

  function log(message: string) {
    if (foreground || env.ACE_DEBUG) process.stderr.write(`[ace daemon] ${message}\n`);
  }

  /** Always written to daemon.log: slow and abandoned requests are what a hang report needs. */
  function note(message: string) {
    process.stderr.write(`[ace daemon] ${new Date().toISOString()} ${message}\n`);
  }

  function reply(socket: Socket, value: unknown) {
    if (socket.destroyed) return;
    try {
      send(socket, value);
    } catch (error) {
      try {
        send(socket, { type: "error", code: "message_too_large", message: (error as Error).message });
        socket.end();
      } catch {
        socket.destroy();
      }
    }
  }

  // Send a final message and close the connection.
  function replyAndEnd(socket: Socket, value: unknown) {
    reply(socket, value);
    socket.end();
  }

  function status() {
    return {
      running: true,
      endpoint: location.socket,
      pid: process.pid,
      buildId,
      uptimeMs: Date.now() - started,
      rootsOpen: roots.size,
      rss: process.memoryUsage().rss,
      ...model.status(),
      activeRequests: active,
      pendingRequests: pending,
      maxActivePerRoot,
      validationEntries,
      validationExits,
      rootsWatched: [...roots.values()].filter(state => state.watcher?.active).length,
      fastValidations,
      fullValidations,
      speculativeReruns,
    };
  }

  async function finalize() {
    if (!stopping || active || pending) return;
    for (const socket of sockets) socket.end();
    for (const state of roots.values()) closeRoot(state);
    roots.clear();
    await model.close();
    try {
      if (identity(location.socket) === boundIdentity) unlinkSync(location.socket);
    } catch { /* already closed */ }
    // A replacement daemon may already own the token, so retain the user-only file.
    clearInterval(sweepTimer);
    process.off("SIGTERM", shutdown);
    process.off("SIGINT", shutdown);
    complete();
  }

  function shutdown() {
    if (stopping) return;
    stopping = true;
    log("draining");
    server.close();
    for (const socket of sockets) if (!activeSockets.has(socket)) socket.end();
    void finalize();
  }

  const server = createServer(socket => {
    sockets.add(socket);
    let authenticated = false;
    let used = false;
    const timer = setTimeout(() => socket.destroy(), 2000);
    socket.on("error", () => {});
    socket.on("close", () => {
      clearTimeout(timer);
      sockets.delete(socket);
    });

    readMessages(socket, message => {
      if (!authenticated) {
        const supplied = typeof message.token === "string" ? Buffer.from(message.token) : Buffer.alloc(0);
        const expected = Buffer.from(token);
        if (
          message.type !== "hello" ||
          message.version !== PROTOCOL_VERSION ||
          supplied.length !== expected.length ||
          !timingSafeEqual(supplied, expected)
        ) {
          replyAndEnd(socket, { type: "error", code: "auth", message: "invalid handshake or token" });
          return;
        }
        if (message.buildId !== buildId) {
          replyAndEnd(socket, { type: "restart", code: "restart" });
          shutdown();
          return;
        }
        if (stopping) {
          replyAndEnd(socket, { type: "restart", code: "restart" });
          return;
        }
        authenticated = true;
        reply(socket, { type: "ready" });
        return;
      }

      if (used) {
        replyAndEnd(socket, { type: "error", code: "protocol", message: "one request per connection" });
        return;
      }
      used = true;
      clearTimeout(timer);
      lastRequest = Date.now();

      if (message.type === "status" || message.type === "stop") {
        replyAndEnd(socket, { type: "response", id: message.id, data: status() });
        if (message.type === "stop") shutdown();
        return;
      }
      if (!isValidRequest(message)) {
        replyAndEnd(socket, { type: "error", code: "protocol", message: "invalid request" });
        return;
      }
      if (stopping) {
        replyAndEnd(socket, { type: "restart" });
        return;
      }
      if (pending >= maxPending) {
        replyAndEnd(socket, { type: "error", code: "busy", retryable: true });
        return;
      }
      lastRequest = Date.now();
      pending++;
      activeSockets.add(socket);
      void execute(socket, message).catch(error => {
        log((error as Error).stack || String(error));
        replyAndEnd(socket, { type: "error", code: "internal", message: String(error) });
      });
    }, error => {
      reply(socket, { type: "error", code: "protocol", message: error.message });
      socket.destroySoon();
    });
  });

  async function execute(socket: Socket, request: any) {
    const requestEnvironment: NodeJS.ProcessEnv = request.env;
    let key = `invalid:${request.id}`;
    try {
      const resolved = await resolveRequestRoot(request);
      key = `${resolved.root}\0${resolved.indexPath}`;
    } catch { /* engine renders errors */ }

    let command = "ace";
    try {
      command = parseArgs(request.argv).command;
    } catch { /* engine renders errors */ }

    // Requests for the same root run one at a time, in arrival order. Tell a
    // client that has to wait what it waits for; it may run without the daemon.
    const previous = queues.get(key) || Promise.resolve();
    if (queues.has(key)) {
      const current = running.get(key);
      reply(socket, {
        type: "queued",
        id: request.id,
        command: current?.command ?? null,
        runningMs: current ? Date.now() - current.started : 0,
      });
    }
    let releaseQueue!: () => void;
    const tail = new Promise<void>(resolve => releaseQueue = resolve);
    queues.set(key, tail);
    await previous;
    pending--;
    if (socket.destroyed) {
      activeSockets.delete(socket);
      releaseQueue();
      if (queues.get(key) === tail) queues.delete(key);
      if (stopping) await finalize();
      return;
    }

    active++;
    const started = Date.now();
    running.set(key, { command, started });
    reply(socket, { type: "started", id: request.id });
    // Nobody reads the answer once the client is gone: stop long work at the
    // next file or embedding batch so later requests for this root can run.
    const controller = new AbortController();
    const abandon = () => controller.abort(new Error("client disconnected"));
    socket.once("close", abandon);
    const progress = {
      write(text: string | Uint8Array) {
        reply(socket, { type: "progress", id: request.id, text: String(text) });
      },
    };
    const rootActive = (rootActiveCounts.get(key) || 0) + 1;
    rootActiveCounts.set(key, rootActive);
    maxActivePerRoot = Math.max(maxActivePerRoot, rootActive);
    let stdout = "";
    let stderr = "";
    const out = { write(text: string) { stdout += text; }, isTTY: !!request.stdoutTTY };
    const err = { write(text: string) { stderr += text; }, isTTY: !!request.stderrTTY };
    const leases: Array<{ release(): void }> = [];
    try {
      // Test-only delay makes queue saturation/validation ownership observable.
      if (env.ACE_EMBEDDER === "fake" && env.ACE_DAEMON_TEST_REQUEST_DELAY_MS) {
        await new Promise(resolve => setTimeout(resolve, duration(env, "ACE_DAEMON_TEST_REQUEST_DELAY_MS", 0)));
      }
      const run = (speculation: Speculation | null) => runAce({
        ...request,
        env: requestEnvironment,
        stdout: out,
        stderr: err,
        progress,
        signal: controller.signal,
        runtime: {
          getStore: async (root, quiet, initialize, requestEnv, _stderr, hooks) => {
            let state = roots.get(key);
            // Reopen when the index file was deleted or replaced under us.
            if (state && (!identity(state.store.indexPath) || identity(state.store.indexPath) !== state.identity)) {
              closeRoot(state);
              roots.delete(key);
              state = undefined;
            }
            if (!state) {
              const store = new IndexStore(root, { quiet, env: requestEnv, cwd: request.cwd, cacheDense: true, stderr: err });
              state = {
                store,
                identity: identity(store.indexPath),
                version: store.dataVersion,
                lastUsed: Date.now(),
                active: true,
                watcher: startWatcher(store.projectPath),
                lastFullScan: 0,
              };
              roots.set(key, state);
            }
            state.active = true;
            state.lastUsed = Date.now();
            // data_version changes when another connection (a one-shot ace) wrote the database.
            const version = state.store.dataVersion;
            if (version !== state.version) state.store.invalidateCaches();
            state.version = version;
            state.store.configureRequest({
              quiet,
              stderr: err,
              onIndexProgress: hooks.onIndexProgress,
              signal: hooks.signal,
            });
            validationEntries++;
            try {
              const init = initialize
                ? await validate(state, requestEnv, speculation)
                : { indexed: 0, cached: state.store.fileCount, elapsed: 0 };
              return { store: state.store, init };
            } finally {
              validationExits++;
            }
          },
          embedderFactory: async (name, options) => {
            const lease = await model.acquire(name, { ...options, env: options.env ?? requestEnvironment });
            leases.push(lease);
            return lease.embedder;
          },
        },
      });
      const speculation: Speculation | null = isReadCommand(request.argv) ? {} : null;
      let exitCode = await run(speculation);
      if (speculation?.pending) {
        const { watcher, synced } = speculation.pending;
        const confirmed = await synced;
        if (!confirmed || watcher.hasChanges) {
          // A change arrived before the cookie, or the cookie never did: the
          // first answer may be stale. Without a cookie, validate syncs again.
          speculativeReruns++;
          stdout = "";
          stderr = "";
          exitCode = await run(confirmed ? { confirmed: true } : null);
        }
      }
      reply(socket, { type: "response", id: request.id, stdout, stderr, exitCode });
    } finally {
      try {
        for (const lease of leases) lease.release();
        const state = roots.get(key);
        if (state) {
          state.active = false;
          state.lastUsed = Date.now();
          try {
            const version = state.store.dataVersion;
            if (version !== state.version) state.store.invalidateCaches();
            state.version = version;
          } catch (error) {
            roots.delete(key);
            try {
              closeRoot(state);
            } catch { /* failed connection */ }
            log(`discarding failed root: ${String(error)}`);
          }
        }
      } finally {
        socket.off("close", abandon);
        if (running.get(key)?.started === started) running.delete(key);
        const seconds = (Date.now() - started) / 1000;
        if (controller.signal.aborted) {
          note(`${command} in ${request.cwd}: client disconnected; request ended after ${seconds.toFixed(1)}s`);
        } else if (seconds >= 10) {
          note(`${command} in ${request.cwd}: ${seconds.toFixed(1)}s`);
        }
        rootActiveCounts.set(key, (rootActiveCounts.get(key) || 1) - 1);
        if (!rootActiveCounts.get(key)) rootActiveCounts.delete(key);
        active--;
        lastRequest = Date.now();
        activeSockets.delete(socket);
        socket.end();
        releaseQueue();
        if (queues.get(key) === tail) queues.delete(key);
        if (stopping) await finalize();
      }
    }
  }

  // Binding the socket is the singleton lock. A socket file with no listener is stale.
  async function bind(): Promise<boolean> {
    try {
      await new Promise<void>((resolve, reject) => {
        server.once("error", reject);
        server.listen(location.socket, () => {
          server.removeListener("error", reject);
          resolve();
        });
      });
      return true;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EADDRINUSE") throw error;
      const staleIdentity = identity(location.socket);
      if (await probe(location.socket)) return false;
      if (identity(location.socket) === staleIdentity) {
        try {
          unlinkSync(location.socket);
        } catch { /* removed by another starter */ }
      }
      return bind();
    }
  }

  const sweepInterval = Math.max(10, Math.min(
    1000,
    duration(env, "ACE_DAEMON_MODEL_IDLE_MS", 300000),
    duration(env, "ACE_DAEMON_ROOT_IDLE_MS", 600000),
    duration(env, "ACE_DAEMON_IDLE_MS", 1800000)
  ));
  const sweepTimer = setInterval(() => {
    const now = Date.now();
    for (const [key, state] of roots) {
      if (state.active || queues.has(key)) continue;
      // A deleted root closes at once rather than after the idle timeout.
      if (now - state.lastUsed >= duration(env, "ACE_DAEMON_ROOT_IDLE_MS", 600000) || !existsSync(state.store.projectPath)) {
        closeRoot(state);
        roots.delete(key);
      }
    }
    void model.sweep().catch(error => log(String(error)));
    if (!active && !pending && now - lastRequest >= duration(env, "ACE_DAEMON_IDLE_MS", 1800000)) shutdown();
  }, sweepInterval);

  try {
    if (!await bind()) {
      clearInterval(sweepTimer);
      return;
    }
    boundIdentity = identity(location.socket);
    chmodSync(location.socket, 0o600);
    const tokenTemporary = `${location.token}.${process.pid}.${randomBytes(8).toString("hex")}.tmp`;
    try {
      writeFileSync(tokenTemporary, token + "\n", { mode: 0o600, flag: "wx" });
      renameSync(tokenTemporary, location.token);
    } finally {
      try {
        unlinkSync(tokenTemporary);
      } catch { /* renamed */ }
    }
    server.on("error", error => {
      log(String(error));
      shutdown();
    });
    process.on("SIGTERM", shutdown);
    process.on("SIGINT", shutdown);
    log(`listening ${location.socket}`);
    await done;
  } catch (error) {
    clearInterval(sweepTimer);
    server.close();
    await model.close();
    throw error;
  }
}
