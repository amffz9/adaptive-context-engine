import assert from "node:assert/strict";
import { execFile as execFileCb, spawn } from "node:child_process";
import { createConnection } from "node:net";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  rename,
  rm,
  stat,
  unlink,
  utimes,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test, { after } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";

import { copyWebFixture } from "./helpers.mjs";

const execFile = promisify(execFileCb);
const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const cliPath = resolve(repoRoot, "dist/cli.js");
const fakeEmbedder = { ACE_EMBEDDER: "fake" };
const trackedDaemonPids = new Set();

after(() => {
  for (const pid of trackedDaemonPids) {
    assert.equal(isAlive(pid), false, `daemon process ${pid} remained after daemon.test.mjs`);
  }
});

function withoutDaemonOptOut(overrides = {}) {
  const env = { ...process.env };
  delete env.ACE_NO_DAEMON;
  return { ...env, ...overrides };
}

async function execAce(cwd, args, env, timeout = 20_000) {
  try {
    const result = await execFile(process.execPath, [cliPath, ...args], {
      cwd,
      env,
      timeout,
      maxBuffer: 16 * 1024 * 1024,
    });
    return { code: 0, stdout: result.stdout, stderr: result.stderr };
  } catch (error) {
    return {
      code: typeof error.code === "number" ? error.code : 1,
      stdout: error.stdout ?? "",
      stderr: error.stderr ?? "",
    };
  }
}

async function waitFor(predicate, message, timeout = 3_000) {
  const deadline = Date.now() + timeout;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const value = await predicate();
      if (value) return value;
    } catch (error) {
      lastError = error;
    }
    await new Promise((resolveDelay) => setTimeout(resolveDelay, 25));
  }
  assert.fail(`${message}${lastError ? `: ${lastError.message}` : ""}`);
}

function isAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

function parseStatus(result) {
  assert.equal(result.code, 0, result.stderr || result.stdout);
  const parsed = JSON.parse(result.stdout);
  const status = parsed.data ?? parsed;
  if (Number.isInteger(status.pid)) trackedDaemonPids.add(status.pid);
  return status;
}

async function makeHarness(t, extraEnv = {}) {
  const base = await mkdtemp(join(tmpdir(), "ace-daemon-test-"));
  const root = join(base, "project");
  const indexDir = join(base, "indexes");
  const runtimeDir = join(base, "runtime");
  const homeDir = join(base, "home");
  const socket = join(runtimeDir, "daemon.sock");
  await Promise.all([
    copyWebFixture(root),
    mkdir(indexDir, { recursive: true }),
    mkdir(runtimeDir, { recursive: true, mode: 0o700 }),
    mkdir(homeDir, { recursive: true }),
  ]);

  const env = withoutDaemonOptOut({
    ...fakeEmbedder,
    HOME: homeDir,
    XDG_CACHE_HOME: join(base, "cache"),
    XDG_RUNTIME_DIR: runtimeDir,
    ACE_SOCKET: socket,
    ACE_INDEX_DIR: indexDir,
    ACE_DAEMON_IDLE_MS: "60000",
    ...extraEnv,
  });
  let daemonPid;

  const run = (args, options = {}) => execAce(options.cwd ?? root, args, {
    ...env,
    ...(options.env ?? {}),
  }, options.timeout);
  const status = async () => {
    const result = await run(["daemon", "status", "--json"]);
    const value = parseStatus(result);
    daemonPid = value.pid ?? daemonPid;
    return value;
  };

  t.after(async () => {
    const before = await run(["daemon", "status", "--json"]);
    if (before.code === 0) {
      try {
        daemonPid = parseStatus(before).pid ?? daemonPid;
      } catch {}
      await run(["daemon", "stop"]);
    }
    if (daemonPid) {
      try {
        await waitFor(() => !isAlive(daemonPid), `daemon ${daemonPid} did not stop`, 1_000);
      } catch {
        if (isAlive(daemonPid)) process.kill(daemonPid, "SIGTERM");
        await waitFor(() => !isAlive(daemonPid), `daemon ${daemonPid} leaked`, 3_000);
      }
    }
    await rm(base, { recursive: true, force: true });
  });

  return { base, root, indexDir, runtimeDir, homeDir, socket, env, run, status };
}

function tokenPathForSocket(socket) {
  return socket.endsWith(".sock") ? `${socket.slice(0, -5)}.token` : `${socket}.token`;
}

async function socketExchange(socketPath, messages) {
  return new Promise((resolveExchange, rejectExchange) => {
    const socket = createConnection(socketPath);
    let text = "";
    const replies = [];
    socket.setEncoding("utf8");
    socket.on("connect", () => {
      for (const message of messages) socket.write(`${JSON.stringify(message)}\n`);
    });
    socket.on("data", (chunk) => {
      text += chunk;
      let newline;
      while ((newline = text.indexOf("\n")) >= 0) {
        const line = text.slice(0, newline);
        text = text.slice(newline + 1);
        if (line) replies.push(JSON.parse(line));
      }
      if (replies.length >= messages.length) {
        socket.end();
        resolveExchange(replies);
      }
    });
    socket.on("end", () => resolveExchange(replies));
    socket.on("error", rejectExchange);
  });
}

