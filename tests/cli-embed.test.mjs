import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { DEFAULT_EMBED_MODEL, createFakeEmbedder } from "../dist/embeddings.js";
import { IndexStore } from "../dist/index-store.js";
import { copyCppFixture, tempFixturePrefix } from "./helpers.mjs";
import { runAce, usingNativeBinary } from "./cli-helpers.mjs";

const FAKE = { ACE_EMBEDDER: "fake" };

async function cppRoot(t) {
  const root = await mkdtemp(tempFixturePrefix());
  await copyCppFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });
  return root;
}

test("ace embed (fake embedder) embeds every symbol and is incremental", async (t) => {
  const root = await cppRoot(t);

  const first = await runAce(root, ["embed", "--quiet"], FAKE);
  assert.equal(first.code, 0, first.stderr);
  assert.match(first.stdout, /^Embedded \d+ symbols \(\d+ reused from cache\) with fake \[q8, dim 16, device cpu, batch 1\] in \d+\.\d+s$/m);
  assert.equal(first.stderr, "");

  const json = await runAce(root, ["embed", "--json", "--quiet"], FAKE);
  assert.equal(json.code, 0, json.stderr);
  const payload = JSON.parse(json.stdout);
  assert.equal(payload.ok, true);
  assert.equal(payload.command, "embed");
  assert.equal(payload.data.model, "fake");
  assert.equal(payload.data.device, "cpu");
  assert.equal(payload.data.dtype, "q8");
  assert.equal(payload.data.batchSize, 1);
  assert.equal(payload.data.writeBatchSize, 4096);
  assert.equal(typeof payload.data.timings.inferenceMs, "number");
  assert.equal(payload.data.dim, 16);
  assert.equal(payload.data.embedded, 0);
  assert.equal(payload.data.reused, 0);
  assert.equal(payload.data.total, 0);
  assert.equal(typeof payload.data.elapsedMs, "number");

  const stats = await runAce(root, ["stats", "--quiet"], FAKE);
  assert.equal(stats.code, 0, stats.stderr);
  const match = stats.stdout.match(/^Vectors: (\d+)\/(\d+) symbols \(fake, q8, dim 16\)$/m);
  assert.ok(match, stats.stdout);
  assert.equal(match[1], match[2]);
  assert.ok(Number(match[1]) > 0);

  const forced = await runAce(root, ["embed", "--force", "--device=dml", "--json", "--quiet"], FAKE);
  const forcedPayload = JSON.parse(forced.stdout);
  assert.equal(forcedPayload.data.embedded, Number(match[1]));
  assert.equal(forcedPayload.data.device, "dml");
});

test("ace embed resolves inference settings from flag, config, environment, then defaults", async (t) => {
  const root = await cppRoot(t);

  await writeFile(join(root, ".ace.json"), JSON.stringify({
    embedDevice: "dml",
    embedDtype: "fp16",
    embedBatchSize: "auto",
    embedWriteBatchSize: 7,
  }), "utf-8");
  const configured = await runAce(root, ["embed", "--json", "--quiet"], {
    ...FAKE,
    ACE_EMBED_DEVICE: "webgpu",
    ACE_EMBED_DTYPE: "fp32",
    ACE_EMBED_BATCH_SIZE: "3",
  });
  assert.equal(configured.code, 0, configured.stderr);
  const configuredData = JSON.parse(configured.stdout).data;
  assert.equal(configuredData.device, "dml");
  assert.equal(configuredData.dtype, "fp16");
  assert.equal(configuredData.writeBatchSize, 7);
  assert.ok(configuredData.batchTrials.length > 0);

  const explicit = await runAce(root, [
    "embed", "--device", "auto", "--dtype", "fp32", "--batch-size", "4",
    "--write-batch-size", "9", "--json", "--quiet",
  ], FAKE);
  assert.equal(explicit.code, 0, explicit.stderr);
  const explicitData = JSON.parse(explicit.stdout).data;
  assert.equal(explicitData.device, "auto");
  assert.equal(explicitData.dtype, "fp32");
  assert.equal(explicitData.batchSize, 4);
  assert.equal(explicitData.writeBatchSize, 9);

  await writeFile(join(root, ".ace.json"), "{}", "utf-8");
  const fromEnv = await runAce(root, ["embed", "--json", "--quiet"], {
    ...FAKE,
    ACE_EMBED_DEVICE: "webgpu",
    ACE_EMBED_DTYPE: "fp16",
    ACE_EMBED_BATCH_SIZE: "5",
    ACE_EMBED_WRITE_BATCH_SIZE: "11",
  });
  assert.equal(fromEnv.code, 0, fromEnv.stderr);
  const envData = JSON.parse(fromEnv.stdout).data;
  assert.equal(envData.device, "webgpu");
  assert.equal(envData.dtype, "fp16");
  assert.equal(envData.batchSize, 5);
  assert.equal(envData.writeBatchSize, 11);

  const invalid = await runAce(root, ["embed", "--device", "tpu", "--json", "--quiet"], FAKE);
  assert.equal(invalid.code, 2);
  assert.match(JSON.parse(invalid.stdout).error.message, /Unknown embedding device "tpu"/);

  const invalidBatch = await runAce(root, ["embed", "--batch-size", "0", "--json"], FAKE);
  assert.equal(invalidBatch.code, 2);
  assert.match(JSON.parse(invalidBatch.stdout).error.message, /batch size must be an integer/i);

  const profiled = await runAce(root, ["embed", "--force", "--batch-size", "4", "--profile", "--quiet"], FAKE);
  assert.equal(profiled.code, 0, profiled.stderr);
  assert.match(profiled.stdout, /Timing \(ms\): model/);
  assert.match(profiled.stdout, /tokenize\+infer/);
});

