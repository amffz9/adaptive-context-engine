import test from "node:test";
import assert from "node:assert/strict";

import { ModelPool } from "../dist/model-pool.js";

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function embedder(model, onDispose = async () => {}) {
  return {
    model,
    dim: 2,
    maxChars: 100,
    async embedDocs(texts) { return texts.map(() => new Float32Array([1, 0])); },
    async embedQuery() { return new Float32Array([1, 0]); },
    dispose: onDispose,
  };
}

test("ModelPool is lazy and coalesces concurrent initialization", async () => {
  const loading = deferred();
  let calls = 0;
  const pool = new ModelPool({
    factory: async (model) => { calls++; await loading.promise; return embedder(model); },
    idleMs: 60_000,
  });

  assert.deepEqual(pool.status(), {
    modelLoaded: false,
    model: null,
    activeRefs: 0,
    modelLoads: 0,
    modelLoadAttempts: 0,
    modelLoadMs: null,
    lastUsedAt: null,
  });
  const first = pool.acquire("fake", { allowDownload: false });
  const second = pool.acquire("fake", { allowDownload: false });
  await Promise.resolve();
  assert.equal(calls, 1);
  loading.resolve();
  const [a, b] = await Promise.all([first, second]);
  assert.equal(a.embedder, b.embedder);
  assert.equal(pool.status().activeRefs, 2);
  assert.equal(pool.status().modelLoads, 1);
  a.release();
  b.release();
  await pool.close();
});

test("ModelPool retries after a coalesced initialization failure", async () => {
  const loading = deferred();
  let calls = 0;
  const pool = new ModelPool({
    factory: async (model) => {
      calls++;
      if (calls === 1) {
        await loading.promise;
        throw new Error("load failed");
      }
      return embedder(model);
    },
  });

  const first = pool.acquire("fake", { allowDownload: false });
  const second = pool.acquire("fake", { allowDownload: false });
  loading.resolve();
  const failed = await Promise.allSettled([first, second]);
  assert.ok(failed.every((result) => result.status === "rejected"));
  assert.equal(calls, 1);
  assert.equal(pool.status().modelLoaded, false);

  const lease = await pool.acquire("fake", { allowDownload: false });
  assert.equal(calls, 2);
  assert.equal(pool.status().modelLoadAttempts, 2);
  assert.equal(pool.status().modelLoads, 1);
  lease.release();
  await pool.close();
});

test("ModelPool unload waits for owners and acquire waits for disposal", async () => {
  let now = 0;
  let loads = 0;
  let disposals = 0;
  const disposing = deferred();
  const pool = new ModelPool({
    now: () => now,
    idleMs: 10,
    factory: async (model) => embedder(model, async () => {
      disposals++;
      if (disposals === 1) await disposing.promise;
    }),
  });

  const held = await pool.acquire("fake", { allowDownload: false });
  loads++;
  now = 20;
  assert.equal(await pool.sweep(now), false);
  assert.equal(disposals, 0);

  held.release();
  now = 31;
  const unloading = pool.sweep(now);
  await Promise.resolve();
  assert.equal(disposals, 1);
  const reacquiring = pool.acquire("fake", { allowDownload: false });
  let reacquired = false;
  void reacquiring.then(() => { reacquired = true; });
  await Promise.resolve();
  assert.equal(reacquired, false);
  disposing.resolve();
  assert.equal(await unloading, true);
  const next = await reacquiring;
  loads++;
  assert.equal(loads, 2);
  assert.equal(pool.status().modelLoads, 2);
  next.release();
  await pool.close();
});

test("ModelPool waits to switch models until the resident model's lease is released", async () => {
  const disposed = [];
  const loads = [];
  const pool = new ModelPool({
    idleMs: 0,
    factory: async (model) => {
      loads.push(model);
      return embedder(model, async () => { disposed.push(model); });
    },
  });
  const first = await pool.acquire("model-a", { allowDownload: false });
  const waiting = pool.acquire("model-b", { allowDownload: false });
  const alsoWaiting = pool.acquire("model-b", { allowDownload: false });
  let acquired = false;
  void waiting.then(() => { acquired = true; });
  await Promise.resolve();
  assert.equal(acquired, false);
  assert.equal(pool.status().model, "model-a");
  first.release();
  const [second, third] = await Promise.all([waiting, alsoWaiting]);
  assert.deepEqual(disposed, ["model-a"]);
  assert.deepEqual(loads, ["model-a", "model-b"]);
  assert.equal(second.embedder, third.embedder);
  assert.equal(second.embedder.model, "model-b");
  second.release();
  third.release();
  await pool.close();
});

