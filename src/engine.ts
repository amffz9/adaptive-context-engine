import { execFile as execFileCb, fork } from "child_process";
import { readFileSync, realpathSync, statSync } from "fs";
import { stat } from "fs/promises";
import { dirname, join, relative, resolve } from "path";
import { promisify } from "util";
import {
  type AceCommand,
  type CommandEnvelope,
  type EmbedBenchmarkData,
  type EmbedData,
  type ErrorCode,
  type StatsData,
  type InspectData,
  type LocateData,
  type LsData,
  type QueryData,
  type QueryMode,
  type RefsData,
  type ReindexData,
  type SearchData,
  type Suggestion,
} from "./contracts.js";
import {
  EMBED_MODEL_UNAVAILABLE,
  createFakeEmbedder,
  createTransformersEmbedder,
  defaultModelCacheDir,
  getEmbedModelConfig,
  resolveEmbedDevice,
  resolveEmbedDtype,
  resolveEmbedModel,
  type EmbedDevice,
  type EmbedDtype,
  type EmbedderFactory,
} from "./embeddings.js";
import { canonicalRoot, resolveIndexLocation, listCachedIndexes, removeCachedIndexes, clearAllCachedIndexes, IndexLocationUsageError } from "./index-location.js";
import { IndexStore, type DenseCandidate } from "./index-store.js";
import { supportedExtensions } from "./parser.js";
import { runQuery } from "./query.js";
import { renderJson, renderText } from "./render.js";
import { Retrieval } from "./retrieval.js";
import { getExtension } from "./util.js";
import { VALID_SYMBOL_KINDS, type RetrievalLevel, type SymbolKind } from "./types.js";
import {
  AceArgumentError,
  type AceArgs as Args,
  getFlagValues,
  getLastFlagValue,
  hasFlag,
  parseArgs,
} from "./arguments.js";

const execFile = promisify(execFileCb);

export interface StoreInit {
  indexed: number;
  cached: number;
  elapsed: number;
}

export interface AceOutput {
  write(chunk: string | Uint8Array): unknown;
}

export interface AceRuntime {
  getStore?: (
    root: string,
    quiet: boolean,
    initialize: boolean,
    env: NodeJS.ProcessEnv,
    stderr: AceOutput,
    hooks: StoreHooks
  ) => Promise<{ store: IndexStore; init: StoreInit; release?: () => void }>;
  embedderFactory?: EmbedderFactory;
  platform?: NodeJS.Platform;
}

export interface RunAceOptions {
  argv: string[];
  cwd: string;
  env: NodeJS.ProcessEnv;
  stdout: AceOutput;
  stderr: AceOutput;
  fallbackReason?: string;
  runtime?: AceRuntime;
  /** Live progress lines for long indexing and embedding work; defaults to stderr. */
  progress?: AceOutput;
  /** Aborted when nobody is waiting for the answer any more (the daemon's client left). */
  signal?: AbortSignal;
}

/** Per-request callbacks a store runs during a full validation. */
export interface StoreHooks {
  onIndexProgress?: (done: number, total: number) => void;
  signal?: AbortSignal;
}

function progressInterval(env: NodeJS.ProcessEnv, fallback: number): number {
  const value = Number(env.ACE_PROGRESS_INTERVAL_MS);
  return env.ACE_PROGRESS_INTERVAL_MS !== undefined && Number.isFinite(value) && value >= 0 ? value : fallback;
}

/**
 * Report a long full validation, such as the first index of a large root, so
 * a caller never waits without output. Quick validations print nothing.
 */
function indexProgress(root: string, context: ExecutionContext, quiet: boolean): StoreHooks["onIndexProgress"] {
  if (quiet) return undefined;
  const interval = progressInterval(context.env, 5000);
  let last = Date.now();
  return (done, total) => {
    const now = Date.now();
    if (now - last < interval) return;
    last = now;
    context.progress!.write(`[ace] indexing ${root}: ${done}/${total} files…\n`);
  };
}

interface ExecutionContext extends RunAceOptions {
  embedderFactory: EmbedderFactory;
  useFakeEmbedder: boolean;
}

const commandAliases: Record<string, AceCommand> = {
  benchmark: "benchmark",
  cache: "cache",
  embed: "embed",
  inspect: "inspect",
  i: "inspect",
  locate: "locate",
  f: "locate",
  search: "search",
  s: "search",
  refs: "refs",
  r: "refs",
  query: "query",
  q: "query",
  ls: "ls",
  l: "ls",
  stats: "stats",
  reindex: "reindex",
};

class CliError extends Error {
  constructor(
    readonly code: ErrorCode,
    readonly exitCode: number,
    message: string
  ) {
    super(message);
  }
}

function parseKindFlags(args: Args): SymbolKind[] | undefined {
  const values = [
    ...getFlagValues(args, "kinds").flatMap((value) =>
      value.split(",").map((kind) => kind.trim().toLowerCase())
    ),
    ...getFlagValues(args, "kind").map((kind) => kind.trim().toLowerCase()),
  ].filter(Boolean);

  if (values.length === 0) return undefined;

  const validKinds: readonly string[] = VALID_SYMBOL_KINDS;
  for (const value of values) {
    if (!validKinds.includes(value)) {
      throw new CliError(
        "usage",
        2,
        `Invalid --kinds value: ${value}. Valid kinds: ${VALID_SYMBOL_KINDS.join(", ")}`
      );
    }
  }

  return values as SymbolKind[];
}

function parseMax(args: Args, fallback = 20): number {
  const raw = getLastFlagValue(args, "max");
  if (!raw) return fallback;
  const value = Number.parseInt(raw, 10);
  if (!Number.isFinite(value) || value <= 0) {
    throw new CliError("usage", 2, `Invalid --max value: ${raw}`);
  }
  return value;
}

async function ensureDirectory(path: string, source: string, cwd: string): Promise<string> {
  const root = resolve(cwd, path);
  let info;
  try {
    info = await stat(root);
  } catch {
    throw new CliError("usage", 2, `${source} does not exist: ${root}`);
  }

  if (!info.isDirectory()) {
    throw new CliError("usage", 2, `${source} is not a directory: ${root}`);
  }

  return root;
}

