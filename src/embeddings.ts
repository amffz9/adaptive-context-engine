// Dense (vector) embeddings for semantic search. The storage layer codes
// against `Embedder` / `EmbedderOptions` / `EmbedderFactory`; the
// transformers.js (ONNX) loader lives here too, behind an injectable
// pipeline function so tests can spy on it without loading a model.

import { createHash } from "node:crypto";
import os from "node:os";
import path from "node:path";

export interface Embedder {
  /** Model identifier (e.g. "Snowflake/snowflake-arctic-embed-xs"). */
  readonly model: string;
  /** Numeric precision used by the ONNX model. Part of vector-cache identity. */
  readonly dtype: EmbedDtype;
  /** Vector dimensionality stored for this model (after any truncation). */
  readonly dim: number;
  /** Maximum composed symbol text length accepted by this model configuration. */
  readonly maxChars: number;
  /** Embed document texts (doc prefix applied internally). Returns normalized vectors. */
  embedDocs(texts: string[]): Promise<Float32Array[]>;
  /** Embed a single query (query prefix applied internally). Returns a normalized vector. */
  embedQuery(text: string): Promise<Float32Array>;
  /** Cumulative timing for work performed by this embedder instance. */
  getMetrics(): EmbedderMetrics;
  /** Release native/model resources held by this embedder. Safe to call once it is idle. */
  dispose(): Promise<void>;
}

export interface EmbedderMetrics {
  /** Tokenization plus ONNX execution time. */
  inferenceMs: number;
  /** Tensor splitting, truncation, and normalization time. */
  postProcessMs: number;
}

export interface EmbedderOptions {
  /** Allow downloading the model from the Hugging Face Hub if not cached. */
  allowDownload: boolean;
  /** Request-scoped environment used to resolve ACE_MODEL_CACHE. */
  env?: NodeJS.ProcessEnv;
  /** Explicit cache directory, taking precedence over env and the default. */
  modelCacheDir?: string;
  /** ONNX execution device. Defaults to CPU for predictable compatibility. */
  device?: EmbedDevice;
  /** ONNX model precision. Defaults to q8. */
  dtype?: EmbedDtype;
}

export type EmbedderFactory = (model: string, options: EmbedderOptions) => Promise<Embedder>;

// ---------------------------------------------------------------------------
// Model registry
// ---------------------------------------------------------------------------

export interface EmbedModelConfig {
  /** Alternate Hub repository containing Transformers.js-ready ONNX artifacts. */
  sourceModel?: string;
  /** Native output dimensionality of the model. */
  dim: number;
  /** Stored dimensionality (Matryoshka truncation, then re-normalize). Defaults to `dim`. */
  storeDim?: number;
  pooling: "cls" | "mean";
  normalize: true;
  docPrefix: string;
  queryPrefix: string;
  /** Input texts are truncated to this many characters before embedding. */
  maxChars: number;
}

const BGE_QUERY_PREFIX = "Represent this sentence for searching relevant passages: ";

export const DEFAULT_EMBED_MODEL = "Snowflake/snowflake-arctic-embed-xs";

export const EMBED_DEVICES = ["auto", "cpu", "gpu", "webgpu", "cuda", "dml", "coreml"] as const;
export type EmbedDevice = (typeof EMBED_DEVICES)[number];
export const DEFAULT_EMBED_DEVICE: EmbedDevice = "cpu";

export const EMBED_DTYPES = ["q8", "fp16", "fp32"] as const;
export type EmbedDtype = (typeof EMBED_DTYPES)[number];
export const DEFAULT_EMBED_DTYPE: EmbedDtype = "q8";

export const EMBED_MODELS: Record<string, EmbedModelConfig> = {
  "Snowflake/snowflake-arctic-embed-xs": {
    dim: 384,
    pooling: "cls",
    normalize: true,
    docPrefix: "",
    queryPrefix: BGE_QUERY_PREFIX,
    maxChars: 800,
  },
  "BAAI/bge-small-en-v1.5": {
    sourceModel: "onnx-community/bge-small-en-v1.5-ONNX",
    dim: 384,
    pooling: "cls",
    normalize: true,
    docPrefix: "",
    queryPrefix: BGE_QUERY_PREFIX,
    maxChars: 800,
  },
  "nomic-ai/nomic-embed-text-v1.5": {
    dim: 768,
    storeDim: 256,
    pooling: "mean",
    normalize: true,
    docPrefix: "search_document: ",
    queryPrefix: "search_query: ",
    maxChars: 800,
  },
  "jinaai/jina-embeddings-v2-base-code": {
    dim: 768,
    pooling: "mean",
    normalize: true,
    docPrefix: "",
    queryPrefix: "",
    maxChars: 800,
  },
};