async function sendOversizedMessage(socketPath, token, buildId) {
  return new Promise((resolveReply, rejectReply) => {
    const socket = createConnection(socketPath);
    let text = "";
    let settled = false;
    const finish = (message) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolveReply(message);
    };
    socket.setEncoding("utf8");
    socket.on("connect", () => socket.write(`${JSON.stringify({
      type: "hello", version: 1, buildId, token,
    })}\n`));
    socket.on("data", (chunk) => {
      text += chunk;
      let newline;
      while ((newline = text.indexOf("\n")) >= 0) {
        const message = JSON.parse(text.slice(0, newline));
        text = text.slice(newline + 1);
        if (message.type === "ready") {
          socket.write(`${JSON.stringify({ payload: "x".repeat(16 * 1024 * 1024) })}\n`);
        } else {
          finish(message);
        }
      }
    });
    socket.on("error", (error) => finish({
      type: "error", code: error.code ?? "transport", message: error.message,
    }));
    socket.on("end", () => {
      if (!settled && text) rejectReply(new Error(`socket ended with partial reply: ${text.slice(0, 100)}`));
    });
  });
}

function normalizeVolatile(value) {
  if (Array.isArray(value)) return value.map(normalizeVolatile);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value)
    // Every *Ms field is a wall-clock timing (elapsed, cache, embed phases).
    .filter(([key]) => !key.endsWith("Ms"))
    .map(([key, child]) => [key, normalizeVolatile(child)]));
}

test("daemon output matches in-process output for every routed command", async (t) => {
  const h = await makeHarness(t);
  const localIndexes = join(h.base, "local-indexes");
  await mkdir(localIndexes);
  await writeFile(join(h.root, "refs.ts"),
    "export function daemonTarget() {}\nexport function caller() { daemonTarget(); }\n");

  const localEnv = { ACE_NO_DAEMON: "1", ACE_INDEX_DIR: localIndexes };
  // Seed separate but identical indexes so first-index notices and prior writes do not
  // make one execution observe the other one's state.
  const localWarm = await h.run(["stats", "--quiet"], { env: localEnv });
  assert.equal(localWarm.code, 0, localWarm.stderr);
  const localEmbedded = await h.run(["embed", "--quiet"], {
    env: localEnv,
    timeout: 30_000,
  });
  assert.equal(localEmbedded.code, 0, localEmbedded.stderr);
  const daemonWarm = await h.run(["stats", "--quiet"]);
  assert.equal(daemonWarm.code, 0, daemonWarm.stderr);
  const daemonEmbedded = await h.run(["embed", "--quiet"], { timeout: 30_000 });
  assert.equal(daemonEmbedded.code, 0, daemonEmbedded.stderr);

  const commands = [
    ["query", "daemon target", "--no-embed", "--quiet"],
    ["query", "daemon target", "--quiet"],
    ["search", "daemonTarget", "--exact", "--quiet"],
    ["refs", "daemonTarget", "--exact", "--quiet"],
    ["locate", "refs.ts", "--quiet"],
    ["inspect", "refs.ts", "--level", "L1", "--quiet"],
    ["ls", "--tree", "--quiet"],
    ["stats", "--quiet"],
    ["reindex", "--quiet"],
    ["embed", "--quiet"],
    ["search", "missingDaemonSymbol", "--exact", "--quiet"],
    ["locate", "refs", "--exact", "--quiet"],
    ["inspect", "missing-daemon-file.ts", "--quiet"],
  ];

  for (const command of commands) {
    for (const json of [false, true]) {
      const args = json ? [...command, "--json"] : command;
      const local = await h.run(args, { env: localEnv, timeout: 30_000 });
      const daemon = await h.run(args, { timeout: 30_000 });
      assert.equal(daemon.code, local.code, `${args.join(" ")} exit code`);
      assert.equal(daemon.stderr, local.stderr, `${args.join(" ")} stderr`);
      if (json) {
        assert.deepEqual(
          normalizeVolatile(JSON.parse(daemon.stdout)),
          normalizeVolatile(JSON.parse(local.stdout)),
          `${args.join(" ")} JSON stdout`,
        );
      } else if (command[0] === "embed" || command[0] === "reindex") {
        assert.equal(
          daemon.stdout.replace(/\b\d+(?:\.\d+)?\s*m?s\b/g, "<time>"),
          local.stdout.replace(/\b\d+(?:\.\d+)?\s*m?s\b/g, "<time>"),
          `${args.join(" ")} stdout`,
        );
      } else {
        assert.equal(daemon.stdout, local.stdout, `${args.join(" ")} stdout`);
      }
    }
  }
});