/**
 * The enclosing Git work tree, found by walking up to a `.git` entry instead of
 * spawning `git rev-parse` (~10 ms per call). Returns undefined whenever Git
 * itself could answer differently, so the caller asks Git: GIT_* variables,
 * a repository owned by another user (safe.directory), or a filesystem boundary
 * (GIT_DISCOVERY_ACROSS_FILESYSTEM).
 */
export function findGitWorkTree(cwd: string, env: NodeJS.ProcessEnv): string | null | undefined {
  if (Object.keys(env).some((key) => key.startsWith("GIT_"))) return undefined;
  // Git starts from the physical working directory, as the OS reports it.
  let directory: string;
  let device: number;
  try {
    directory = realpathSync.native(resolve(cwd));
    device = statSync(directory).dev;
  } catch {
    return undefined;
  }
  for (;;) {
    const marker = join(directory, ".git");
    let info;
    try {
      info = statSync(marker);
    } catch { /* keep walking */ }
    if (info) {
      let valid = false;
      try {
        valid = info.isDirectory()
          ? statSync(join(marker, "HEAD")).isFile()
          : readFileSync(marker, "utf8").startsWith("gitdir:");
      } catch { /* not a repository */ }
      if (!valid) return undefined;
      if (info.uid !== process.getuid?.()) return undefined;
      return directory;
    }
    const parent = dirname(directory);
    if (parent === directory) return null;
    try {
      if (statSync(parent).dev !== device) return undefined;
    } catch {
      return undefined;
    }
    directory = parent;
  }
}

async function detectGitRoot(cwd: string, env: NodeJS.ProcessEnv): Promise<string | null> {
  const found = findGitWorkTree(cwd, env);
  if (found !== undefined) return found;
  try {
    const { stdout } = await execFile("git", ["rev-parse", "--show-toplevel"], { cwd, env });
    const root = stdout.trim();
    return root ? resolve(root) : null;
  } catch {
    return null;
  }
}

async function findProjectRoot(args: Args, cwd: string, env: NodeJS.ProcessEnv): Promise<string> {
  const rootFlag = getLastFlagValue(args, "root");
  if (rootFlag) {
    return ensureDirectory(rootFlag, "--root", cwd);
  }

  if (env.ACE_ROOT) {
    return ensureDirectory(env.ACE_ROOT, "ACE_ROOT", cwd);
  }

  const gitRoot = await detectGitRoot(cwd, env);
  return gitRoot ?? resolve(cwd);
}

function resolveProjectPath(root: string, inputPath: string): string {
  return resolve(root, inputPath);
}

function resolveFrom(root: string, args: Args): string | undefined {
  const from = getLastFlagValue(args, "from");
  if (!from) return undefined;
  return relative(root, resolveProjectPath(root, from));
}

// Reads an optional embedding setting from `<root>/.ace.json`. Sibling of
// macros.ts `loadMacroConfig`; a missing or unparsable file yields undefined
// (the macro loader reports invalid JSON on its own path).
function loadEmbedConfigValue(
  projectRoot: string,
  key: "embedModel" | "embedDevice" | "embedDtype" | "embedBatchSize" | "embedWriteBatchSize"
): unknown {
  let raw: string;
  try {
    raw = readFileSync(resolve(projectRoot, ".ace.json"), "utf-8");
  } catch {
    return undefined;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return undefined;
  }
  const value = (parsed as Record<string, unknown>)?.[key];
  if (value === undefined || value === null) return undefined;
  return value;
}

function loadEmbedStringConfigValue(
  projectRoot: string,
  key: "embedModel" | "embedDevice" | "embedDtype"
): string | undefined {
  const value = loadEmbedConfigValue(projectRoot, key);
  if (value === undefined) return undefined;
  if (typeof value !== "string" || value.trim() === "") {
    throw new CliError("usage", 2, `.ace.json: ${key} must be a non-empty string`);
  }
  return value.trim();
}

function resolveCliEmbedDevice(root: string, args: Args, env: NodeJS.ProcessEnv): EmbedDevice {
  const requested =
    getLastFlagValue(args, "device") ?? loadEmbedStringConfigValue(root, "embedDevice");
  try {
    return resolveEmbedDevice(requested, env);
  } catch (error) {
    throw new CliError("usage", 2, (error as Error).message);
  }
}

function resolveCliEmbedDtype(root: string, args: Args, env: NodeJS.ProcessEnv): EmbedDtype {
  const requested =
    getLastFlagValue(args, "dtype") ?? loadEmbedStringConfigValue(root, "embedDtype");
  try {
    return resolveEmbedDtype(requested, env);
  } catch (error) {
    throw new CliError("usage", 2, (error as Error).message);
  }
}

function parsePositiveInteger(value: unknown, label: string): number {
  const parsed = typeof value === "number" ? value : Number(String(value));
  if (!Number.isInteger(parsed) || parsed < 1 || parsed > 4096) {
    throw new CliError("usage", 2, `${label} must be an integer from 1 to 4096`);
  }
  return parsed;
}

function resolveCliBatchSize(root: string, args: Args, env: NodeJS.ProcessEnv): number | "auto" | undefined {
  const raw =
    getLastFlagValue(args, "batch-size") ??
    loadEmbedConfigValue(root, "embedBatchSize") ??
    env.ACE_EMBED_BATCH_SIZE;
  // Unset keeps the store default: one text per model call.
  if (raw === undefined) return undefined;
  if (typeof raw === "string" && raw.trim().toLowerCase() === "auto") return "auto";
  return parsePositiveInteger(raw, "Embedding batch size");
}

function resolveCliWriteBatchSize(root: string, args: Args, env: NodeJS.ProcessEnv): number {
  const raw =
    getLastFlagValue(args, "write-batch-size") ??
    loadEmbedConfigValue(root, "embedWriteBatchSize") ??
    env.ACE_EMBED_WRITE_BATCH_SIZE ??
    4096;
  return parsePositiveInteger(raw, "Embedding write batch size");
}

function getFlagList(args: Args, key: string): string[] {
  return getFlagValues(args, key)
    .flatMap((value) => value.split(/[,\s]+/))
    .map((value) => value.trim())
    .filter(Boolean);
}

