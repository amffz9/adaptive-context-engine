import assert from "node:assert/strict";
import test from "node:test";

import {
  DEFAULT_EMBED_MODEL,
  DEFAULT_EMBED_DEVICE,
  DEFAULT_EMBED_DTYPE,
  EMBED_MODELS,
  bitsToBuffer,
  bufferToBits,
  bufferToFloat32,
  buildEmbedText,
  createEmbedderWithPipeline,
  createFakeEmbedder,
  createTransformersEmbedder,
  defaultModelCacheDir,
  dot,
  float32ToBuffer,
  hamming,
  hashText,
  quantizeBits,
  resolveEmbedModel,
  resolveEmbedDevice,
  resolveEmbedDtype,
} from "../dist/embeddings.js";

const norm = (v) => Math.sqrt(v.reduce((s, x) => s + x * x, 0));

test("quantizeBits sets sign bits and hamming counts differences", () => {
  const a = new Float32Array([1, -1, 0.5, 0, -0.1, 2, 3, -3]);
  const bits = quantizeBits(a);
  assert.equal(bits.length, 1);
  assert.equal(bits[0], 0b01100101);
  const b = new Float32Array([-1, -1, 0.5, 1, -0.1, 2, 3, 3]);
  assert.equal(hamming(bits, quantizeBits(b)), 3);
  assert.equal(quantizeBits(new Float32Array(33)).length, 2);
  const wide = new Float32Array(64).fill(1);
  assert.equal(hamming(quantizeBits(wide), quantizeBits(new Float32Array(64))), 64);
});