test("auto-start, reuse, simultaneous first clients, and stale socket recovery", async (t) => {
  const h = await makeHarness(t);
  await writeFile(h.socket, "stale socket");

  const [first, second] = await Promise.all([
    h.run(["stats", "--json", "--quiet"]),
    h.run(["locate", "index.html", "--json", "--quiet"]),
  ]);
  assert.equal(first.code, 0, first.stderr);
  assert.equal(second.code, 0, second.stderr);
  const initialStatus = await h.status();
  assert.equal(initialStatus.endpoint, h.socket);
  assert.ok(initialStatus.pid > 0);
  assert.equal((await stat(h.runtimeDir)).mode & 0o777, 0o700);
  assert.equal((await stat(h.socket)).mode & 0o777, 0o600);
  assert.equal((await stat(tokenPathForSocket(h.socket))).mode & 0o777, 0o600);

  const reused = await h.run(["stats", "--json", "--quiet"]);
  assert.equal(reused.code, 0, reused.stderr);
  assert.equal((await h.status()).pid, initialStatus.pid);
  const inlineJson = await h.run(["daemon", "status", "--json=true"]);
  assert.equal(JSON.parse(inlineJson.stdout).pid, initialStatus.pid);
});

test("socket paths containing protocol error words still auto-start", async (t) => {
  const h = await makeHarness(t);
  const socket = join(h.base, "busy-protocol", "a.sock");
  assert.ok(Buffer.byteLength(socket) < 100, `test socket path is too long: ${socket}`);
  // Mutate the harness's own environment so its registered cleanup hook owns
  // this alternate endpoint and records/stops its process.
  h.env.ACE_SOCKET = socket;
  const result = await h.run(["stats", "--json", "--quiet"]);
  assert.equal(result.code, 0, result.stderr);
  assert.equal(JSON.parse(result.stdout).diagnostics, undefined);
  const status = await h.status();
  assert.equal(status.endpoint, socket);
});

test("an unsafe existing socket directory is never chmodded", async (t) => {
  const h = await makeHarness(t);
  const unsafe = join(h.base, "shared-runtime");
  await mkdir(unsafe, { mode: 0o755 });
  await chmod(unsafe, 0o755);
  const before = (await stat(unsafe)).mode & 0o777;
  const result = await h.run(["stats", "--json=true", "--quiet"], {
    env: { ACE_SOCKET: join(unsafe, "daemon.sock"), ACE_DEBUG: "1" },
  });
  assert.equal(result.code, 0, result.stderr);
  assert.equal(result.stderr, "");
  const envelope = JSON.parse(result.stdout);
  assert.match(JSON.stringify(envelope.diagnostics), /daemon/i);
  assert.equal((await stat(unsafe)).mode & 0o777, before);
  await assert.rejects(stat(join(unsafe, "daemon.sock")));
});

test("wrong token is rejected and a build mismatch drains then restarts", async (t) => {
  const h = await makeHarness(t);
  await h.run(["stats", "--quiet"]);
  const before = await h.status();
  const token = (await readFile(tokenPathForSocket(h.socket), "utf8")).trim();

  const wrong = await socketExchange(h.socket, [{
    type: "hello", protocol: 1, version: 1, buildId: before.buildId, token: `${token}wrong`,
  }]);
  assert.ok(wrong.some((reply) => reply.type === "error" || ["auth", "unauthorized"].includes(reply.code)));

  const oversized = await sendOversizedMessage(h.socket, token, before.buildId);
  assert.equal(oversized.type, "error");
  assert.match(`${oversized.code} ${oversized.message}`,
    /protocol|16 MB|message exceeds|EPIPE|ECONNRESET|broken pipe/i);
  assert.equal((await h.status()).pid, before.pid, "oversized message crashed daemon");

  const mismatch = await socketExchange(h.socket, [{
    type: "hello", protocol: 1, version: 1, buildId: `${before.buildId}-old`, token,
  }]);
  assert.ok(mismatch.some((reply) => reply.type === "restart" || reply.code === "restart"));
  await waitFor(() => !isAlive(before.pid), "build-mismatched daemon did not exit");

  const retried = await h.run(["stats", "--json", "--quiet"]);
  assert.equal(retried.code, 0, retried.stderr);
  assert.notEqual((await h.status()).pid, before.pid);
});

test("client automatically replaces a daemon with an old build ID", async (t) => {
  const h = await makeHarness(t);
  const serverUrl = pathToFileURL(resolve(repoRoot, "dist/daemon-server.js")).href;
  const source = `import { serve } from ${JSON.stringify(serverUrl)}; await serve(process.env, process.cwd(), false, { buildId: "old-build" });`;
  const old = spawn(process.execPath, ["--input-type=module", "-e", source], {
    cwd: h.root,
    env: h.env,
    stdio: ["ignore", "ignore", "pipe"],
    windowsHide: true,
  });
  if (Number.isInteger(old.pid)) trackedDaemonPids.add(old.pid);
  let oldStderr = "";
  old.stderr.setEncoding("utf8");
  old.stderr.on("data", (chunk) => { oldStderr += chunk; });
  t.after(async () => {
    if (isAlive(old.pid)) process.kill(old.pid, "SIGTERM");
    await waitFor(() => !isAlive(old.pid), `old-build daemon ${old.pid} leaked: ${oldStderr}`);
  });
  await waitFor(async () => {
    try {
      await Promise.all([stat(h.socket), stat(tokenPathForSocket(h.socket))]);
      return true;
    } catch {
      if (old.exitCode !== null) throw new Error(`old daemon exited ${old.exitCode}: ${oldStderr}`);
      return false;
    }
  }, "old-build daemon did not start");

  const routed = await h.run(["stats", "--json", "--quiet"]);
  assert.equal(routed.code, 0, routed.stderr);
  assert.equal(JSON.parse(routed.stdout).diagnostics, undefined);
  await waitFor(() => !isAlive(old.pid), "old-build daemon did not drain");
  assert.notEqual((await h.status()).pid, old.pid);
});