// ONNX Runtime WebGPU can crash during native shutdown, so WebGPU work runs in
// a child process that reports success over IPC before it exits.
async function runWebGpuWorker(options: RunAceOptions): Promise<number> {
  return new Promise((resolveWorker) => {
    let succeeded = false;
    const child = fork(options.argv[1], options.argv.slice(2), {
      cwd: options.cwd,
      env: { ...options.env, ACE_WEBGPU_WORKER: "1", ACE_NO_DAEMON: "1" },
      stdio: ["inherit", "inherit", "inherit", "ipc"],
    });
    child.on("message", (message) => {
      if ((message as { aceSuccess?: unknown })?.aceSuccess === true) succeeded = true;
    });
    child.on("error", () => resolveWorker(1));
    child.on("exit", (code) => resolveWorker(succeeded ? 0 : (code ?? 1)));
  });
}

function isEmbedModelUnavailable(error: unknown): error is Error {
  return error instanceof Error && error.message.startsWith(EMBED_MODEL_UNAVAILABLE);
}

function embedUnavailableError(error: Error, env: NodeJS.ProcessEnv): CliError {
  return new CliError(
    "embed_unavailable",
    5,
    `${error.message}\nHint: the model is downloaded from huggingface.co on first use and cached in ` +
      `${defaultModelCacheDir(env)} (override with ACE_MODEL_CACHE). Check network access, or copy a ` +
      `populated cache directory to an offline machine.`
  );
}

function makeEnvelope<T>(
  root: string,
  command: AceCommand,
  data: T,
  suggestions: Suggestion[] = [],
  stats: CommandEnvelope<T>["stats"] = {},
  warnings: string[] = []
): CommandEnvelope<T> {
  return {
    ok: true,
    command,
    root,
    data,
    warnings,
    suggestions,
    stats,
  };
}

function makeErrorEnvelope(
  root: string,
  command: AceCommand | string,
  error: CliError
): CommandEnvelope<null> {
  return {
    ok: false,
    command,
    root,
    data: null,
    error: {
      code: error.code,
      message: error.message,
    },
    warnings: [],
    suggestions: [],
    stats: {},
  };
}

async function getStore(
  root: string,
  quiet: boolean,
  initialize: boolean,
  context: ExecutionContext
): Promise<{ store: IndexStore; init: StoreInit; release?: () => void; owned: boolean }> {
  if (context.runtime?.getStore) {
    const hooks = { onIndexProgress: indexProgress(root, context, quiet), signal: context.signal };
    const result = await context.runtime.getStore(root, quiet, initialize, context.env, context.stderr, hooks);
    if (!quiet && result.init.indexed > 0) {
      context.stderr.write(`[ace] indexed ${result.init.indexed} files (${result.init.cached} cached) in ${result.init.elapsed}ms\n`);
    }
    return { ...result, owned: false };
  }
  const store = new IndexStore(root, {
    quiet,
    env: context.env,
    stderr: context.stderr,
    cwd: context.cwd,
    onIndexProgress: indexProgress(root, context, quiet),
    signal: context.signal,
  });
  let init: StoreInit;
  try {
    init = initialize
      ? await store.init()
      : { indexed: 0, cached: store.fileCount, elapsed: 0 };
  } catch (error) {
    store.close();
    throw error;
  }

  if (!quiet && init.indexed > 0) {
    context.stderr.write(
      `[ace] indexed ${init.indexed} files (${init.cached} cached) in ${init.elapsed}ms\n`
    );
  }

  return { store, init, owned: true };
}

async function cmdInspect(
  store: IndexStore,
  root: string,
  args: Args
): Promise<CommandEnvelope<InspectData>> {
  const filePath = args.positional[0];
  if (!filePath) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace inspect <file> [--level L0|L1|L2|L3] [--symbols a,b | --symbol a --symbol b] [--kinds class,method,property] [--json] [--quiet] [--root path]"
    );
  }

  const rawLevel = getLastFlagValue(args, "level");
  const level = (rawLevel ? rawLevel.toUpperCase() : "L1") as RetrievalLevel;
  if (!["L0", "L1", "L2", "L3"].includes(level)) {
    throw new CliError("usage", 2, `Invalid --level value: ${rawLevel}. Must be one of L0, L1, L2, L3.`);
  }
  const symbols = [
    ...getFlagValues(args, "symbols").flatMap((value) =>
      value.split(",").map((symbol) => symbol.trim())
    ),
    ...getFlagValues(args, "symbol").map((symbol) => symbol.trim()),
  ].filter(Boolean);
  const kinds = parseKindFlags(args);
  const retrieval = new Retrieval(store);

  const resolvedPath = resolveProjectPath(root, filePath);
  let pathInfo;
  try {
    pathInfo = await stat(resolvedPath);
  } catch {
    throw new CliError("not_found", 3, `File not found: ${resolvedPath}`);
  }
  if (!pathInfo.isFile()) {
    throw new CliError("not_found", 3, `Not a file: ${resolvedPath}`);
  }

  if (!supportedExtensions().includes(getExtension(resolvedPath))) {
    throw new CliError("unsupported", 3, `Unsupported file type: ${resolvedPath}`);
  }

  try {
    const result = await retrieval.inspectData(
      resolvedPath,
      level,
      symbols.length > 0 ? symbols : undefined,
      kinds
    );
    return makeEnvelope(
      root,
      "inspect",
      result.data,
      [],
      { estimatedTokens: result.estimatedTokens, returnedTokens: result.estimatedTokens }
    );
  } catch (error) {
    throw new CliError("internal", 1, (error as Error).message);
  }
}

const NAME_MATCH_REASONS = new Set([
  "exact-name",
  "exact-qualified-segment",
  "prefix-name",
  "substring-name",
]);

