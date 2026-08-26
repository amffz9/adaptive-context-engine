import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile, utimes } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import { IndexStore } from "../dist/index-store.js";
import { createFakeEmbedder } from "../dist/embeddings.js";
import { runQuery } from "../dist/query.js";
import { copyCppFixture, tempFixturePrefix } from "./helpers.mjs";

const DIM = 16;

async function rewrite(path, content) {
  await writeFile(path, content, "utf-8");
  const future = new Date(Date.now() + 5000);
  await utimes(path, future, future);
}

async function makeProject(t, extraFiles = {}) {
  const root = await mkdtemp(tempFixturePrefix());
  await copyCppFixture(root);
  for (const [name, content] of Object.entries(extraFiles)) {
    await rewrite(join(root, name), content);
  }
  const store = new IndexStore(root);
  await store.init();
  const embedder = createFakeEmbedder(DIM);
  await store.embedProject(embedder);
  t.after(async () => {
    store.close();
    await rm(root, { recursive: true, force: true });
  });
  return { root, store, embedder };
}

async function query(store, embedder, q, mode, extra = {}) {
  const dense = await denseFor(store, embedder, q);
  const candidates = store.queryCandidates(q, 5, dense);
  return runQuery(candidates, { query: q, max: 5, mode, dense, ...extra });
}

async function denseFor(store, embedder, q) {
  return store.denseCandidates(await embedder.embedQuery(q), 50);
}

function assertNonIncreasing(results) {
  for (let i = 1; i < results.length; i++) {
    assert.ok(results[i - 1].score >= results[i].score, "scores must be non-increasing");
  }
}

const OVERLOADS = [
  "#pragma once",
  "/// Frobnicate an integer quantity",
  "int f(int);",
  "/// Frobnicate a real quantity",
  "int f(double);",
  "",
].join("\n");

const DOCUMENTED = [
  "#pragma once",
  "/// zebra quokka wombat platypus",
  "int gearboxThing(int);",
  "",
].join("\n");

test("hybrid surfaces a symbol with zero lexical overlap via its dense rank", async (t) => {
  const { store, embedder } = await makeProject(t, { "documented.h": DOCUMENTED });
  // Query is the doc comment: no token overlaps the name "gearboxThing".
  const q = "zebra quokka wombat platypus";
  const dense = await denseFor(store, embedder, q);
  assert.ok(dense.length > 0);

  const results = await query(store, embedder, q, "hybrid");
  const hit = results.find((r) => r.matchType === "symbol" && r.symbol === "gearboxThing");
  assert.ok(hit, `expected gearboxThing in ${JSON.stringify(results.map((r) => r.symbol ?? r.file))}`);
  assert.ok(Number.isInteger(hit.denseRank) && hit.denseRank >= 1);
  assert.equal(hit.lexicalScore, undefined);
  assert.equal(hit.lexicalRank, undefined);
  assert.equal(hit.primaryReason, "dense");
  assert.ok(hit.reasons.includes("dense"));
  assert.deepEqual(hit.matchedOn, ["dense"]);
  assert.equal(typeof hit.denseSimilarity, "number");
  // Same shape as lexical symbol matches.
  assert.equal(hit.kind, "function");
  assert.equal(typeof hit.line, "number");
  assert.match(hit.signature, /gearboxThing/);
  assert.equal(hit.suggestedCommand, "ace inspect documented.h --symbol gearboxThing");
  assert.ok(hit.score > 0);
});

test("lexical mode ignores dense hits and matches lexical mode without them", async (t) => {
  const { store, embedder } = await makeProject(t, { "overloads.h": OVERLOADS });
  const q = "widget draw";
  const dense = await denseFor(store, embedder, q);
  const withDense = runQuery(store.queryCandidates(q, 5), { query: q, max: 5, mode: "lexical", dense });
  const without = runQuery(store.queryCandidates(q, 5), { query: q, max: 5 });
  assert.ok(withDense.length > 0);
  assert.deepEqual(withDense, without);
  for (const r of withDense) {
    assert.equal(r.denseRank, undefined);
    assert.equal(r.lexicalRank, undefined);
    if (r.matchType === "symbol") assert.equal(r.lexicalScore, r.score);
  }
});