test("ace benchmark compares devices, dtypes, and batch sizes without storing vectors", async (t) => {
  const root = await cppRoot(t);
  const benchmark = await runAce(root, [
    "benchmark",
    "--device", "cpu,dml",
    "--dtype", "q8,fp16",
    "--batch-size", "2,4",
    "--sample-size", "8",
    "--json",
    "--quiet",
  ], FAKE);
  assert.equal(benchmark.code, 0, benchmark.stderr);
  const data = JSON.parse(benchmark.stdout).data;
  assert.equal(data.sampleSize, 8);
  assert.equal(data.results.length, 8);
  assert.ok(data.results.every((result) => result.symbolsPerSecond > 0));
  assert.ok([2, 4].includes(data.recommended.batchSize));

  const stats = await runAce(root, ["stats", "--json", "--quiet"], FAKE);
  assert.equal(JSON.parse(stats.stdout).data.vectors.embedded, 0);
});

test("ace query is hybrid after ace embed and honours --no-embed / --embed-only", async (t) => {
  const root = await cppRoot(t);
  const embed = await runAce(root, ["embed", "--quiet"], FAKE);
  assert.equal(embed.code, 0, embed.stderr);

  const hybrid = await runAce(root, ["query", "widget in the UI tree", "--explain", "--quiet"], FAKE);
  assert.equal(hybrid.code, 0, hybrid.stderr);
  assert.match(hybrid.stdout, /^query "widget in the UI tree" \(hybrid\)$/m);
  assert.match(hybrid.stdout, /dense rank: \d+/);
  assert.match(hybrid.stdout, /dense sim: -?\d\.\d\d/);

  const lexical = await runAce(root, ["query", "widget in the UI tree", "--no-embed", "--json", "--quiet"], FAKE);
  assert.equal(lexical.code, 0, lexical.stderr);
  const lexicalPayload = JSON.parse(lexical.stdout);
  assert.equal(lexicalPayload.data.mode, "lexical");
  for (const result of lexicalPayload.data.results) {
    assert.equal(result.denseRank, undefined);
    assert.equal(result.denseSimilarity, undefined);
  }

  const denseOnly = await runAce(root, ["query", "widget in the UI tree", "--embed-only", "--json", "--quiet"], FAKE);
  assert.equal(denseOnly.code, 0, denseOnly.stderr);
  const densePayload = JSON.parse(denseOnly.stdout);
  assert.equal(densePayload.data.mode, "dense");
  assert.ok(densePayload.data.results.length > 0);
  for (const result of densePayload.data.results) {
    assert.equal(typeof result.denseRank, "number", JSON.stringify(result));
  }

  const conflict = await runAce(root, ["query", "widget", "--no-embed", "--embed-only"], FAKE);
  assert.equal(conflict.code, 2);
});

test("ace query without embeddings stays lexical and hints at ace embed", async (t) => {
  const root = await cppRoot(t);

  const noisy = await runAce(root, ["query", "draw"]);
  assert.equal(noisy.code, 0, noisy.stderr);
  assert.match(noisy.stderr, /ace: run "ace embed" to enable semantic results/);
  assert.match(noisy.stdout, /draw/);

  const silent = await runAce(root, ["query", "draw", "--quiet"]);
  assert.equal(silent.code, 0, silent.stderr);
  assert.equal(silent.stderr, "");

  const stats = await runAce(root, ["stats", "--quiet"]);
  assert.match(stats.stdout, /^Vectors: none \(run "ace embed"\)$/m);

  const denseOnly = await runAce(root, ["query", "draw", "--embed-only", "--json", "--quiet"]);
  assert.equal(denseOnly.code, 5);
  const payload = JSON.parse(denseOnly.stdout);
  assert.equal(payload.ok, false);
  assert.equal(payload.error.code, "embed_unavailable");
});

// Writes vectors through the Node IndexStore (index.db), which a native build never reads; the
// Rust translation is crates/ace-cli/tests/embed_cli.rs.
test(
  "ace query falls back to lexical when vectors exist but the model cache is missing",
  { skip: usingNativeBinary ? "Node-only: replaced by crates/ace-cli/tests/embed_cli.rs for the native binary" : false },
  async (t) => {
    const root = await cppRoot(t);
    const store = new IndexStore(root);
    await store.init();
    const fake = createFakeEmbedder(16);
    await store.embedProject({ ...fake, model: DEFAULT_EMBED_MODEL });
    store.close();

    const env = { ACE_MODEL_CACHE: join(root, "missing-model-cache") };
    const noisy = await runAce(root, ["query", "draw", "--json"], env);
    assert.equal(noisy.code, 0, noisy.stderr);
    assert.match(noisy.stderr, /embedding model unavailable, using lexical search/);
    assert.equal(JSON.parse(noisy.stdout).data.mode, "lexical");

    const silent = await runAce(root, ["query", "draw", "--json", "--quiet"], env);
    assert.equal(silent.code, 0, silent.stderr);
    assert.equal(silent.stderr, "");
    assert.equal(JSON.parse(silent.stdout).data.mode, "lexical");

    const denseOnly = await runAce(root, ["query", "draw", "--embed-only", "--json", "--quiet"], env);
    assert.equal(denseOnly.code, 5);
    assert.equal(JSON.parse(denseOnly.stdout).error.code, "embed_unavailable");
  },
);