test("concurrent same-root and different-root clients succeed", async (t) => {
  const h = await makeHarness(t, { ACE_DAEMON_TEST_REQUEST_DELAY_MS: "40" });
  const other = join(h.base, "other-project");
  await copyWebFixture(other);
  const requests = [
    h.run(["search", "helper", "--json", "--quiet"]),
    h.run(["stats", "--json", "--quiet"]),
    h.run(["locate", "index.html", "--json", "--quiet"]),
    h.run(["search", "helper", "--json", "--quiet"], { cwd: other }),
    h.run(["stats", "--json", "--quiet"], { cwd: other }),
  ];
  for (const result of await Promise.all(requests)) assert.equal(result.code, 0, result.stderr);
  const status = await h.status();
  assert.ok(status.rootsOpen >= 2);
  assert.equal(status.maxActivePerRoot, 1);
  assert.equal(status.validationEntries, status.validationExits);
});

test("concurrent hybrid requests initialize once, unload, and reload", async (t) => {
  const h = await makeHarness(t, { ACE_DAEMON_MODEL_IDLE_MS: "80" });
  const other = join(h.base, "other-project");
  await copyWebFixture(other);

  for (const cwd of [h.root, other]) {
    const embedded = await h.run(["embed", "--quiet"], {
      cwd,
      env: { ACE_NO_DAEMON: "1" },
      timeout: 30_000,
    });
    assert.equal(embedded.code, 0, embedded.stderr);
  }
  const [one, two] = await Promise.all([
    h.run(["query", "helper function", "--json", "--quiet"]),
    h.run(["query", "helper function", "--json", "--quiet"], { cwd: other }),
  ]);
  assert.equal(one.code, 0, one.stderr);
  assert.equal(two.code, 0, two.stderr);
  assert.equal((await h.status()).modelLoads, 1);

  await waitFor(async () => (await h.status()).modelLoaded === false,
    "embedding model did not unload after idle", 2_000);
  const reloaded = await h.run(["query", "helper function", "--json", "--quiet"]);
  assert.equal(reloaded.code, 0, reloaded.stderr);
  assert.equal((await h.status()).modelLoads, 2);
});

test("a long-lived daemon store notices changed macro rules", async (t) => {
  const h = await makeHarness(t);
  await writeFile(join(h.root, "compat.h"), "#define Cpp11(x) x\n");
  await writeFile(join(h.root, "consumer.h"), "enum class Other Cpp11(: int) { A, B };\n");
  const args = ["search", "Other", "--exact", "--kinds", "enum", "--quiet"];
  const before = await h.run(args);
  assert.equal(before.code, 0, before.stderr);
  assert.match(before.stdout, /enum Other/);

  await writeFile(join(h.root, "compat.h"), "#define Cpp11(x) int x\n");
  const after = await h.run(args);
  assert.equal(after.code, 4, after.stdout);
});

test("client recovers when the daemon is killed mid-session", async (t) => {
  const h = await makeHarness(t, { ACE_DAEMON_TEST_REQUEST_DELAY_MS: "400" });
  await h.run(["stats", "--quiet"]);
  const before = await h.status();
  const pending = h.run(["search", "helper", "--json", "--quiet"]);
  await waitFor(async () => (await h.status()).activeRequests === 1,
    "request did not become active");
  process.kill(before.pid, "SIGKILL");
  await waitFor(() => !isAlive(before.pid), "killed daemon remained alive");

  const recovered = await pending;
  assert.equal(recovered.code, 0, recovered.stderr);
  const envelope = JSON.parse(recovered.stdout);
  assert.ok(envelope.data);
  assert.notEqual((await h.status()).pid, before.pid);
});

async function sendThenDisconnect(socketPath, token, buildId, request) {
  await new Promise((resolveDisconnect, rejectDisconnect) => {
    const socket = createConnection(socketPath);
    let text = "";
    socket.setEncoding("utf8");
    socket.on("connect", () => socket.write(`${JSON.stringify({
      type: "hello", version: 1, buildId, token,
    })}\n`));
    socket.on("data", (chunk) => {
      text += chunk;
      if (!text.includes("\n")) return;
      const message = JSON.parse(text.slice(0, text.indexOf("\n")));
      if (message.type !== "ready") {
        rejectDisconnect(new Error(`unexpected handshake ${JSON.stringify(message)}`));
        socket.destroy();
        return;
      }
      socket.write(`${JSON.stringify(request)}\n`, () => {
        socket.destroy();
        resolveDisconnect();
      });
    });
    socket.on("error", rejectDisconnect);
  });
}

