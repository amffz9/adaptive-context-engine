import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile, utimes } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import { IndexStore, selectAutoBatchSize } from "../dist/index-store.js";
import { createFakeEmbedder } from "../dist/embeddings.js";
import { copyCppFixture, tempFixturePrefix } from "./helpers.mjs";

/** Wrap a fake embedder so tests can count embedDocs calls and rename the model. */
function spyEmbedder(dim, model = "fake", dtype = "q8") {
  const inner = createFakeEmbedder(dim);
  const calls = [];
  return {
    model,
    dtype,
    dim,
    maxChars: inner.maxChars,
    calls,
    async embedDocs(texts) {
      calls.push(texts.slice());
      return inner.embedDocs(texts);
    },
    embedQuery(text) {
      return inner.embedQuery(text);
    },
    getMetrics() {
      return { inferenceMs: 0, postProcessMs: 0 };
    },
  };
}

function textsEmbedded(embedder) {
  return embedder.calls.reduce((sum, batch) => sum + batch.length, 0);
}

async function makeProject(t) {
  const root = await mkdtemp(tempFixturePrefix());
  await copyCppFixture(root);
  const store = new IndexStore(root);
  await store.init();
  t.after(async () => {
    store.close();
    await rm(root, { recursive: true, force: true });
  });
  return { root, store };
}

/** Rewrite a file and bump its mtime so the mtime/size fast path does not skip it. */
async function rewrite(path, content) {
  await writeFile(path, content, "utf-8");
  const future = new Date(Date.now() + 5000);
  await utimes(path, future, future);
}

test("embedProject honors the embedder's configured input limit", async (t) => {
  const { store } = await makeProject(t);
  const embedder = spyEmbedder(8);
  embedder.maxChars = 24;

  await store.embedProject(embedder);

  assert.ok(embedder.calls.flat().length > 0);
  assert.ok(embedder.calls.flat().every((text) => text.length <= embedder.maxChars));
});

test("embedProject embeds every symbol and reports status", async (t) => {
  const { store } = await makeProject(t);
  const embedder = spyEmbedder(8);

  const before = store.getEmbeddingStatus();
  assert.equal(before.model, null);
  assert.equal(before.embedded, 0);
  assert.ok(before.total > 0);

  const progress = [];
  const first = await store.embedProject(embedder, {
    batchSize: 4,
    onProgress: (done, total) => progress.push([done, total]),
  });
  assert.equal(first.total, before.total);
  assert.equal(first.embedded + first.reused, first.total);
  assert.ok(first.embedded > 0);
  assert.ok(embedder.calls.length > 1, "batchSize 4 should produce several embedDocs calls");
  assert.ok(embedder.calls.every((batch) => batch.length <= 4));
  const lengths = embedder.calls.flat().map((text) => text.length);
  assert.deepEqual(lengths, lengths.slice().sort((a, b) => a - b), "batches should be length-bucketed");
  assert.deepEqual(progress.at(-1), [first.total, first.total]);
  assert.equal(first.batchSize, 4);
  assert.equal(first.writeBatchSize, 4096);
  assert.equal(typeof first.timings.writeMs, "number");

  const after = store.getEmbeddingStatus();
  assert.equal(after.model, "fake");
  assert.equal(after.dim, 8);
  assert.equal(after.embedded, after.total);

  // Second run: nothing left to embed and the embedder is not called.
  const callsBefore = embedder.calls.length;
  const second = await store.embedProject(embedder);
  assert.equal(second.embedded, 0);
  assert.equal(second.reused, 0);
  assert.equal(second.total, 0);
  assert.equal(embedder.calls.length, callsBefore);
});

test("re-indexing one file relinks unchanged cached texts and embeds only new symbols", async (t) => {
  const { root, store } = await makeProject(t);
  const embedder = spyEmbedder(8);
  await store.embedProject(embedder);
  const total = store.getEmbeddingStatus().total;

  const headerPath = join(root, "widget.h");
  assert.ok(store.getFile(headerPath).symbols.length > 0);

  // Append a brand-new symbol; the existing ones keep identical embed text.
  const original = await readFile(headerPath, "utf-8");
  await rewrite(headerPath, `${original}\nint addedLater(int q);\n`);
  await store.init();

  const status = store.getEmbeddingStatus();
  assert.equal(status.total, total + 1);
  // Recreated rows with unchanged embedding text are relinked immediately.
  assert.equal(status.embedded, total);

  embedder.calls.length = 0;
  const result = await store.embedProject(embedder);
  assert.equal(result.total, 1);
  assert.equal(result.reused, 0);
  assert.equal(result.embedded, 1);
  assert.equal(textsEmbedded(embedder), 1);
  assert.match(embedder.calls[0][0], /addedLater/);
  assert.equal(store.getEmbeddingStatus().embedded, total + 1);
});