async function cmdSearch(
  store: IndexStore,
  root: string,
  args: Args
): Promise<CommandEnvelope<SearchData>> {
  const query = args.positional[0];
  if (!query) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace search <query> [--max N] [--kinds class,method,property] [--exact] [--from path] [--json] [--quiet]"
    );
  }

  const exact = hasFlag(args, "exact");
  const from = resolveFrom(root, args);
  const results = store
    .searchSymbolsDetailed(query, {
      kindFilter: parseKindFlags(args),
      exact,
      from,
    })
    .slice(0, parseMax(args));

  if (results.length === 0) {
    throw new CliError(
      exact ? "no_match" : "not_found",
      exact ? 4 : 3,
      `No symbols matching "${query}" found.`
    );
  }

  const matches = results.map(({ file, symbol, score, reasons }) => ({
    file: file.relativePath,
    lineStart: symbol.lineStart,
    lineEnd: symbol.lineEnd,
    kind: symbol.kind,
    name: symbol.name,
    signature: symbol.signature,
    exported: symbol.exported,
    score,
    reasons,
    tokens: symbol.tokens,
    nameMatch: reasons.some((reason) => NAME_MATCH_REASONS.has(reason)),
  }));

  return makeEnvelope(
    root,
    "search",
    {
      query,
      exact,
      from,
      nameMatched: matches.some((match) => match.nameMatch),
      results: matches,
    },
    results.slice(0, 3).map(({ file, symbol }) => ({
      label: `inspect ${symbol.name}`,
      command: `ace inspect ${file.relativePath} --symbol ${symbol.name}`,
    })),
    { resultCount: results.length }
  );
}

async function cmdLocate(
  store: IndexStore,
  root: string,
  args: Args
): Promise<CommandEnvelope<LocateData>> {
  const query = args.positional[0];
  if (!query) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace locate <path-fragment> [--max N] [--exact] [--from path] [--json] [--quiet]"
    );
  }

  const exact = hasFlag(args, "exact");
  const from = resolveFrom(root, args);
  const results = store
    .searchFilesDetailed(query, { exact, from })
    .slice(0, parseMax(args));

  if (results.length === 0) {
    throw new CliError(
      exact ? "no_match" : "not_found",
      exact ? 4 : 3,
      `No indexed files matching "${query}" found.`
    );
  }

  return makeEnvelope(
    root,
    "locate",
    {
      query,
      exact,
      from,
      results: results.map(({ file, score, reasons }) => ({
        file: file.relativePath,
        score,
        matchedOn: reasons,
        suggestedCommand: `ace inspect ${file.relativePath}`,
      })),
    },
    results.slice(0, 3).map(({ file }) => ({
      label: `inspect ${file.relativePath}`,
      command: `ace inspect ${file.relativePath}`,
    })),
    { resultCount: results.length }
  );
}

async function cmdRefs(
  store: IndexStore,
  root: string,
  args: Args
): Promise<CommandEnvelope<RefsData>> {
  const symbol = args.positional[0];
  if (!symbol) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace refs <symbol> [--exact] [--from path] [--json] [--quiet]"
    );
  }

  const exact = hasFlag(args, "exact");
  const from = resolveFrom(root, args);
  const results = store.findReferencesDetailed(symbol, { exact, from });
  const total =
    results.definitions.length +
    results.exports.length +
    results.imports.length +
    results.usages.length +
    results.members.length;

  if (total === 0) {
    throw new CliError(
      exact ? "no_match" : "not_found",
      exact ? 4 : 3,
      `No definitions or references found for "${symbol}".`
    );
  }

  return makeEnvelope(
    root,
    "refs",
    {
      symbol,
      exact,
      from,
      matchSemantics: {
        kind: "name-based-candidates",
        bindingResolution: false,
        caseSensitive: false,
        qualifiedNameMatching: "full-or-last-segment",
      },
      definitions: results.definitions.map(({ file, symbol: definition }) => ({
        file: file.relativePath,
        lineStart: definition.lineStart,
        lineEnd: definition.lineEnd,
        kind: definition.kind,
        name: definition.name,
        signature: definition.signature,
        exported: definition.exported,
      })),
      exports: results.exports.map((entry) => ({
        ...entry,
        file: entry.file.relativePath,
      })),
      imports: results.imports.map((entry) => ({
        ...entry,
        file: entry.file.relativePath,
      })),
      usages: results.usages.map((entry) => ({
        ...entry,
        file: entry.file.relativePath,
      })),
      members: results.members.map((entry) => ({
        ...entry,
        file: entry.file.relativePath,
      })),
    },
    results.definitions.slice(0, 3).map(({ file, symbol: definition }) => ({
      label: `inspect ${definition.name}`,
      command: `ace inspect ${file.relativePath} --symbol ${definition.name}`,
    })),
    { resultCount: total }
  );
}

async function cmdLs(
  store: IndexStore,
  root: string,
  args: Args
): Promise<CommandEnvelope<LsData>> {
  const dirPath = args.positional[0]
    ? resolveProjectPath(root, args.positional[0])
    : store.projectPath;
  const tree = hasFlag(args, "tree");
  const files = store.listDirectory(dirPath, { recursive: tree });

  if (files.length === 0) {
    throw new CliError("not_found", 3, `No indexed files in "${dirPath}".`);
  }

  return makeEnvelope(
    root,
    "ls",
    {
      dir: dirPath,
      tree,
      files,
    },
    [],
    { resultCount: files.length }
  );
}

async function cmdStats(
  store: IndexStore,
  root: string,
  init: StoreInit
): Promise<CommandEnvelope<StatsData>> {
  const summary = store.getStatsSummary();

  const savingsPct = summary.fullReadTokens > 0
    ? Math.round((1 - summary.signatureTokens / summary.fullReadTokens) * 100)
    : 0;

  const vectors = store.getEmbeddingStatus();
  const data: StatsData = {
    project: store.projectPath,
    indexedFiles: summary.indexedFiles,
    totalSymbols: summary.totalSymbols,
    fullReadTokens: summary.fullReadTokens,
    signatureTokens: summary.signatureTokens,
    savingsPct,
    languages: summary.languages,
    parsedFiles: summary.parsedFiles,
    rawFiles: summary.rawFiles,
    rawFileTokens: summary.rawFileTokens,
    vectors: {
      model: vectors.model,
      dtype: vectors.dtype,
      dim: vectors.dim,
      embedded: vectors.embedded,
      total: vectors.total,
    },
  };

  return makeEnvelope(
    root,
    "stats",
    data,
    [],
    {
      indexedFiles: summary.indexedFiles,
      indexedSymbols: summary.totalSymbols,
      cacheElapsedMs: init.elapsed,
    }
  );
}

async function cmdReindex(
  store: IndexStore,
  root: string
): Promise<CommandEnvelope<ReindexData>> {
  const start = Date.now();
  const { indexed } = await store.rebuildProject();
  const elapsedMs = Date.now() - start;
  return makeEnvelope(root, "reindex", { indexed, elapsedMs });
}