test("a disconnected queued client is discarded before validation", async (t) => {
  const h = await makeHarness(t, { ACE_DAEMON_TEST_REQUEST_DELAY_MS: "300" });
  await h.run(["stats", "--quiet"]);
  const before = await h.status();
  const token = (await readFile(tokenPathForSocket(h.socket), "utf8")).trim();
  const active = h.run(["stats", "--quiet"]);
  await waitFor(async () => (await h.status()).activeRequests === 1,
    "first request did not become active");
  const env = Object.fromEntries(Object.entries(h.env)
    .filter(([key, value]) => value !== undefined &&
      (key.startsWith("ACE_") || key.startsWith("XDG_") || key === "HOME")));
  await sendThenDisconnect(h.socket, token, before.buildId, {
    type: "request",
    id: "disconnect",
    argv: [process.execPath, cliPath, "stats", "--quiet"],
    cwd: h.root,
    env,
    stdoutTTY: false,
    stderrTTY: false,
  });
  assert.equal((await active).code, 0);
  await waitFor(async () => (await h.status()).pendingRequests === 0,
    "disconnected request remained queued");
  const after = await h.status();
  assert.equal(after.validationEntries, before.validationEntries + 1);
  assert.equal(after.validationEntries, after.validationExits);
});

async function findDatabase(indexDir) {
  const entries = await readdir(indexDir, { recursive: true });
  const relative = entries.find((entry) => entry.endsWith("index.db"));
  assert.ok(relative, `no index.db below ${indexDir}`);
  return join(indexDir, relative);
}

test("deleted and replaced index files are reopened", async (t) => {
  const h = await makeHarness(t);
  await h.run(["stats", "--quiet"]);
  const database = await findDatabase(h.indexDir);
  await unlink(database);
  for (const suffix of ["-wal", "-shm"]) await rm(`${database}${suffix}`, { force: true });

  const recreated = await h.run(["search", "helper", "--json", "--quiet"]);
  assert.equal(recreated.code, 0, recreated.stderr);
  assert.ok((await stat(database)).isFile());

  const replacementBase = join(h.base, "replacement-indexes");
  await mkdir(replacementBase);
  await writeFile(join(h.root, "replacement.ts"), "export function replacementOnly() {}\n");
  const outside = await h.run(["search", "replacementOnly", "--json", "--quiet"], {
    env: { ACE_NO_DAEMON: "1", ACE_INDEX_DIR: replacementBase },
  });
  assert.equal(outside.code, 0, outside.stderr);
  const replacement = await findDatabase(replacementBase);
  await rename(replacement, database);
  const reopened = await h.run(["search", "replacementOnly", "--json", "--quiet"]);
  assert.equal(reopened.code, 0, reopened.stderr);
});

test("daemon observes an in-process writer through data_version", async (t) => {
  const h = await makeHarness(t);
  await h.run(["stats", "--quiet"]);
  await writeFile(join(h.root, "external.ts"), "export function externalWriteVisible() {}\n");
  const outside = await h.run(["reindex", "--quiet"], { env: { ACE_NO_DAEMON: "1" } });
  assert.equal(outside.code, 0, outside.stderr);
  const visible = await h.run(["search", "externalWriteVisible", "--exact", "--json", "--quiet"]);
  assert.equal(visible.code, 0, visible.stderr);
});

test("outside embedding writes invalidate the daemon's packed vector cache", async (t) => {
  const h = await makeHarness(t);
  await writeFile(join(h.root, "initial-vector.ts"),
    "/** red green blue */\nexport function initialVector() {}\n");
  const seeded = await h.run(["embed", "--force", "--quiet"], {
    env: { ACE_NO_DAEMON: "1" },
    timeout: 30_000,
  });
  assert.equal(seeded.code, 0, seeded.stderr);

  const warmed = await h.run([
    "query", "red green blue", "--embed-only", "--json", "--quiet",
  ]);
  assert.equal(warmed.code, 0, warmed.stderr);

  const addedPath = join(h.root, "added-vector.ts");
  await writeFile(addedPath,
    "/** zebra quokka wombat platypus */\nexport function addedAfterCacheWarm() {}\n");
  const future = new Date(Date.now() + 5_000);
  await utimes(addedPath, future, future);
  const outside = await h.run(["embed", "--force", "--quiet"], {
    env: { ACE_NO_DAEMON: "1" },
    timeout: 30_000,
  });
  assert.equal(outside.code, 0, outside.stderr);

  const args = [
    "query", "zebra quokka wombat platypus", "--embed-only", "--json", "--quiet",
  ];
  const oneShot = await h.run(args, { env: { ACE_NO_DAEMON: "1" } });
  const daemon = await h.run(args);
  assert.equal(daemon.code, oneShot.code, daemon.stderr);
  assert.deepEqual(normalizeVolatile(JSON.parse(daemon.stdout)),
    normalizeVolatile(JSON.parse(oneShot.stdout)));
  assert.match(daemon.stdout, /addedAfterCacheWarm/);
});