test("switching model or dim clears symbol_vectors and does not reuse other-model vectors", async (t) => {
  const { store } = await makeProject(t);
  const eight = spyEmbedder(8);
  await store.embedProject(eight);
  const total = store.getEmbeddingStatus().total;

  const other = spyEmbedder(4, "other");
  assert.equal(store.getEmbeddingStatus().embedded, total);
  const result = await store.embedProject(other);
  assert.equal(result.total, total, "every symbol must be re-embedded for the new model");
  assert.equal(result.embedded + result.reused, total);
  assert.ok(textsEmbedded(other) > 0);
  const status = store.getEmbeddingStatus();
  assert.deepEqual([status.model, status.dim, status.embedded], ["other", 4, total]);

  // Same model name, different dim: also a full re-embed (never mixes dims).
  const otherWide = spyEmbedder(6, "other");
  const widened = await store.embedProject(otherWide);
  assert.equal(widened.total, total);
  assert.equal(widened.reused, 0, "vectors of a different dim must not be reused");
  assert.equal(textsEmbedded(otherWide) > 0, true);

  // Query vectors of the wrong dim are rejected rather than silently mis-scored.
  assert.throws(() => store.denseCandidates(new Float32Array(4), 3), /6-dim/);
});

test("switching dtype invalidates mappings but preserves each dtype cache", async (t) => {
  const { store } = await makeProject(t);
  const q8 = spyEmbedder(8, "same", "q8");
  const first = await store.embedProject(q8);

  const fp16 = spyEmbedder(8, "same", "fp16");
  const switched = await store.embedProject(fp16);
  assert.equal(switched.total, first.total);
  assert.ok(textsEmbedded(fp16) > 0);
  assert.equal(store.getEmbeddingStatus().dtype, "fp16");

  q8.calls.length = 0;
  const restored = await store.embedProject(q8);
  assert.equal(restored.embedded, 0);
  assert.equal(restored.reused, first.total);
  assert.equal(q8.calls.length, 0);
  assert.equal(store.getEmbeddingStatus().dtype, "q8");
});

test("auto batch tuning records trials and separates inference from write batch size", async (t) => {
  const { store } = await makeProject(t);
  const embedder = spyEmbedder(8);
  const result = await store.embedProject(embedder, {
    batchSize: "auto",
    writeBatchSize: 7,
  });

  assert.ok(result.batchSize >= 1);
  assert.equal(result.writeBatchSize, 7);
  assert.ok(result.batchTrials.length >= 1);
  assert.ok(result.batchTrials.every((trial) => trial.batchSize >= 1));
  assert.equal(store.getEmbeddingStatus().embedded, store.getEmbeddingStatus().total);
});

test("auto batch selection prefers the smallest size within three percent of fastest", () => {
  assert.equal(selectAutoBatchSize([
    { batchSize: 64, elapsedMs: 1, symbolsPerSecond: 980 },
    { batchSize: 128, elapsedMs: 1, symbolsPerSecond: 1000 },
    { batchSize: 256, elapsedMs: 1, symbolsPerSecond: 900 },
  ]), 64);
  assert.equal(selectAutoBatchSize([
    { batchSize: 64, elapsedMs: 1, symbolsPerSecond: 900 },
    { batchSize: 128, elapsedMs: 1, symbolsPerSecond: 1000 },
  ]), 128);
  assert.equal(selectAutoBatchSize([
    { batchSize: 64, elapsedMs: 1, symbolsPerSecond: 0, error: "OOM" },
  ]), undefined);
});

test("inference allocation failures retry at half the batch size", async (t) => {
  const { store } = await makeProject(t);
  const embedder = spyEmbedder(8);
  const original = embedder.embedDocs.bind(embedder);
  embedder.embedDocs = async (texts) => {
    if (texts.length > 4) throw new Error("out of memory");
    return original(texts);
  };

  const result = await store.embedProject(embedder, { batchSize: 8 });
  assert.equal(result.batchSize, 4);
  assert.equal(store.getEmbeddingStatus().embedded, store.getEmbeddingStatus().total);
});

test("force clears the cache for the model and re-embeds everything", async (t) => {
  const { store } = await makeProject(t);
  const embedder = spyEmbedder(8);
  const first = await store.embedProject(embedder);
  const firstTexts = textsEmbedded(embedder);
  assert.ok(firstTexts > 0);

  embedder.calls.length = 0;
  const forced = await store.embedProject(embedder, { force: true });
  assert.equal(forced.total, first.total);
  assert.equal(forced.embedded, first.embedded);
  assert.equal(textsEmbedded(embedder), firstTexts, "force must hit the embedder for every unique text");
  assert.equal(store.getEmbeddingStatus().embedded, first.total);

  // clearVectors on its own leaves total intact but drops the mapping.
  store.clearVectors("fake");
  assert.equal(store.getEmbeddingStatus().embedded, 0);
  assert.deepEqual(store.denseCandidates(new Float32Array(8), 5), []);
});