async function cmdQuery(
  store: IndexStore,
  root: string,
  args: Args,
  context: ExecutionContext
): Promise<CommandEnvelope<QueryData>> {
  const query = args.positional[0];
  if (!query) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--device name] [--explain] [--json] [--quiet]"
    );
  }

  const from = resolveFrom(root, args);
  const exact = hasFlag(args, "exact");
  const kindFilter = parseKindFlags(args);
  const symbolsOnly = hasFlag(args, "symbols-only");
  const filesOnly = hasFlag(args, "files-only");
  const explain = hasFlag(args, "explain");
  const quiet = hasFlag(args, "quiet");
  const noEmbed = hasFlag(args, "no-embed");
  const embedOnly = hasFlag(args, "embed-only");
  if (symbolsOnly && filesOnly) {
    throw new CliError(
      "usage",
      2,
      "Use either --symbols-only or --files-only, not both."
    );
  }
  if (noEmbed && embedOnly) {
    throw new CliError("usage", 2, "Use either --no-embed or --embed-only, not both.");
  }
  if (embedOnly && exact) {
    throw new CliError("usage", 2, "--exact is a lexical match; it cannot be combined with --embed-only.");
  }

  const maxWasExplicit = getLastFlagValue(args, "max") !== undefined;
  const max = parseMax(args, 5);

  // Exact identifier matching is lexical by definition; otherwise use the
  // stored vectors when (most of) the index has been embedded.
  let mode: QueryMode = "lexical";
  let dense: DenseCandidate[] = [];
  if (!noEmbed && !exact) {
    const status = store.getEmbeddingStatus();
    const hasVectors =
      status.model !== null && status.total > 0 && status.embedded / status.total >= 0.5;
    if (!hasVectors) {
      if (embedOnly) {
        throw new CliError(
          "embed_unavailable",
          5,
          status.model === null
            ? 'No embeddings in the index. Run "ace embed" first.'
            : `Only ${status.embedded}/${status.total} symbols are embedded. Run "ace embed" to finish.`
        );
      }
      if (!quiet) {
        context.stderr.write('ace: run "ace embed" to enable semantic results\n');
      }
    } else {
      try {
        const embedder = await context.embedderFactory(status.model as string, {
          allowDownload: false,
          env: context.env,
          device: resolveCliEmbedDevice(root, args, context.env),
          dtype: status.dtype ?? "q8",
        });
        const queryVec = await embedder.embedQuery(query);
        dense = store.denseCandidates(queryVec, Math.max(4 * max, 200));
        mode = embedOnly ? "dense" : "hybrid";
      } catch (error) {
        if (!isEmbedModelUnavailable(error)) throw error;
        if (embedOnly) throw embedUnavailableError(error, context.env);
        if (!quiet) {
          context.stderr.write(
            'ace: embedding model unavailable, using lexical search (run "ace embed")\n'
          );
        }
      }
    }
  }

  const candidateFiles = store.queryCandidates(query, max, dense.length > 0 ? dense : undefined);
  const results = runQuery(candidateFiles, {
    query,
    from,
    max,
    exact,
    kindFilter,
    symbolsOnly,
    filesOnly,
    applyScoreCutoff: !maxWasExplicit,
    mode,
    dense,
  });

  if (results.length === 0) {
    throw new CliError(
      exact ? "no_match" : "not_found",
      exact ? 4 : 3,
      `No query results for "${query}".`
    );
  }

  return makeEnvelope(
    root,
    "query",
    {
      query,
      from,
      explain,
      mode,
      results,
    },
    results.slice(0, 3).map((result) => ({
      label: "follow-up",
      command: result.suggestedCommand,
    })),
    { resultCount: results.length }
  );
}

async function cmdEmbed(
  store: IndexStore,
  root: string,
  args: Args,
  context: ExecutionContext
): Promise<CommandEnvelope<EmbedData>> {
  if (args.positional.length > 0) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace embed [--model name] [--device name] [--dtype name] [--batch-size N|auto] [--write-batch-size N] [--force] [--profile] [--json] [--quiet]"
    );
  }
  const quiet = hasFlag(args, "quiet");
  const force = hasFlag(args, "force");
  const profile = hasFlag(args, "profile");

  // --model > .ace.json embedModel > ACE_EMBED_MODEL > default. The fake
  // embedder ignores the name entirely, so skip registry validation for it.
  const requested = getLastFlagValue(args, "model") ?? loadEmbedStringConfigValue(root, "embedModel");
  const device = resolveCliEmbedDevice(root, args, context.env);
  const dtype = resolveCliEmbedDtype(root, args, context.env);
  const batchSize = resolveCliBatchSize(root, args, context.env);
  const writeBatchSize = resolveCliWriteBatchSize(root, args, context.env);
  let model: string;
  if (context.useFakeEmbedder) {
    model = "fake";
  } else {
    try {
      model = resolveEmbedModel(requested, context.env);
    } catch (error) {
      throw new CliError("usage", 2, (error as Error).message);
    }
  }

  const start = Date.now();
  let embedder;
  try {
    embedder = await context.embedderFactory(model, { allowDownload: true, env: context.env, device, dtype });
  } catch (error) {
    if (isEmbedModelUnavailable(error)) throw embedUnavailableError(error, context.env);
    throw error;
  }
  const modelLoadMs = Date.now() - start;

  let lastReport = 0;
  const interval = progressInterval(context.env, 2000);
  const result = await store.embedProject(embedder, {
    force,
    batchSize,
    writeBatchSize,
    onProgress: (done, total) => {
      // Called between batches, after each commit: stopping here keeps every finished batch.
      context.signal?.throwIfAborted();
      if (quiet) return;
      const now = Date.now();
      if (done < total && now - lastReport < interval) return;
      lastReport = now;
      context.progress!.write(`Embedding ${done}/${total}…\n`);
    },
  });

  return makeEnvelope(
    root,
    "embed",
    {
      model: embedder.model,
      device,
      dtype: embedder.dtype,
      dim: embedder.dim,
      embedded: result.embedded,
      reused: result.reused,
      total: result.total,
      batchSize: result.batchSize,
      writeBatchSize: result.writeBatchSize,
      batchTrials: result.batchTrials,
      profile,
      timings: {
        modelLoadMs,
        ...result.timings,
      },
      elapsedMs: Date.now() - start,
    },
    [],
    { indexedSymbols: store.totalSymbols }
  );
}