test("ModelPool treats embedder kind and resolved model cache as resident configuration", async () => {
  const loads = [];
  const disposed = [];
  const pool = new ModelPool({
    factory: async (model, options) => {
      loads.push([options.env?.ACE_EMBEDDER, options.env?.ACE_MODEL_CACHE]);
      return embedder(model, async () => { disposed.push(loads.length); });
    },
  });
  const realA = await pool.acquire("same-model", {
    allowDownload: false,
    env: { ACE_MODEL_CACHE: "/cache/a" },
  });
  const fakeB = pool.acquire("same-model", {
    allowDownload: false,
    env: { ACE_EMBEDDER: "fake", ACE_MODEL_CACHE: "/cache/b" },
  });
  let switched = false;
  void fakeB.then(() => { switched = true; });
  await Promise.resolve();
  assert.equal(switched, false);
  realA.release();
  const fakeLease = await fakeB;
  assert.deepEqual(loads, [[undefined, "/cache/a"], ["fake", "/cache/b"]]);
  assert.deepEqual(disposed, [1]);
  fakeLease.release();
  await pool.close();
});

test("ModelPool serializes three competing configurations across deferred disposal and loads", async () => {
  const disposeA = deferred();
  const loadB = deferred();
  const loadC = deferred();
  const loads = [];
  const pool = new ModelPool({
    idleMs: 0,
    factory: async (model) => {
      loads.push(model);
      if (model === "model-b") await loadB.promise;
      if (model === "model-c") await loadC.promise;
      return embedder(model, model === "model-a" ? () => disposeA.promise : undefined);
    },
  });

  const a = await pool.acquire("model-a", { allowDownload: false });
  const waitingB = pool.acquire("model-b", { allowDownload: false });
  const waitingC = pool.acquire("model-c", { allowDownload: false });
  let bReady = false;
  let cReady = false;
  void waitingB.then(() => { bReady = true; });
  void waitingC.then(() => { cReady = true; });
  a.release();
  await Promise.resolve();
  assert.deepEqual(loads, ["model-a"]);

  disposeA.resolve();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(loads.length, 2);
  const winner = loads[1];
  assert.ok(winner === "model-b" || winner === "model-c");
  assert.equal(bReady, false);
  assert.equal(cReady, false);

  const winnerGate = winner === "model-b" ? loadB : loadC;
  const winnerLeasePromise = winner === "model-b" ? waitingB : waitingC;
  winnerGate.resolve();
  const winnerLease = await winnerLeasePromise;
  assert.equal(winnerLease.embedder.model, winner);
  assert.equal(winner === "model-b" ? cReady : bReady, false);
  winnerLease.release();
  await new Promise((resolve) => setImmediate(resolve));
  const loser = winner === "model-b" ? "model-c" : "model-b";
  assert.deepEqual(loads, ["model-a", winner, loser]);

  const loserGate = loser === "model-b" ? loadB : loadC;
  const loserLeasePromise = loser === "model-b" ? waitingB : waitingC;
  loserGate.resolve();
  const loserLease = await loserLeasePromise;
  assert.equal(loserLease.embedder.model, loser);
  loserLease.release();
  await pool.close();
});

test("ModelPool close waits for an acquisition already in progress", async () => {
  const loading = deferred();
  let disposed = 0;
  const pool = new ModelPool({
    factory: async (model) => {
      await loading.promise;
      return embedder(model, async () => { disposed++; });
    },
  });
  const pending = pool.acquire("fake", { allowDownload: false });
  const closing = pool.close();
  loading.resolve();
  const lease = await pending;
  let closed = false;
  void closing.then(() => { closed = true; });
  await Promise.resolve();
  assert.equal(closed, false);
  lease.release();
  await closing;
  assert.equal(disposed, 1);
});