test("dense mode returns only dense-ranked symbols scored by similarity * 1000", async (t) => {
  const { store, embedder } = await makeProject(t, { "overloads.h": OVERLOADS });
  const q = "frobnicate quantity";
  const dense = await denseFor(store, embedder, q);
  const bySymbolId = new Map(dense.map((d) => [d.symbolId, d]));

  const results = await query(store, embedder, q, "dense", { symbolsOnly: true, max: 50 });
  assert.ok(results.length > 0);
  for (const r of results) {
    assert.equal(r.matchType, "symbol");
    assert.ok(Number.isInteger(r.denseRank), "every dense-mode result carries a denseRank");
    assert.equal(r.lexicalScore, undefined);
    assert.equal(r.lexicalRank, undefined);
    assert.ok(Math.abs(r.score - r.denseSimilarity * 1000) < 1e-9);
  }
  assertNonIncreasing(results);

  // Symbols without a dense rank never appear, even with a tiny k.
  const few = dense.slice(0, 2);
  const limited = runQuery(store.queryCandidates(q, 5, few), {
    query: q,
    max: 50,
    mode: "dense",
    dense: few,
    symbolsOnly: true,
  });
  assert.ok(limited.length <= 2);
  for (const r of limited) {
    assert.ok(few.some((d) => d.rank === r.denseRank));
    assert.ok(bySymbolId.has(few.find((d) => d.rank === r.denseRank).symbolId));
  }
});

test("hybrid score for a symbol in both lists beats one in a single list at equal ranks", async (t) => {
  const { store, embedder } = await makeProject(t, { "overloads.h": OVERLOADS });
  // Lexical + dense agree on "draw" (name token) so it lands in both lists.
  const q = "draw renderer";
  const results = await query(store, embedder, q, "hybrid", { symbolsOnly: true, max: 50 });
  const both = results.filter((r) => r.lexicalRank && r.denseRank);
  const lexOnly = results.filter((r) => r.lexicalRank && !r.denseRank);
  const denseOnly = results.filter((r) => !r.lexicalRank && r.denseRank);
  assert.ok(both.length > 0, "expected at least one symbol in both lists");

  const rrf = (rank, w) => (rank ? (1000 * w) / (60 + rank) : 0);
  for (const r of results) {
    const expected = rrf(r.lexicalRank, 1.0) + rrf(r.denseRank, 0.7);
    assert.ok(Math.abs(r.score - expected) < 1e-9, `fused score for ${r.symbol}`);
  }
  // Compare against a single-list symbol at the same rank(s).
  for (const b of both) {
    for (const l of lexOnly) {
      if (l.lexicalRank === b.lexicalRank) assert.ok(b.score > l.score);
    }
    for (const d of denseOnly) {
      if (d.denseRank === b.denseRank) assert.ok(b.score > d.score);
    }
    // Structural check: fused always exceeds each component alone.
    assert.ok(b.score > rrf(b.lexicalRank, 1.0));
    assert.ok(b.score > rrf(b.denseRank, 0.7));
  }
  assertNonIncreasing(results);
});

test("same-named overloads get distinct dense ranks and both can appear", async (t) => {
  const { store, embedder } = await makeProject(t, { "overloads.h": OVERLOADS });
  const q = "frobnicate quantity";
  const results = await query(store, embedder, q, "dense", { symbolsOnly: true, max: 50 });
  const overloads = results.filter((r) => r.file === "overloads.h" && r.symbol === "f");
  assert.equal(overloads.length, 2, "per-file cap of 2 lets both overloads through");
  assert.notEqual(overloads[0].denseRank, overloads[1].denseRank);
  assert.notEqual(overloads[0].line, overloads[1].line);
  assert.ok(overloads.every((r) => /int f\((int|double)\)/.test(r.signature)));

  const hybrid = await query(store, embedder, q, "hybrid", { symbolsOnly: true, max: 50 });
  const hybridOverloads = hybrid.filter((r) => r.file === "overloads.h" && r.symbol === "f");
  assert.equal(hybridOverloads.length, 2);
  assert.notEqual(hybridOverloads[0].denseRank, hybridOverloads[1].denseRank);
});