async function cmdBenchmark(
  store: IndexStore,
  root: string,
  args: Args,
  context: ExecutionContext
): Promise<CommandEnvelope<EmbedBenchmarkData>> {
  if (args.positional.length > 0) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace benchmark [--model name] [--device name]... [--dtype name]... [--batch-size N]... [--sample-size N] [--json] [--quiet]"
    );
  }

  const requestedModel =
    getLastFlagValue(args, "model") ?? loadEmbedStringConfigValue(root, "embedModel");
  let model: string;
  try {
    model = context.useFakeEmbedder ? "fake" : resolveEmbedModel(requestedModel, context.env);
  } catch (error) {
    throw new CliError("usage", 2, (error as Error).message);
  }

  const deviceValues = getFlagList(args, "device");
  const dtypeValues = getFlagList(args, "dtype");
  let devices: EmbedDevice[];
  let dtypes: EmbedDtype[];
  try {
    devices = deviceValues.length > 0
      ? deviceValues.map((value) => resolveEmbedDevice(value, context.env))
      : [resolveCliEmbedDevice(root, args, context.env)];
    dtypes = dtypeValues.length > 0
      ? dtypeValues.map((value) => resolveEmbedDtype(value, context.env))
      : [resolveCliEmbedDtype(root, args, context.env)];
  } catch (error) {
    if (error instanceof CliError) throw error;
    throw new CliError("usage", 2, (error as Error).message);
  }
  devices = [...new Set(devices)];
  dtypes = [...new Set(dtypes)];

  const batchValues = getFlagList(args, "batch-size");
  const batchSizes = [...new Set(
    (batchValues.length > 0 ? batchValues : ["1", "32", "64", "128", "256"])
      .map((value) => parsePositiveInteger(value, "Benchmark batch size"))
  )].sort((a, b) => a - b);
  const sampleSize = parsePositiveInteger(
    getLastFlagValue(args, "sample-size") ?? 1024,
    "Benchmark sample size"
  );
  const maxChars = context.useFakeEmbedder ? 800 : getEmbedModelConfig(model).maxChars;
  const sample = store.getEmbeddingSample(Math.max(sampleSize, Math.max(...batchSizes)), maxChars);
  if (sample.length === 0) {
    throw new CliError("not_found", 3, "No indexed symbols are available to benchmark.");
  }

  const results: EmbedBenchmarkData["results"] = [];
  for (const device of devices) {
    for (const dtype of dtypes) {
      if (device === "webgpu" && context.env.ACE_BENCHMARK_WORKER !== "1") {
        const workerArgs = [
          context.argv[1],
          "benchmark",
          "--root", root,
          "--model", model,
          "--device", device,
          "--dtype", dtype,
          "--batch-size", batchSizes.join(","),
          "--sample-size", String(sampleSize),
          "--json",
          "--quiet",
        ];
        let stdout = "";
        try {
          const child = await execFile(process.execPath, workerArgs, {
            cwd: context.cwd,
            env: { ...context.env, ACE_BENCHMARK_WORKER: "1", ACE_NO_DAEMON: "1" },
          });
          stdout = child.stdout;
        } catch (error) {
          // Windows ONNX Runtime WebGPU can crash during native shutdown after
          // it has emitted a complete result. Recover that valid payload.
          stdout = (error as { stdout?: string }).stdout ?? "";
        }
        try {
          const payload = JSON.parse(stdout) as CommandEnvelope<EmbedBenchmarkData>;
          if (!payload.ok || !payload.data) throw new Error(payload.error?.message ?? "worker failed");
          results.push(...payload.data.results);
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          for (const batchSize of batchSizes) {
            results.push({
              device,
              dtype,
              batchSize,
              modelLoadMs: 0,
              elapsedMs: 0,
              symbolsPerSecond: 0,
              error: `WebGPU benchmark worker failed: ${message}`,
            });
          }
        }
        continue;
      }

      let embedder;
      const loadStart = performance.now();
      try {
        embedder = await context.embedderFactory(model, { allowDownload: true, env: context.env, device, dtype });
        const modelLoadMs = performance.now() - loadStart;
        await embedder.embedDocs(sample.slice(0, Math.min(8, sample.length)));
        for (const batchSize of batchSizes) {
          const started = performance.now();
          let processed = 0;
          try {
            for (let offset = 0; offset < sample.length; offset += batchSize) {
              const batch = sample.slice(offset, offset + batchSize);
              await embedder.embedDocs(batch);
              processed += batch.length;
            }
            const elapsedMs = Math.max(0.01, performance.now() - started);
            results.push({
              device,
              dtype,
              batchSize,
              modelLoadMs,
              elapsedMs,
              symbolsPerSecond: (processed * 1000) / elapsedMs,
            });
          } catch (error) {
            results.push({
              device,
              dtype,
              batchSize,
              modelLoadMs,
              elapsedMs: performance.now() - started,
              symbolsPerSecond: 0,
              error: error instanceof Error ? error.message : String(error),
            });
          }
        }
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        const modelLoadMs = performance.now() - loadStart;
        for (const batchSize of batchSizes) {
          results.push({
            device,
            dtype,
            batchSize,
            modelLoadMs,
            elapsedMs: 0,
            symbolsPerSecond: 0,
            error: message,
          });
        }
      } finally {
        // The WebGPU worker may terminate during native shutdown; avoid
        // provoking the same failure earlier with explicit disposal.
        if (device !== "webgpu") await embedder?.dispose();
      }
    }
  }

  const successful = results.filter((result) => !result.error);
  const best = successful.length === 0
    ? undefined
    : successful.reduce((winner, result) =>
        result.symbolsPerSecond > winner.symbolsPerSecond ? result : winner
      );
  return makeEnvelope(root, "benchmark", {
    model,
    sampleSize: sample.length,
    results,
    recommended: best
      ? {
          device: best.device,
          dtype: best.dtype,
          batchSize: best.batchSize,
          symbolsPerSecond: best.symbolsPerSecond,
        }
      : undefined,
  });
}