/** Resolve the model name: explicit argument > ACE_EMBED_MODEL env > default. */
export function resolveEmbedModel(name?: string, env: NodeJS.ProcessEnv = process.env): string {
  const resolved = name?.trim() || env.ACE_EMBED_MODEL?.trim() || DEFAULT_EMBED_MODEL;
  if (!(resolved in EMBED_MODELS)) {
    throw new Error(
      `Unknown embedding model "${resolved}". Supported: ${Object.keys(EMBED_MODELS).join(", ")}`
    );
  }
  return resolved;
}

/** Resolve the inference device: explicit argument > ACE_EMBED_DEVICE env > CPU. */
export function resolveEmbedDevice(name?: string, env: NodeJS.ProcessEnv = process.env): EmbedDevice {
  const resolved =
    name?.trim().toLowerCase() ||
    env.ACE_EMBED_DEVICE?.trim().toLowerCase() ||
    DEFAULT_EMBED_DEVICE;
  if (!(EMBED_DEVICES as readonly string[]).includes(resolved)) {
    throw new Error(
      `Unknown embedding device "${resolved}". Supported: ${EMBED_DEVICES.join(", ")}`
    );
  }
  return resolved as EmbedDevice;
}

/** Resolve model precision: explicit argument > ACE_EMBED_DTYPE env > q8. */
export function resolveEmbedDtype(name?: string, env: NodeJS.ProcessEnv = process.env): EmbedDtype {
  const resolved =
    name?.trim().toLowerCase() ||
    env.ACE_EMBED_DTYPE?.trim().toLowerCase() ||
    DEFAULT_EMBED_DTYPE;
  if (!(EMBED_DTYPES as readonly string[]).includes(resolved)) {
    throw new Error(`Unknown embedding dtype "${resolved}". Supported: ${EMBED_DTYPES.join(", ")}`);
  }
  return resolved as EmbedDtype;
}

export function getEmbedModelConfig(name: string): EmbedModelConfig {
  const config = EMBED_MODELS[name];
  if (!config) {
    throw new Error(
      `Unknown embedding model "${name}". Supported: ${Object.keys(EMBED_MODELS).join(", ")}`
    );
  }
  return config;
}

export function defaultModelCacheDir(env: NodeJS.ProcessEnv = process.env): string {
  return env.ACE_MODEL_CACHE || path.join(env.HOME || os.homedir(), ".cache", "ace", "models");
}

// ---------------------------------------------------------------------------
// Math / encoding helpers
// ---------------------------------------------------------------------------

export function dot(a: Float32Array, b: Float32Array): number {
  const n = Math.min(a.length, b.length);
  let sum = 0;
  for (let i = 0; i < n; i++) sum += a[i] * b[i];
  return sum;
}

export function normalizeInPlace(vec: Float32Array): Float32Array {
  let sum = 0;
  for (let i = 0; i < vec.length; i++) sum += vec[i] * vec[i];
  const norm = Math.sqrt(sum);
  if (norm > 0) for (let i = 0; i < vec.length; i++) vec[i] /= norm;
  return vec;
}

/** Sign-bit quantization: bit i set when vec[i] > 0. ceil(dim/32) words. */
export function quantizeBits(vec: Float32Array): Uint32Array {
  const words = new Uint32Array(Math.ceil(vec.length / 32));
  for (let i = 0; i < vec.length; i++) {
    if (vec[i] > 0) words[i >>> 5] |= 1 << (i & 31);
  }
  return words;
}

function popcount32(x: number): number {
  x = x - ((x >>> 1) & 0x55555555);
  x = (x & 0x33333333) + ((x >>> 2) & 0x33333333);
  return (((x + (x >>> 4)) & 0x0f0f0f0f) * 0x01010101) >>> 24;
}

export function hamming(a: Uint32Array, b: Uint32Array): number {
  const n = Math.min(a.length, b.length);
  let total = 0;
  for (let i = 0; i < n; i++) total += popcount32((a[i] ^ b[i]) >>> 0);
  return total;
}