test("idle root state closes and an idle daemon exits", async (t) => {
  // Each status check starts a client process (hundreds of ms on a loaded CI
  // runner), so the idle windows must outlast one, or the root closes first.
  const h = await makeHarness(t, {
    ACE_DAEMON_ROOT_IDLE_MS: "1500",
    ACE_DAEMON_IDLE_MS: "2000",
  });
  const first = await h.run(["stats", "--quiet"]);
  assert.equal(first.code, 0, first.stderr);
  const running = await h.status();
  assert.equal(running.rootsOpen, 1);
  await waitFor(async () => (await h.status()).rootsOpen === 0,
    "idle root store did not close", 5_000);
  await waitFor(() => !isAlive(running.pid), "idle daemon did not exit", 5_000);
});

test("busy queue falls back in-process", async (t) => {
  const h = await makeHarness(t, {
    ACE_DAEMON_MAX_PENDING: "1",
    ACE_DAEMON_TEST_REQUEST_DELAY_MS: "150",
  });
  await h.run(["stats", "--quiet"]);
  const results = await Promise.all(Array.from({ length: 8 }, () =>
    h.run(["stats", "--json", "--quiet"])));
  for (const result of results) assert.equal(result.code, 0, result.stderr);
  assert.ok(results.some((result) => {
    const envelope = JSON.parse(result.stdout);
    return JSON.stringify(envelope.diagnostics ?? envelope.meta?.diagnostics ?? "")
      .toLowerCase().includes("busy");
  }), "expected at least one busy request to report in-process fallback diagnostics");
});

test("ACE_NO_DAEMON and --no-daemon bypass auto-start", async (t) => {
  const h = await makeHarness(t);
  const envOptOut = await h.run(["stats", "--json", "--quiet"], {
    env: { ACE_NO_DAEMON: "1" },
  });
  assert.equal(envOptOut.code, 0, envOptOut.stderr);
  const flagOptOut = await h.run(["--no-daemon", "stats", "--json", "--quiet"]);
  assert.equal(flagOptOut.code, 0, flagOptOut.stderr);
  await assert.rejects(stat(h.socket));
});

test("an over-long ACE_SOCKET falls back in-process without auto-start", async (t) => {
  const h = await makeHarness(t);
  const socket = join(dirname(h.socket), "x".repeat(120), "ace.sock");
  const result = await h.run(["stats", "--json", "--quiet"], { env: { ACE_SOCKET: socket } });
  assert.equal(result.code, 0, result.stderr);
  const debug = await h.run(["stats"], { env: { ACE_SOCKET: socket, ACE_DEBUG: "1" } });
  assert.match(debug.stderr, /daemon fallback: socket path exceeds 103 bytes/);
  await assert.rejects(stat(dirname(socket)));
});

test("Windows platform routing is disabled", async () => {
  const client = await import("../dist/daemon-client.js");
  assert.equal(client.shouldRoute([process.execPath, cliPath, "stats"], {}, "win32"), false);
});


// Fast freshness: macOS only (Linux stays on full validation for now).
const watchSkip = process.platform !== "darwin" && "file watching is enabled on macOS only";

async function fastHarness(t, extraEnv = {}) {
  // Small fixtures walk faster than the event round trip, so force the fast path.
  const h = await makeHarness(t, { ACE_DAEMON_FAST_MIN_FILES: "0", ...extraEnv });
  const warm = await h.run(["stats", "--quiet"]);
  assert.equal(warm.code, 0, warm.stderr);
  return h;
}

async function findsExact(h, name) {
  const result = await h.run(["search", name, "--exact", "--quiet"]);
  assert.ok(result.code === 0 || result.code === 4, result.stderr);
  return result.code === 0;
}

/** Daemon output must equal a fresh in-process run over the same tree. */
async function assertMatchesOneShot(h, args) {
  const local = join(h.base, `oneshot-${Date.now()}-${Math.random()}`);
  await mkdir(local);
  const daemon = await h.run([...args, "--json", "--quiet"]);
  const oneShot = await h.run([...args, "--json", "--quiet"], { env: { ACE_NO_DAEMON: "1", ACE_INDEX_DIR: local } });
  assert.equal(daemon.code, oneShot.code, daemon.stderr);
  const strip = (text) => {
    const value = JSON.parse(text);
    delete value.stats;
    return value;
  };
  assert.deepEqual(strip(daemon.stdout), strip(oneShot.stdout));
}

test("fast freshness: edits, deletes, and atomic saves are visible immediately", { skip: watchSkip }, async (t) => {
  const h = await fastHarness(t);
  const file = join(h.root, "fresh.ts");
  for (let i = 0; i < 15; i++) {
    await writeFile(file, `export function freshEdit${i}() {}\n`);
    assert.ok(await findsExact(h, `freshEdit${i}`), `edit ${i} not visible`);
    if (i > 0) assert.ok(!(await findsExact(h, `freshEdit${i - 1}`)), `edit ${i - 1} still visible`);
  }
  await unlink(file);
  assert.ok(!(await findsExact(h, "freshEdit14")), "deleted file still indexed");

  // Atomic save: write a temporary file, then rename it over the target.
  const target = join(h.root, "atomic.ts");
  await writeFile(target, "export function beforeAtomic() {}\n");
  assert.ok(await findsExact(h, "beforeAtomic"));
  await writeFile(`${target}.tmp~`, "export function afterAtomic() {}\n");
  await rename(`${target}.tmp~`, target);
  assert.ok(await findsExact(h, "afterAtomic"));
  assert.ok(!(await findsExact(h, "beforeAtomic")));

  const status = await h.status();
  assert.equal(status.rootsWatched, 1);
  assert.ok(status.fastValidations >= 15, `fast path not used: ${JSON.stringify(status)}`);
});