function cmdHelp(): string {
  return `ace — Adaptive Context Engine

Efficient codebase retrieval for AI coding agents.
Uses tree-sitter AST parsing to serve code at multiple detail levels.

Commands:
  ace inspect <file> [--level L0|L1|L2|L3] [--symbols a,b | --symbol a --symbol b] [--kinds class,method,property]
      Read a file at the specified detail level (default: L1 signatures).

  ace locate <path-fragment> [--max N] [--exact] [--from path]
      Find indexed files by relative path, basename, or path segment.

  ace search <query> [--max N] [--kinds class,method,property] [--exact] [--from path]
      Search for symbols by name, docs, signature, and path.

  ace refs <symbol> [--exact] [--from path]
      Find name-based candidate definitions, exports, imports, in-body usages, and member
      accesses (obj.method()). Bindings are not resolved; --exact matches names
      case-insensitively, including a qualified name's last segment.

  ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--device name] [--explain]
      Find likely files and symbols from a natural-language query.
      Hybrid (lexical + embedding) ranking is used automatically once "ace embed" has run;
      --no-embed forces lexical-only, --embed-only uses dense vectors only, --exact is lexical.

  ace embed [--model name] [--device name] [--dtype q8|fp16|fp32] [--batch-size N|auto] [--write-batch-size N] [--force] [--profile] [--quiet]
      Compute embeddings for every indexed symbol (incremental; --force recomputes all).
      Model precedence: --model, then "embedModel" in .ace.json, then ACE_EMBED_MODEL.
      Device precedence: --device, then "embedDevice" in .ace.json, then ACE_EMBED_DEVICE.
      Dtype precedence: --dtype, then "embedDtype" in .ace.json, then ACE_EMBED_DTYPE.
      Batch "auto" benchmarks 1, 64, 128, and 256; --profile prints phase timings.

  ace benchmark [--device name]... [--dtype name]... [--batch-size N]... [--sample-size N]
      Benchmark embedding backends, precisions, and batch sizes without changing stored vectors.

  ace ls [dir] [--tree]
      List indexed files and their symbols in a directory (other files show token counts only).
      Use --tree for a recursive view of all subdirectories.

  ace stats
      Show codebase statistics and token savings.

  ace cache list [--json]
      List cached indexes, sizes, last use, and root existence.
  ace cache prune [--older-than <N>d]
      Remove indexes unused for 30 days (default) and missing roots.
  ace cache clear [--root <path> | --all]
      Remove the current root's cached index, or every cached index.

  ace reindex
      Force a full reindex and save cache.

Options:
  --json         Render a machine-readable envelope on stdout
  --quiet        Suppress indexing logs on stderr
  --root <path>  Project root directory (overrides ACE_ROOT and git auto-detection)

Flag syntax:
  Value flags (e.g. --max, --level, --root, --from, --kinds, --kind, --symbols, --symbol,
  --model, --device, --dtype, --batch-size, --write-batch-size, --sample-size, --older-than)
  require a value: either "--flag value" or "--flag=value".
  Boolean flags (e.g. --json, --quiet, --exact, --tree, --explain, --symbols-only,
  --files-only, --no-embed, --embed-only, --force, --profile, --all) never consume the next argument as a
  value; use "--flag=false" to disable one that defaults on. Unknown flags are an error.

Environment:
  ACE_INDEX_DIR    Override the index cache base directory
  ACE_ROOT         Project root directory (used when --root is not set)
  ACE_EMBED_MODEL  Default embedding model for "ace embed"
  ACE_EMBED_DEVICE Default inference device (auto, cpu, gpu, webgpu, cuda, dml, coreml)
  ACE_EMBED_DTYPE  Default model precision (q8, fp16, fp32)
  ACE_EMBED_BATCH_SIZE        Inference batch size or "auto" (default 1)
  ACE_EMBED_WRITE_BATCH_SIZE  SQLite write batch size (default 4096)
  ACE_MODEL_CACHE  Where downloaded models are stored (default ~/.cache/ace/models)

Exit codes: 0 ok, 1 internal, 2 usage, 3 not found, 4 no exact match, 5 embeddings unavailable.

Indexes live in $XDG_CACHE_HOME/ace/indexes/<root-hash>/index.db (default
~/.cache/ace/indexes) on macOS/Linux, or %LOCALAPPDATA%\\ace\\indexes on Windows.
ACE_INDEX_DIR overrides the base directory. Otherwise "indexDir": "." in
.ace.json keeps .ace-index.db at the root. Existing root indexes migrate automatically.
Relative paths are resolved from the project root. Only changed files are re-parsed.`;
}

async function runCommand(
  store: IndexStore,
  init: StoreInit,
  root: string,
  args: Args,
  context: ExecutionContext
): Promise<CommandEnvelope<unknown>> {
  switch (args.command) {
    case "inspect":
    case "i":
      return cmdInspect(store, root, args);
    case "locate":
    case "f":
      return cmdLocate(store, root, args);
    case "search":
    case "s":
      return cmdSearch(store, root, args);
    case "refs":
    case "r":
      return cmdRefs(store, root, args);
    case "query":
    case "q":
      return cmdQuery(store, root, args, context);
    case "ls":
    case "l":
      return cmdLs(store, root, args);
    case "stats":
      return cmdStats(store, root, init);
    case "reindex":
      return cmdReindex(store, root);
    case "embed":
      return cmdEmbed(store, root, args, context);
    case "benchmark":
      return cmdBenchmark(store, root, args, context);
    default:
      throw new CliError("usage", 2, `Unknown command: ${args.command}\n\n${cmdHelp()}`);
  }
}

export interface RequestRoot {
  root: string;
  indexPath: string;
}

function normalizeRequestEnv(env: NodeJS.ProcessEnv, cwd: string): NodeJS.ProcessEnv {
  const normalized = { ...env };
  // ACE_INDEX_DIR treats an explicitly empty value as the current directory.
  if (normalized.ACE_INDEX_DIR !== undefined) {
    normalized.ACE_INDEX_DIR = resolve(cwd, normalized.ACE_INDEX_DIR);
  }
  for (const key of [
    "ACE_MODEL_CACHE",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "HOME",
    "LOCALAPPDATA",
  ] as const) {
    if (normalized[key]) normalized[key] = resolve(cwd, normalized[key]);
  }
  return normalized;
}