// Node is little-endian on every supported platform; the typed array's own
// backing store is therefore already the on-disk LE layout.
export function float32ToBuffer(v: Float32Array): Buffer {
  return Buffer.from(v.buffer, v.byteOffset, v.byteLength);
}

export function bufferToFloat32(b: Buffer): Float32Array {
  const copy = new Uint8Array(b.byteLength);
  copy.set(b);
  return new Float32Array(copy.buffer, 0, Math.floor(b.byteLength / 4));
}

export function bitsToBuffer(v: Uint32Array): Buffer {
  return Buffer.from(v.buffer, v.byteOffset, v.byteLength);
}

export function bufferToBits(b: Buffer): Uint32Array {
  const copy = new Uint8Array(b.byteLength);
  copy.set(b);
  return new Uint32Array(copy.buffer, 0, Math.floor(b.byteLength / 4));
}

export function hashText(text: string): string {
  return createHash("sha1").update(text).digest("hex");
}

export interface EmbedTextInput {
  kind: string;
  name: string;
  signature: string;
  docComment?: string | null;
  relativePath: string;
}

export function buildEmbedText(input: EmbedTextInput, maxChars: number): string {
  const text = `${input.kind} ${input.name} ${input.signature}\n${input.docComment ?? ""}\n${input.relativePath}`;
  return truncateText(text, maxChars);
}

export function truncateText(text: string, maxChars: number): string {
  return text.length > maxChars ? text.slice(0, maxChars) : text;
}

// ---------------------------------------------------------------------------
// transformers.js loader
// ---------------------------------------------------------------------------

// One text per model call. Batches pad every text to the longest one in the batch,
// and on CPU that padding costs more than batching saves: on 2,000 CppSample symbols
// with arctic-embed-xs, batch 1 took 4.6 s and 257 MB RSS, batch 32 took 16.2 s
// and 956 MB. Re-measure for other models and for GPU execution providers.
export const EMBED_BATCH_SIZE = 1;
export const EMBED_MODEL_UNAVAILABLE = "embed_model_unavailable:";

/** Minimal shape of a transformers.js feature-extraction output tensor. */
export interface PipelineTensor {
  data: ArrayLike<number>;
  dims: number[];
}

export type PipelineRunOptions = { pooling: "cls" | "mean"; normalize: boolean };
export type PipelineRun = (texts: string[], options: PipelineRunOptions) => Promise<PipelineTensor>;
export type DisposablePipelineRun = PipelineRun & { dispose?: () => void | Promise<void> };
export type PipelineFn = (
  task: "feature-extraction",
  model: string,
  options: { dtype: EmbedDtype; device: EmbedDevice }
) => Promise<DisposablePipelineRun>;

export interface TransformersEnv {
  cacheDir?: string;
  allowRemoteModels?: boolean;
  allowLocalModels?: boolean;
  [key: string]: unknown;
}

function splitTensor(output: PipelineTensor, expectedRows: number): Float32Array[] {
  const dims = output.dims;
  const dim = dims[dims.length - 1];
  const rows = dims.length >= 2 ? dims.slice(0, -1).reduce((a, b) => a * b, 1) : 1;
  if (rows !== expectedRows) {
    throw new Error(`Embedding output has ${rows} rows, expected ${expectedRows}`);
  }
  const data = output.data;
  const vectors: Float32Array[] = [];
  for (let r = 0; r < rows; r++) {
    const vec = new Float32Array(dim);
    const base = r * dim;
    for (let i = 0; i < dim; i++) vec[i] = data[base + i];
    vectors.push(vec);
  }
  return vectors;
}

function postProcess(vec: Float32Array, config: EmbedModelConfig): Float32Array {
  const storeDim = config.storeDim ?? config.dim;
  if (vec.length !== config.dim) {
    throw new Error(`Model returned ${vec.length}-dim vectors, expected ${config.dim}`);
  }
  if (storeDim < vec.length) return normalizeInPlace(vec.slice(0, storeDim));
  return normalizeInPlace(vec);
}

/**
 * Build an embedder around an injected `pipeline` function and `env` object.
 * `createTransformersEmbedder` wires the real transformers.js import; tests
 * pass spies to assert exact call arguments.
 */