test("dot product and buffer round-trips", () => {
  const a = new Float32Array([1, 2, 3]);
  const b = new Float32Array([4, 5, 6]);
  assert.equal(dot(a, b), 32);
  const buf = float32ToBuffer(a);
  assert.equal(buf.byteLength, 12);
  assert.deepEqual(Array.from(bufferToFloat32(buf)), [1, 2, 3]);
  const bits = new Uint32Array([0xdeadbeef, 7]);
  assert.deepEqual(Array.from(bufferToBits(bitsToBuffer(bits))), [0xdeadbeef, 7]);
  assert.equal(hashText("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
  const text = buildEmbedText(
    { kind: "function", name: "foo", signature: "foo(a)", docComment: "Does foo", relativePath: "src/x.ts" },
    1000
  );
  assert.equal(text, "function foo foo(a)\nDoes foo\nsrc/x.ts");
  assert.equal(buildEmbedText({ kind: "k", name: "n", signature: "s", relativePath: "p" }, 5), "k n s");
});

test("resolveEmbedModel precedence and unknown model", () => {
  const saved = process.env.ACE_EMBED_MODEL;
  try {
    delete process.env.ACE_EMBED_MODEL;
    assert.equal(resolveEmbedModel(), DEFAULT_EMBED_MODEL);
    process.env.ACE_EMBED_MODEL = "BAAI/bge-small-en-v1.5";
    assert.equal(resolveEmbedModel(), "BAAI/bge-small-en-v1.5");
    assert.equal(resolveEmbedModel("nomic-ai/nomic-embed-text-v1.5"), "nomic-ai/nomic-embed-text-v1.5");
    assert.throws(() => resolveEmbedModel("nope/model"), /Unknown embedding model "nope\/model".*Snowflake\/snowflake-arctic-embed-xs/);
    process.env.ACE_EMBED_MODEL = "bad/env";
    assert.throws(() => resolveEmbedModel(), /Unknown embedding model "bad\/env"/);
  } finally {
    if (saved === undefined) delete process.env.ACE_EMBED_MODEL;
    else process.env.ACE_EMBED_MODEL = saved;
  }
});

test("embedding model and cache resolution honor an explicit request environment", async () => {
  const requestEnv = {
    HOME: "/request/home",
    ACE_EMBED_MODEL: "BAAI/bge-small-en-v1.5",
    ACE_MODEL_CACHE: "/request/models",
  };
  assert.equal(resolveEmbedModel(undefined, requestEnv), "BAAI/bge-small-en-v1.5");
  assert.equal(defaultModelCacheDir(requestEnv), "/request/models");

  let disposed = 0;
  const run = async (texts) => ({ data: new Float32Array(texts.length * 384), dims: [texts.length, 384] });
  run.dispose = async () => { disposed++; };
  const transformersEnv = {};
  const embedder = await createEmbedderWithPipeline(
    async () => run,
    transformersEnv,
    "Snowflake/snowflake-arctic-embed-xs",
    { allowDownload: false, env: requestEnv }
  );
  assert.equal(transformersEnv.cacheDir, "/request/models");
  await embedder.dispose();
  assert.equal(disposed, 1);
});

test("resolveEmbedDevice precedence, normalization, and unknown device", () => {
  const saved = process.env.ACE_EMBED_DEVICE;
  try {
    delete process.env.ACE_EMBED_DEVICE;
    assert.equal(resolveEmbedDevice(), DEFAULT_EMBED_DEVICE);
    process.env.ACE_EMBED_DEVICE = "webgpu";
    assert.equal(resolveEmbedDevice(), "webgpu");
    assert.equal(resolveEmbedDevice(" DML "), "dml");
    assert.throws(() => resolveEmbedDevice("tpu"), /Unknown embedding device "tpu".*auto, cpu/);
  } finally {
    if (saved === undefined) delete process.env.ACE_EMBED_DEVICE;
    else process.env.ACE_EMBED_DEVICE = saved;
  }
});

test("resolveEmbedDtype precedence, normalization, and unknown dtype", () => {
  const saved = process.env.ACE_EMBED_DTYPE;
  try {
    delete process.env.ACE_EMBED_DTYPE;
    assert.equal(resolveEmbedDtype(), DEFAULT_EMBED_DTYPE);
    process.env.ACE_EMBED_DTYPE = "fp16";
    assert.equal(resolveEmbedDtype(), "fp16");
    assert.equal(resolveEmbedDtype(" FP32 "), "fp32");
    assert.throws(() => resolveEmbedDtype("int4"), /Unknown embedding dtype "int4".*q8, fp16/);
  } finally {
    if (saved === undefined) delete process.env.ACE_EMBED_DTYPE;
    else process.env.ACE_EMBED_DTYPE = saved;
  }
});

function makeSpy(dim, fill = (row, i) => (i === row ? 1 : 0.01)) {
  const calls = { pipeline: [], run: [] };
  const pipelineFn = async (task, model, opts) => {
    calls.pipeline.push([task, model, opts]);
    return async (texts, runOptions) => {
      calls.run.push({ texts, runOptions });
      const data = new Float32Array(texts.length * dim);
      for (let r = 0; r < texts.length; r++) for (let i = 0; i < dim; i++) data[r * dim + i] = fill(r, i);
      return { data, dims: [texts.length, dim] };
    };
  };
  return { calls, pipelineFn };
}

test("spy pipeline: arctic-xs uses q8, cls pooling, and query prefix", async () => {
  const { calls, pipelineFn } = makeSpy(384);
  const env = {};
  const embedder = await createEmbedderWithPipeline(pipelineFn, env, "Snowflake/snowflake-arctic-embed-xs", {
    allowDownload: false,
  });
  assert.deepEqual(calls.pipeline, [[
    "feature-extraction",
    "Snowflake/snowflake-arctic-embed-xs",
    { dtype: "q8", device: "cpu" },
  ]]);
  assert.equal(env.allowRemoteModels, false);
  assert.equal(env.allowLocalModels, true);
  assert.ok(env.cacheDir.endsWith("models"));
  assert.equal(embedder.dim, 384);

  const q = await embedder.embedQuery("find parser");
  assert.equal(q.length, 384);
  assert.deepEqual(calls.run[0].texts, ["Represent this sentence for searching relevant passages: find parser"]);
  assert.deepEqual(calls.run[0].runOptions, { pooling: "cls", normalize: true });

  const docs = await embedder.embedDocs(["a", "b", "c"]);
  assert.equal(docs.length, 3);
  // The store chooses batch sizes (default 1), so a caller's batch reaches ONNX intact.
  assert.deepEqual(calls.run.slice(1, 2).map((c) => c.texts), [["a", "b", "c"]]);
  assert.deepEqual(calls.run[1].runOptions, { pooling: "cls", normalize: true });
  assert.ok(Math.abs(norm(docs[1]) - 1) < 1e-5);

  await embedder.embedDocs(Array.from({ length: 70 }, (_, i) => `d${i}`));
  assert.deepEqual(calls.run.slice(2).map((c) => c.texts.length), [70]);
  assert.equal(embedder.dtype, "q8");
  assert.ok(embedder.getMetrics().inferenceMs >= 0);
  assert.ok(embedder.getMetrics().postProcessMs >= 0);

  // maxChars truncation.
  await embedder.embedDocs(["x".repeat(2000)]);
  assert.equal(calls.run.at(-1).texts[0].length, EMBED_MODELS[DEFAULT_EMBED_MODEL].maxChars);
});

test("spy pipeline: nomic uses mean pooling, prefixes, and 256-dim truncation", async () => {
  const { calls, pipelineFn } = makeSpy(768, () => 0.5);
  const embedder = await createEmbedderWithPipeline(pipelineFn, {}, "nomic-ai/nomic-embed-text-v1.5", {
    allowDownload: true,
  });
  assert.equal(embedder.dim, 256);
  const [doc] = await embedder.embedDocs(["hello"]);
  assert.deepEqual(calls.run[0].texts, ["search_document: hello"]);
  assert.deepEqual(calls.run[0].runOptions, { pooling: "mean", normalize: true });
  assert.equal(doc.length, 256);
  assert.ok(Math.abs(norm(doc) - 1) < 1e-5);
  const q = await embedder.embedQuery("hi");
  assert.deepEqual(calls.run[1].texts, ["search_query: hi"]);
  assert.equal(q.length, 256);
});

test("BAAI uses its Transformers.js-compatible ONNX artifact repository", async () => {
  const { calls, pipelineFn } = makeSpy(384);
  const embedder = await createEmbedderWithPipeline(
    pipelineFn,
    {},
    "BAAI/bge-small-en-v1.5",
    { allowDownload: false, device: "dml", dtype: "fp16" }
  );

  assert.equal(embedder.model, "BAAI/bge-small-en-v1.5");
  assert.deepEqual(calls.pipeline, [[
    "feature-extraction",
    "onnx-community/bge-small-en-v1.5-ONNX",
    { dtype: "fp16", device: "dml" },
  ]]);
  assert.equal(embedder.dtype, "fp16");
});

test("pipeline failures are wrapped as embed_model_unavailable", async () => {
  const failing = async () => {
    throw new Error("ENOTFOUND huggingface.co");
  };
  await assert.rejects(
    createEmbedderWithPipeline(failing, {}, DEFAULT_EMBED_MODEL, { allowDownload: false }),
    (err) => err.message.startsWith("embed_model_unavailable:") && /ENOTFOUND/.test(err.message)
  );
});

test("fake embedder is deterministic and normalized", async () => {
  const a = createFakeEmbedder();
  const b = createFakeEmbedder();
  const [v1] = await a.embedDocs(["parse the file"]);
  const v2 = await b.embedQuery("parse the file");
  assert.equal(v1.length, 8);
  assert.deepEqual(Array.from(v1), Array.from(v2));
  assert.ok(Math.abs(norm(v1) - 1) < 1e-5);
  const [other] = await a.embedDocs(["something else entirely"]);
  assert.notDeepEqual(Array.from(v1), Array.from(other));
  assert.equal(createFakeEmbedder(16).dim, 16);
});

test(
  "real model smoke test (ACE_TEST_REAL_EMBED)",
  { skip: !process.env.ACE_TEST_REAL_EMBED, timeout: 300_000 },
  async () => {
    const start = Date.now();
    const embedder = await createTransformersEmbedder(DEFAULT_EMBED_MODEL, { allowDownload: true });
    const loadMs = Date.now() - start;
    const q = await embedder.embedQuery("parse a source file into symbols");
    const [d1, d2] = await embedder.embedDocs([
      "function parseFile(content, path) parse source into symbols",
      "constant MAX_RETRIES network retry budget",
    ]);
    console.log(`real embed: load ${loadMs}ms, total ${Date.now() - start}ms`);
    assert.equal(embedder.dim, 384);
    assert.equal(q.length, 384);
    assert.ok(Math.abs(norm(q) - 1) < 1e-3);
    assert.ok(Math.abs(norm(d1) - 1) < 1e-3);
    assert.ok(dot(q, d1) > dot(q, d2), "relevant doc should score higher");
  }
);