export async function resolveRequestRoot(request: Pick<RunAceOptions, "argv" | "cwd" | "env">): Promise<RequestRoot> {
  const args = parseArgs(request.argv);
  const root = canonicalRoot(await findProjectRoot(args, request.cwd, request.env));
  const env = normalizeRequestEnv(request.env, request.cwd);
  const location = resolveIndexLocation(root, { env, home: env.HOME, cwd: request.cwd });
  return { root, indexPath: location.indexPath };
}

function withFallbackDiagnostic<T>(
  envelope: CommandEnvelope<T>,
  jsonMode: boolean,
  fallbackReason: string | undefined
): CommandEnvelope<T> {
  if (jsonMode && fallbackReason) envelope.diagnostics = { daemonFallback: fallbackReason };
  return envelope;
}

export async function runAce(options: RunAceOptions): Promise<number> {
  const env = normalizeRequestEnv(options.env, options.cwd);
  const useFakeEmbedder = env.ACE_EMBEDDER === "fake";
  const context: ExecutionContext = {
    ...options,
    progress: options.progress ?? options.stderr,
    env,
    useFakeEmbedder,
    embedderFactory: options.runtime?.embedderFactory ??
      (useFakeEmbedder
        ? async (_model, embedOptions) => ({ ...createFakeEmbedder(16), dtype: embedOptions.dtype ?? "q8" })
        : createTransformersEmbedder),
  };
  let store: IndexStore | null = null;
  let storeOwned = false;
  let releaseStore: (() => void) | undefined;
  let resolvedRoot: string | null = null;
  let args: Args | undefined;

  try {
    args = parseArgs(options.argv);
    const jsonMode = hasFlag(args, "json");
    const quiet = hasFlag(args, "quiet");

    if (args.command === "help" || args.command === "--help" || args.command === "-h") {
      options.stdout.write(`${cmdHelp()}\n`);
      return 0;
    }

    if (args.command === "cache") {
      const action = args.positional[0];
      if (!["list", "prune", "clear"].includes(action ?? "") || args.positional.length !== 1) {
        throw new CliError("usage", 2, "Usage: ace cache list | prune [--older-than <N>d] | clear [--root <path> | --all]");
      }
      if (hasFlag(args, "all") && (action !== "clear" || getLastFlagValue(args, "root"))) {
        throw new CliError("usage", 2, "--all is only valid for cache clear, without --root");
      }
      const age = getLastFlagValue(args, "older-than");
      if (age !== undefined && (action !== "prune" || !/^\d+d$/.test(age) || !Number.isSafeInteger(Number(age.slice(0, -1))))) {
        throw new CliError("usage", 2, "--older-than requires a non-negative integer followed by d, for cache prune");
      }
      const root = canonicalRoot(action === "clear" && !hasFlag(args, "all")
        ? await findProjectRoot(args, options.cwd, env) : options.cwd);
      resolvedRoot = root;
      const locationOptions = { env, home: env.HOME, cwd: options.cwd, platform: options.runtime?.platform };
      const entries = listCachedIndexes(locationOptions);
      let selected = entries;
      if (action === "prune") {
        const cutoff = Date.now() - Number((age ?? "30d").slice(0, -1)) * 86400_000;
        selected = entries.filter(entry => !entry.rootExists || Date.parse(entry.lastUsedAt) < cutoff);
      } else if (action === "clear" && !hasFlag(args, "all")) {
        const location = resolveIndexLocation(root, locationOptions);
        selected = entries.filter(entry => !location.repoLocal && entry.indexPath === location.indexPath);
      }
      const removed = action === "clear" && hasFlag(args, "all")
        ? clearAllCachedIndexes(locationOptions) : action === "list" ? [] : selected.map(entry => entry.indexPath);
      if (action !== "list" && !hasFlag(args, "all")) removeCachedIndexes(selected);
      const envelope = makeEnvelope(root, "cache", { action, indexes: action === "list" ? entries : [], removed });
      withFallbackDiagnostic(envelope, jsonMode, options.fallbackReason);
      options.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
      return 0;
    }
    const root = await findProjectRoot(args, options.cwd, env);
    resolvedRoot = root;
    const command = commandAliases[args.command] ?? args.command;
    if (
      !options.runtime &&
      env.ACE_WEBGPU_WORKER !== "1" &&
      (command === "embed" || command === "query") &&
      resolveCliEmbedDevice(root, args, env) === "webgpu"
    ) {
      return await runWebGpuWorker(options);
    }
    const storeInit = await getStore(root, quiet, command !== "inspect", context);
    store = storeInit.store;
    storeOwned = storeInit.owned;
    releaseStore = storeInit.release;
    const effectiveRoot = store.projectPath;
    resolvedRoot = effectiveRoot;
    const { init } = storeInit;
    const envelope = await runCommand(store, init, effectiveRoot, args, context);
    withFallbackDiagnostic(envelope, jsonMode, options.fallbackReason);
    options.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
    if (env.ACE_WEBGPU_WORKER === "1" && process.send) {
      process.send({ aceSuccess: true }, () => process.disconnect?.());
    }
    return 0;
  } catch (error) {
    const jsonMode = args ? hasFlag(args, "json") : options.argv.includes("--json");
    const fallbackRoot = resolvedRoot ?? resolve(options.cwd);
    const command = args ? commandAliases[args.command] ?? args.command : "help";

    if (error instanceof AceArgumentError) error = new CliError("usage", 2, error.message);
    if (error instanceof IndexLocationUsageError) error = new CliError("usage", 2, error.message);
    if (error instanceof CliError) {
      const envelope = makeErrorEnvelope(fallbackRoot, command, error);
      withFallbackDiagnostic(envelope, jsonMode, options.fallbackReason);
      options.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
      return error.exitCode;
    }

    const message = (error as Error).message;
    if (jsonMode) {
      const envelope = makeErrorEnvelope(
        fallbackRoot,
        command,
        new CliError("internal", 1, message)
      );
      withFallbackDiagnostic(envelope, true, options.fallbackReason);
      options.stdout.write(`${renderJson(envelope)}\n`);
    } else {
      options.stderr.write(`[ace] error: ${message}\n`);
    }
    return 1;
  } finally {
    releaseStore?.();
    if (storeOwned) store?.close();
  }
}