test("fast freshness: a write just before validation is seen (cookie wait)", { skip: watchSkip }, async (t) => {
  const h = await fastHarness(t);
  for (let i = 0; i < 10; i++) {
    const write = JSON.stringify({ path: join(h.root, "racy.ts"), content: `export function racyWrite${i}() {}\n` });
    const result = await h.run(["search", `racyWrite${i}`, "--exact", "--quiet"], {
      env: { ACE_TEST_WRITE_BEFORE_VALIDATE: write },
    });
    assert.equal(result.code, 0, `write ${i} not seen: ${result.stdout}`);
  }
  const status = await h.status();
  assert.ok(status.fastValidations >= 10);
  // Read commands answer during the cookie wait and rerun when it reveals a change.
  assert.ok(status.speculativeReruns >= 10, JSON.stringify(status));
});

test("fast freshness: directories created, moved in, and removed", { skip: watchSkip }, async (t) => {
  const h = await fastHarness(t);
  const nested = join(h.root, "a", "b", "c");
  await mkdir(nested, { recursive: true });
  await writeFile(join(nested, "deep.ts"), "export function deepNested() {}\n");
  assert.ok(await findsExact(h, "deepNested"));

  const outside = join(h.base, "outside", "moved");
  await mkdir(outside, { recursive: true });
  await writeFile(join(outside, "moved.ts"), "export function movedIn() {}\n");
  await rename(outside, join(h.root, "moved"));
  assert.ok(await findsExact(h, "movedIn"), "directory moved into the tree not indexed");

  await rm(join(h.root, "a"), { recursive: true });
  assert.ok(!(await findsExact(h, "deepNested")), "removed directory still indexed");
  await rename(join(h.root, "moved"), join(h.base, "moved-out"));
  assert.ok(!(await findsExact(h, "movedIn")), "directory moved out still indexed");
  await assertMatchesOneShot(h, ["ls", "--tree"]);
});

test("fast freshness: a burst of edits matches a fresh one-shot run", { skip: watchSkip }, async (t) => {
  const h = await fastHarness(t);
  await mkdir(join(h.root, "burst"));
  await Promise.all(Array.from({ length: 50 }, (_, i) =>
    writeFile(join(h.root, "burst", `f${i}.ts`), `export function burst${i}() {}\n`)));
  await assertMatchesOneShot(h, ["stats"]);
  await assertMatchesOneShot(h, ["ls", "--tree"]);
  // Branch-switch-like rewrite of every file, then concurrent readers.
  await Promise.all(Array.from({ length: 50 }, (_, i) =>
    writeFile(join(h.root, "burst", `f${i}.ts`), `export function switched${i}() {}\n`)));
  const results = await Promise.all(Array.from({ length: 5 }, () => findsExact(h, "switched49")));
  assert.deepEqual(results, [true, true, true, true, true]);
  await assertMatchesOneShot(h, ["search", "burst", "--max", "100"]);
  await assertMatchesOneShot(h, ["stats"]);
});

test("fast freshness: Git directory cookies, strict override, and deleted roots", { skip: watchSkip }, async (t) => {
  const h = await fastHarness(t);
  await mkdir(join(h.root, ".git"));
  // A new root state picks the .git directory for cookies.
  await h.run(["daemon", "stop"]);
  await writeFile(join(h.root, "git-root.ts"), "export function gitRootCookie() {}\n");
  assert.equal((await h.run(["stats", "--quiet"])).code, 0);
  await writeFile(join(h.root, "git-root.ts"), "export function gitRootCookie2() {}\n");
  assert.ok(await findsExact(h, "gitRootCookie2"));
  // Cookies go in .git when it exists; at most the latest one remains while the root is open.
  assert.deepEqual((await readdir(h.root)).filter(name => name.startsWith(".ace-cookie")), []);
  assert.equal((await readdir(join(h.root, ".git"))).filter(name => name.startsWith(".ace-cookie")).length, 1);

  const before = (await h.status()).fullValidations;
  assert.equal((await h.run(["stats", "--quiet"], { env: { ACE_FRESHNESS: "strict" } })).code, 0);
  assert.equal((await h.status()).fullValidations, before + 1);

  const other = join(h.base, "doomed");
  await copyWebFixture(other);
  assert.equal((await h.run(["stats", "--quiet"], { cwd: other })).code, 0);
  assert.equal((await h.status()).rootsOpen, 2);
  await rm(other, { recursive: true });
  await waitFor(async () => (await h.status()).rootsOpen === 1, "deleted root was not closed");
});