export async function createEmbedderWithPipeline(
  pipelineFn: PipelineFn,
  envObj: TransformersEnv,
  model: string,
  options: EmbedderOptions
): Promise<Embedder> {
  const name = resolveEmbedModel(model, options.env);
  const config = getEmbedModelConfig(name);
  const device = resolveEmbedDevice(options.device, options.env);
  const dtype = resolveEmbedDtype(options.dtype, options.env);
  const metrics: EmbedderMetrics = { inferenceMs: 0, postProcessMs: 0 };

  envObj.cacheDir = options.modelCacheDir ?? defaultModelCacheDir(options.env);
  envObj.allowRemoteModels = options.allowDownload;
  envObj.allowLocalModels = true;

  let run: DisposablePipelineRun;
  try {
    run = await pipelineFn("feature-extraction", config.sourceModel ?? name, { dtype, device });
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    const hint = options.allowDownload
      ? "check network access to huggingface.co"
      : "run with downloads enabled to fetch it";
    throw new Error(`${EMBED_MODEL_UNAVAILABLE} ${name} could not be loaded (${hint}): ${detail}`, {
      cause: error,
    });
  }

  const runOptions: PipelineRunOptions = { pooling: config.pooling, normalize: config.normalize };
  const storeDim = config.storeDim ?? config.dim;

  async function embedBatch(texts: string[]): Promise<Float32Array[]> {
    if (texts.length === 0) return [];
    const inferenceStart = performance.now();
    const output = await run(texts, runOptions);
    metrics.inferenceMs += performance.now() - inferenceStart;
    const postStart = performance.now();
    const vectors = splitTensor(output, texts.length).map((v) => postProcess(v, config));
    metrics.postProcessMs += performance.now() - postStart;
    return vectors;
  }

  return {
    model: name,
    dtype,
    dim: storeDim,
    maxChars: config.maxChars,
    async embedDocs(texts) {
      const prepared = texts.map((t) => truncateText(config.docPrefix + t, config.maxChars));
      return embedBatch(prepared);
    },
    async embedQuery(text) {
      const [vec] = await embedBatch([truncateText(config.queryPrefix + text, config.maxChars)]);
      return vec;
    },
    getMetrics() {
      return { ...metrics };
    },
    async dispose() {
      await run.dispose?.();
    },
  };
}

export const createTransformersEmbedder: EmbedderFactory = async (model, options) => {
  let mod: typeof import("@huggingface/transformers");
  try {
    mod = await import("@huggingface/transformers");
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`${EMBED_MODEL_UNAVAILABLE} @huggingface/transformers is not installed: ${detail}`, {
      cause: error,
    });
  }
  const pipelineFn: PipelineFn = async (task, name, opts) => {
    const extractor = await mod.pipeline(task, name, opts as never);
    const run = ((texts, runOptions) => extractor(texts, runOptions)) as DisposablePipelineRun;
    const disposable = extractor as unknown as { dispose?: () => void | Promise<void> };
    if (typeof disposable.dispose === "function") {
      run.dispose = () => disposable.dispose!();
    }
    return run;
  };
  return createEmbedderWithPipeline(pipelineFn, mod.env as unknown as TransformersEnv, model, options);
};

// ---------------------------------------------------------------------------
// Deterministic fake embedder for tests
// ---------------------------------------------------------------------------

/** Stable, model-free embedder: hashed bag-of-tokens projected into `dim` dims, unit-normalized. */
export function createFakeEmbedder(dim = 8): Embedder {
  function embedOne(text: string): Float32Array {
    const vec = new Float32Array(dim);
    const tokens = text.toLowerCase().split(/[^a-z0-9_]+/).filter(Boolean);
    for (const token of tokens) {
      const digest = createHash("sha1").update(token).digest();
      for (let i = 0; i < dim; i++) {
        const byte = digest[i % digest.length];
        vec[i] += ((byte / 255) * 2 - 1) * (1 + (i % 3));
      }
    }
    if (tokens.length === 0) vec[0] = 1;
    return normalizeInPlace(vec);
  }
  return {
    model: "fake",
    dtype: DEFAULT_EMBED_DTYPE,
    dim,
    maxChars: 800,
    async embedDocs(texts) {
      return texts.map(embedOne);
    },
    async embedQuery(text) {
      return embedOne(text);
    },
    getMetrics() {
      return { inferenceMs: 0, postProcessMs: 0 };
    },
    async dispose() {
      // The fake owns no native resources, but follows the same lifecycle contract.
    },
  };
}