test("rebuildProject relinks every unchanged vector from vector_cache", async (t) => {
  const { store } = await makeProject(t);
  const embedder = spyEmbedder(8);
  const first = await store.embedProject(embedder);

  await store.rebuildProject();
  assert.equal(store.getEmbeddingStatus().embedded, first.total);

  embedder.calls.length = 0;
  const again = await store.embedProject(embedder);
  assert.equal(again.total, 0);
  assert.equal(again.embedded, 0);
  assert.equal(again.reused, 0);
  assert.equal(embedder.calls.length, 0);
});

test("denseCandidates ranks overloads distinctly and seeds queryCandidates", async (t) => {
  const { root, store } = await makeProject(t);
  await rewrite(
    join(root, "overloads.h"),
    ["#pragma once", "/// Frobnicate an integer quantity", "int f(int);", "/// Frobnicate a real quantity", "int f(double);", ""].join("\n")
  );
  await store.init();

  const overloadFile = store.getFile(join(root, "overloads.h"));
  const overloads = overloadFile.symbols.filter((s) => s.name === "f");
  assert.equal(overloads.length, 2, "both overloads should be indexed");
  assert.ok(overloads.every((s) => Number.isInteger(s.id)), "SymbolInfo.id populated from the index");
  assert.notEqual(overloads[0].id, overloads[1].id);

  const embedder = spyEmbedder(8);
  await store.embedProject(embedder);

  const queryVec = await embedder.embedQuery("frobnicate quantity overloads.h f");
  const hits = store.denseCandidates(queryVec, 5);
  assert.equal(hits.length, 5);
  assert.deepEqual(
    hits.map((h) => h.rank),
    [1, 2, 3, 4, 5]
  );
  for (let i = 1; i < hits.length; i++) {
    assert.ok(hits[i - 1].similarity >= hits[i].similarity, "sorted by similarity desc");
  }
  const ids = hits.map((h) => h.symbolId);
  assert.equal(new Set(ids).size, ids.length, "symbolIds are distinct");

  const overloadIds = new Set(overloads.map((s) => s.id));
  const overloadHits = hits.filter((h) => overloadIds.has(h.symbolId));
  assert.equal(overloadHits.length, 2, "both same-named overloads surface as separate hits");

  // k larger than the corpus returns everything, still ranked.
  const all = store.denseCandidates(queryVec, 10_000);
  assert.equal(all.length, store.getEmbeddingStatus().total);
  assert.equal(all.at(-1).rank, all.length);

  // Dense hits seed files with "seed-dense", mirroring seed-fts weights.
  const seeded = store.queryCandidates("zzz-no-lexical-match", 5, hits);
  const overloadCandidate = seeded.find((c) => c.file.relativePath === "overloads.h");
  assert.ok(overloadCandidate, "overloads.h seeded by dense hits");
  assert.ok(overloadCandidate.reasons.includes("seed-dense"));
  assert.equal(overloadCandidate.seedScore, 70 + 12, "first hit +70, second +12");

  // Without `dense`, behaviour is unchanged: nothing lexical matches, so
  // every file is returned as an unscored fallback.
  const plain = store.queryCandidates("zzz-no-lexical-match", 5);
  assert.ok(plain.every((c) => c.seedScore === 0 && c.reasons.length === 0));
});

test("SymbolInfo.id is set from getFile and getAllFiles", async (t) => {
  const { root, store } = await makeProject(t);
  const file = store.getFile(join(root, "widget.h"));
  assert.ok(file.symbols.length > 0);
  assert.ok(file.symbols.every((s) => Number.isInteger(s.id) && s.id > 0));

  const all = store.getAllFiles();
  const ids = all.flatMap((f) => f.symbols.map((s) => s.id));
  assert.equal(new Set(ids).size, ids.length, "ids are unique across the index");
});

test("a vector computed for text that changed meanwhile is not attached", async (t) => {
  const { root, store } = await makeProject(t);
  const { buildEmbedText, hashText } = await import("../dist/embeddings.js");
  const embedder = spyEmbedder(8);
  const inner = embedder.embedDocs;
  let rewritten = false;
  // Simulate another process re-indexing a file while the first batch is embedded.
  embedder.embedDocs = async (texts) => {
    if (!rewritten) {
      rewritten = true;
      await rewrite(join(root, "widget.h"), "int replacedDuringEmbed(int value);\n");
      const other = new IndexStore(root);
      await other.init();
      other.close();
    }
    return inner(texts);
  };

  await store.embedProject(embedder);

  const rows = store.db.prepare(
    `SELECT sv.textHash, s.name, s.kind, s.signature, s.docComment, f.relativePath
       FROM symbol_vectors sv
       JOIN symbols s ON s.id = sv.symbolId
       JOIN files f ON f.id = s.fileId`
  ).all();
  assert.ok(rows.length > 0);
  for (const row of rows) {
    assert.equal(row.textHash, hashText(buildEmbedText(row, embedder.maxChars)), `stale vector for ${row.name}`);
  }
  const second = await store.embedProject(spyEmbedder(8));
  assert.ok(second.embedded > 0, "the rewritten file's symbols stay pending");
});