/** Send one request on a raw connection and collect every message until the response. */
async function rawRequest(h, request, { disconnectOn } = {}) {
  const status = await h.status();
  const token = (await readFile(tokenPathForSocket(h.socket), "utf8")).trim();
  return new Promise((resolveRequest, rejectRequest) => {
    const socket = createConnection(h.socket);
    const messages = [];
    let text = "";
    socket.setEncoding("utf8");
    socket.on("connect", () => socket.write(`${JSON.stringify({
      type: "hello", version: 1, buildId: status.buildId, token,
    })}\n`));
    socket.on("data", (chunk) => {
      text += chunk;
      let newline;
      while ((newline = text.indexOf("\n")) >= 0) {
        const message = JSON.parse(text.slice(0, newline));
        text = text.slice(newline + 1);
        messages.push(message);
        if (message.type === "ready") {
          socket.write(`${JSON.stringify({ stdoutTTY: false, stderrTTY: false, ...request })}\n`);
        } else if (message.type === disconnectOn || message.type === "response" || message.type === "error") {
          socket.destroy();
          resolveRequest(messages);
          return;
        }
      }
    });
    socket.on("error", rejectRequest);
  });
}

function requestEnvOf(env) {
  return Object.fromEntries(Object.entries(env).filter(([key, value]) => value !== undefined &&
    (key.startsWith("ACE_") || key.startsWith("XDG_") || key === "HOME")));
}

test("a first index streams progress to the client while it runs", async (t) => {
  const h = await makeHarness(t);
  // Start the daemon on another root, so the request below is the project's first index.
  const other = join(h.base, "other");
  await mkdir(other);
  assert.equal((await h.run(["stats", "--quiet", "--root", other])).code, 0);
  const messages = await rawRequest(h, {
    type: "request",
    id: "progress",
    argv: [process.execPath, cliPath, "search", "helper"],
    cwd: h.root,
    env: { ...requestEnvOf(h.env), ACE_PROGRESS_INTERVAL_MS: "0" },
  });
  const response = messages.at(-1);
  assert.equal(response.type, "response");
  assert.equal(response.exitCode, 0, response.stderr);
  const progress = messages.filter((message) => message.type === "progress");
  assert.ok(progress.some((message) => message.text.startsWith(`[ace] indexing ${h.root}: `)),
    JSON.stringify(messages.map((message) => message.type)));
  assert.ok(messages.findIndex((message) => message.type === "started") <
    messages.findIndex((message) => message.type === "progress"));
  assert.doesNotMatch(response.stderr, /indexing/, "progress must not wait for the response");
});

test("in-process indexing reports progress too, and --quiet silences it", async (t) => {
  const h = await makeHarness(t);
  const env = { ACE_NO_DAEMON: "1", ACE_PROGRESS_INTERVAL_MS: "0" };
  const loud = await h.run(["search", "helper"], { env });
  assert.equal(loud.code, 0, loud.stderr);
  assert.match(loud.stderr, /\[ace\] indexing .*: 0\/\d+ files…/);
  await writeFile(join(h.root, "src", "added.ts"), "export function addedHelper() {}\n");
  const quiet = await h.run(["search", "helper", "--quiet"], { env });
  assert.equal(quiet.code, 0, quiet.stderr);
  assert.equal(quiet.stderr, "");
});

test("a client queued behind a long request runs without the daemon within the queue wait", async (t) => {
  const h = await makeHarness(t, { ACE_DAEMON_TEST_REQUEST_DELAY_MS: "4000" });
  const reference = await h.run(["search", "helper", "--quiet"], { env: { ACE_NO_DAEMON: "1" } });
  const blocking = h.run(["embed", "--quiet"]);
  await waitFor(async () => (await h.status()).activeRequests === 1,
    "blocking request did not become active", 6_000);
  const start = Date.now();
  const queued = await h.run(["search", "helper"], { env: { ACE_DAEMON_QUEUE_WAIT_MS: "200" } });
  const elapsed = Date.now() - start;
  assert.equal(queued.code, 0, queued.stderr);
  assert.match(queued.stderr, /\[ace\] daemon busy with `ace embed` for this project \(running \d+s\); running without the daemon/);
  assert.equal(queued.stdout, reference.stdout);
  assert.ok(elapsed < 3_000, `queued client took ${elapsed}ms`);
  assert.equal((await blocking).code, 0);
});

test("a request whose client disconnects stops, and the next request for the root does not wait for it", async (t) => {
  const h = await makeHarness(t, { ACE_DAEMON_TEST_REQUEST_DELAY_MS: "300" });
  await h.run(["stats", "--quiet"]);
  await writeFile(join(h.root, "src", "added.ts"), "export function addedHelper() {}\n");
  const messages = await rawRequest(h, {
    type: "request",
    id: "abandoned",
    argv: [process.execPath, cliPath, "stats"],
    cwd: h.root,
    env: requestEnvOf(h.env),
  }, { disconnectOn: "started" });
  assert.equal(messages.at(-1).type, "started");
  await waitFor(async () => (await h.status()).activeRequests === 0, "abandoned request kept running");
  const log = await readFile(join(h.homeDir, ".cache", "ace", "daemon.log"), "utf8");
  assert.match(log, /stats in .*: client disconnected; request ended after/);
  // The abandoned validation stopped before the changed file, so the next one indexes it.
  const next = await h.run(["stats"]);
  assert.equal(next.code, 0, next.stderr);
  assert.match(next.stderr, /\[ace\] indexed 1 files/);
});