test("score-drop cutoff applies to fused scores", async (t) => {
  const { store, embedder } = await makeProject(t, { "overloads.h": OVERLOADS });
  const q = "widget draw";
  const dense = await denseFor(store, embedder, q);
  const candidates = store.queryCandidates(q, 5, dense);
  const max = 4;
  const cut = runQuery(candidates, { query: q, max, mode: "hybrid", dense, applyScoreCutoff: true });
  const uncut = runQuery(candidates, { query: q, max, mode: "hybrid", dense });
  assert.ok(cut.length >= 1 && cut.length <= max);
  assert.ok(cut.length <= uncut.length);
  assertNonIncreasing(cut);
  assert.deepEqual(cut, uncut.slice(0, cut.length), "cutoff is a prefix of the uncut ranking");
  for (let i = 3; i < cut.length; i++) {
    assert.ok(cut[i].score >= cut[i - 1].score * 0.7);
    assert.ok(cut[i].score >= cut[0].score * 0.5);
  }
  if (cut.length < uncut.length && cut.length >= 3) {
    const next = uncut[cut.length];
    const prev = cut.at(-1);
    assert.ok(next.score < prev.score * 0.7 || next.score < cut[0].score * 0.5);
  }
});

test("hybrid file matches carry lexicalScore and an RRF-fused score", async (t) => {
  const { store, embedder } = await makeProject(t, { "overloads.h": OVERLOADS });
  const q = "widget";
  const dense = await denseFor(store, embedder, q);
  const candidates = store.queryCandidates(q, 5, dense);
  const lexicalFiles = runQuery(candidates, { query: q, max: 50, filesOnly: true })
    .filter((r) => !r.reasons.includes("symbol-derived"));
  const hybridFiles = runQuery(candidates, { query: q, max: 50, mode: "hybrid", dense, filesOnly: true })
    .filter((r) => !r.reasons.includes("symbol-derived"));
  assert.ok(hybridFiles.length > 0);
  assert.equal(hybridFiles.length, lexicalFiles.length);

  const lexicalByFile = new Map(lexicalFiles.map((r) => [r.file, r.score]));
  for (const r of hybridFiles) {
    assert.equal(r.matchType, "file");
    assert.equal(r.lexicalScore, lexicalByFile.get(r.file), "lexicalScore is the original file score");
    assert.ok(Number.isInteger(r.lexicalRank) && r.lexicalRank >= 1);
    assert.ok(Math.abs(r.score - (1000 * 0.8) / (60 + r.lexicalRank)) < 1e-9);
  }
  assertNonIncreasing(hybridFiles);

  // Symbol-derived (collapsed) file matches sit just below their symbol in hybrid mode.
  const all = runQuery(candidates, { query: q, max: 50, mode: "hybrid", dense });
  const symbols = all.filter((r) => r.matchType === "symbol");
  assert.ok(symbols.length > 0);
  const collapsedHybrid = runQuery(
    store.queryCandidates("zebra quokka wombat platypus", 5, await denseFor(store, embedder, "zebra quokka wombat platypus")),
    { query: "zebra quokka wombat platypus", max: 50, mode: "hybrid", dense: await denseFor(store, embedder, "zebra quokka wombat platypus"), filesOnly: true }
  ).filter((r) => r.reasons.includes("symbol-derived"));
  for (const r of collapsedHybrid) {
    assert.ok(Number.isInteger(r.denseRank));
    assert.ok(Math.abs(r.score - ((1000 * 0.7) / (60 + r.denseRank) - 0.01)) < 1e-9);
  }
});
