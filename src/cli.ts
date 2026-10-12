#!/usr/bin/env node

import { execFile as execFileCb } from "child_process";
import { readFileSync } from "fs";
import { stat } from "fs/promises";
import { relative, resolve } from "path";
import { promisify } from "util";
import {
  type AceCommand,
  type CommandEnvelope,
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
  resolveEmbedModel,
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

const execFile = promisify(execFileCb);

interface Args {
  command: string;
  positional: string[];
  flags: Record<string, string | string[]>;
}

interface StoreInit {
  indexed: number;
  cached: number;
  elapsed: number;
}

// Embedder used by `ace embed` and hybrid `ace query`. Test-only override:
// ACE_EMBEDDER=fake swaps in a deterministic, model-free embedder (16 dims,
// model name "fake") so the CLI can be exercised without downloading a model.
let embedderFactory: EmbedderFactory = createTransformersEmbedder;
if (process.env.ACE_EMBEDDER === "fake") {
  embedderFactory = async () => createFakeEmbedder(16);
}
const useFakeEmbedder = process.env.ACE_EMBEDDER === "fake";

const commandAliases: Record<string, AceCommand> = {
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

const BOOLEAN_FLAGS = new Set([
  "json",
  "quiet",
  "exact",
  "tree",
  "explain",
  "symbols-only",
  "files-only",
  "no-embed",
  "embed-only",
  "force",
  "all",
]);

const VALUE_FLAGS = new Set([
  "max",
  "level",
  "root",
  "from",
  "kinds",
  "kind",
  "symbols",
  "symbol",
  "model",
  "older-than",
]);

function parseArgs(argv: string[]): Args {
  const args = argv.slice(2);
  // The command is the first positional argument; flags (including global
  // ones like --root/--json/--quiet) may appear before or after it.
  let command: string | undefined;
  const positional: string[] = [];
  const flags: Record<string, string | string[]> = {};

  const addFlag = (key: string, value: string) => {
    const current = flags[key];
    if (current === undefined) {
      flags[key] = value;
    } else if (Array.isArray(current)) {
      current.push(value);
    } else {
      flags[key] = [current, value];
    }
  };

  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (!arg.startsWith("--")) {
      if (command === undefined) {
        command = arg;
      } else {
        positional.push(arg);
      }
      continue;
    }

    const body = arg.slice(2);
    const eqIndex = body.indexOf("=");
    const key = eqIndex >= 0 ? body.slice(0, eqIndex) : body;
    const inlineValue = eqIndex >= 0 ? body.slice(eqIndex + 1) : undefined;

    if (key === "help" && command === undefined) {
      command = "help";
      continue;
    }

    if (BOOLEAN_FLAGS.has(key)) {
      addFlag(key, inlineValue !== undefined ? inlineValue : "true");
      continue;
    }

    if (VALUE_FLAGS.has(key)) {
      if (inlineValue !== undefined) {
        addFlag(key, inlineValue);
        continue;
      }

      const next = args[i + 1];
      if (next === undefined || next.startsWith("--")) {
        throw new CliError("usage", 2, `Missing value for --${key}`);
      }

      addFlag(key, next);
      i++;
      continue;
    }

    throw new CliError("usage", 2, `Unknown flag: --${key}`);
  }

  return { command: command ?? "help", positional, flags };
}

function getFlagValues(args: Args, key: string): string[] {
  const value = args.flags[key];
  if (value === undefined) return [];
  return Array.isArray(value) ? value : [value];
}

function getLastFlagValue(args: Args, key: string): string | undefined {
  const values = getFlagValues(args, key);
  return values.at(-1);
}

function hasFlag(args: Args, key: string): boolean {
  const value = getLastFlagValue(args, key);
  return value !== undefined && value !== "false";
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

async function ensureDirectory(path: string, source: string): Promise<string> {
  const root = resolve(path);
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

async function detectGitRoot(cwd: string): Promise<string | null> {
  try {
    const { stdout } = await execFile("git", ["rev-parse", "--show-toplevel"], { cwd });
    const root = stdout.trim();
    return root ? resolve(root) : null;
  } catch {
    return null;
  }
}

async function findProjectRoot(args: Args): Promise<string> {
  const rootFlag = getLastFlagValue(args, "root");
  if (rootFlag) {
    return ensureDirectory(rootFlag, "--root");
  }

  if (process.env.ACE_ROOT) {
    return ensureDirectory(process.env.ACE_ROOT, "ACE_ROOT");
  }

  const gitRoot = await detectGitRoot(process.cwd());
  return gitRoot ?? resolve(process.cwd());
}

function resolveProjectPath(root: string, inputPath: string): string {
  return resolve(root, inputPath);
}

function resolveFrom(root: string, args: Args): string | undefined {
  const from = getLastFlagValue(args, "from");
  if (!from) return undefined;
  return relative(root, resolveProjectPath(root, from));
}

// Reads the optional `embedModel` string from `<root>/.ace.json`. Sibling of
// macros.ts `loadMacroConfig`; a missing or unparsable file yields undefined
// (the macro loader reports invalid JSON on its own path).
function loadEmbedModelConfig(projectRoot: string): string | undefined {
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
  const value = (parsed as { embedModel?: unknown })?.embedModel;
  if (value === undefined || value === null) return undefined;
  if (typeof value !== "string" || value.trim() === "") {
    throw new CliError("usage", 2, ".ace.json: embedModel must be a non-empty string");
  }
  return value.trim();
}

function isEmbedModelUnavailable(error: unknown): error is Error {
  return error instanceof Error && error.message.startsWith(EMBED_MODEL_UNAVAILABLE);
}

function embedUnavailableError(error: Error): CliError {
  return new CliError(
    "embed_unavailable",
    5,
    `${error.message}\nHint: the model is downloaded from huggingface.co on first use and cached in ` +
      `${defaultModelCacheDir()} (override with ACE_MODEL_CACHE). Check network access, or copy a ` +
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
  initialize = true
): Promise<{ store: IndexStore; init: StoreInit }> {
  const store = new IndexStore(root, { quiet });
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
    process.stderr.write(
      `[ace] indexed ${init.indexed} files (${init.cached} cached) in ${init.elapsed}ms\n`
    );
  }

  return { store, init };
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

  return makeEnvelope(
    root,
    "search",
    {
      query,
      exact,
      from,
      results: results.map(({ file, symbol, score, reasons }) => ({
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
      })),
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
    vectors: {
      model: vectors.model,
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
  args: Args
): Promise<CommandEnvelope<QueryData>> {
  const query = args.positional[0];
  if (!query) {
    throw new CliError(
      "usage",
      2,
      "Usage: ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--explain] [--json] [--quiet]"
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
        process.stderr.write('ace: run "ace embed" to enable semantic results\n');
      }
    } else {
      try {
        const embedder = await embedderFactory(status.model as string, { allowDownload: false });
        const queryVec = await embedder.embedQuery(query);
        dense = store.denseCandidates(queryVec, Math.max(4 * max, 200));
        mode = embedOnly ? "dense" : "hybrid";
      } catch (error) {
        if (!isEmbedModelUnavailable(error)) throw error;
        if (embedOnly) throw embedUnavailableError(error);
        if (!quiet) {
          process.stderr.write(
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
  args: Args
): Promise<CommandEnvelope<EmbedData>> {
  if (args.positional.length > 0) {
    throw new CliError("usage", 2, "Usage: ace embed [--model name] [--force] [--json] [--quiet]");
  }
  const quiet = hasFlag(args, "quiet");
  const force = hasFlag(args, "force");

  // --model > .ace.json embedModel > ACE_EMBED_MODEL > default. The fake
  // embedder ignores the name entirely, so skip registry validation for it.
  const requested = getLastFlagValue(args, "model") ?? loadEmbedModelConfig(root);
  let model: string;
  if (useFakeEmbedder) {
    model = "fake";
  } else {
    try {
      model = resolveEmbedModel(requested);
    } catch (error) {
      throw new CliError("usage", 2, (error as Error).message);
    }
  }

  const start = Date.now();
  let embedder;
  try {
    embedder = await embedderFactory(model, { allowDownload: true });
  } catch (error) {
    if (isEmbedModelUnavailable(error)) throw embedUnavailableError(error);
    throw error;
  }

  let lastReport = 0;
  const result = await store.embedProject(embedder, {
    force,
    onProgress: (done, total) => {
      if (quiet) return;
      const now = Date.now();
      if (done < total && now - lastReport < 2000) return;
      lastReport = now;
      process.stderr.write(`Embedding ${done}/${total}…\n`);
    },
  });

  return makeEnvelope(
    root,
    "embed",
    {
      model: embedder.model,
      dim: embedder.dim,
      embedded: result.embedded,
      reused: result.reused,
      total: result.total,
      elapsedMs: Date.now() - start,
    },
    [],
    { indexedSymbols: store.totalSymbols }
  );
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

  ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--explain]
      Find likely files and symbols from a natural-language query.
      Hybrid (lexical + embedding) ranking is used automatically once "ace embed" has run;
      --no-embed forces lexical-only, --embed-only uses dense vectors only, --exact is lexical.

  ace embed [--model name] [--force] [--quiet]
      Compute embeddings for every indexed symbol (incremental; --force recomputes all).
      Model precedence: --model, then "embedModel" in .ace.json, then ACE_EMBED_MODEL.

  ace ls [dir] [--tree]
      List indexed files and their symbols in a directory.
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
  --model, --older-than) require a value: either "--flag value" or "--flag=value".
  Boolean flags (e.g. --json, --quiet, --exact, --tree, --explain, --symbols-only,
  --files-only, --no-embed, --embed-only, --force, --all) never consume the next argument as a
  value; use "--flag=false" to disable one that defaults on. Unknown flags are an error.

Environment:
  ACE_INDEX_DIR    Override the index cache base directory
  ACE_ROOT         Project root directory (used when --root is not set)
  ACE_EMBED_MODEL  Default embedding model for "ace embed"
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
  args: Args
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
      return cmdQuery(store, root, args);
    case "ls":
    case "l":
      return cmdLs(store, root, args);
    case "stats":
      return cmdStats(store, root, init);
    case "reindex":
      return cmdReindex(store, root);
    case "embed":
      return cmdEmbed(store, root, args);
    default:
      throw new CliError("usage", 2, `Unknown command: ${args.command}\n\n${cmdHelp()}`);
  }
}

async function main() {
  let store: IndexStore | null = null;
  let resolvedRoot: string | null = null;
  let args: Args | undefined;

  try {
    args = parseArgs(process.argv);
    const jsonMode = hasFlag(args, "json");
    const quiet = hasFlag(args, "quiet");

    if (args.command === "help" || args.command === "--help" || args.command === "-h") {
      process.stdout.write(`${cmdHelp()}\n`);
      return;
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
      const root = canonicalRoot(action === "clear" && !hasFlag(args, "all") ? await findProjectRoot(args) : process.cwd());
      resolvedRoot = root;
      const entries = listCachedIndexes();
      let selected = entries;
      if (action === "prune") {
        const cutoff = Date.now() - Number((age ?? "30d").slice(0, -1)) * 86400_000;
        selected = entries.filter(entry => !entry.rootExists || Date.parse(entry.lastUsedAt) < cutoff);
      } else if (action === "clear" && !hasFlag(args, "all")) {
        const location = resolveIndexLocation(root);
        selected = entries.filter(entry => !location.repoLocal && entry.indexPath === location.indexPath);
      }
      const removed = action === "clear" && hasFlag(args, "all")
        ? clearAllCachedIndexes() : action === "list" ? [] : selected.map(entry => entry.indexPath);
      if (action !== "list" && !hasFlag(args, "all")) removeCachedIndexes(selected);
      const envelope = makeEnvelope(root, "cache", { action, indexes: action === "list" ? entries : [], removed });
      process.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
      return;
    }
    const root = await findProjectRoot(args);
    resolvedRoot = root;
    const command = commandAliases[args.command] ?? args.command;
    const storeInit = await getStore(root, quiet, command !== "inspect");
    store = storeInit.store;
    const effectiveRoot = store.projectPath;
    resolvedRoot = effectiveRoot;
    const { init } = storeInit;
    const envelope = await runCommand(store, init, effectiveRoot, args);
    process.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
  } catch (error) {
    const jsonMode = args ? hasFlag(args, "json") : process.argv.includes("--json");
    const fallbackRoot = resolvedRoot ?? resolve(process.cwd());
    const command = args ? commandAliases[args.command] ?? args.command : "help";

    if (error instanceof IndexLocationUsageError) error = new CliError("usage", 2, error.message);
    if (error instanceof CliError) {
      const envelope = makeErrorEnvelope(fallbackRoot, command, error);
      process.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
      process.exit(error.exitCode);
      return;
    }

    const message = (error as Error).message;
    if (jsonMode) {
      const envelope = makeErrorEnvelope(
        fallbackRoot,
        command,
        new CliError("internal", 1, message)
      );
      process.stdout.write(`${renderJson(envelope)}\n`);
    } else {
      process.stderr.write(`[ace] error: ${message}\n`);
    }
    process.exit(1);
  } finally {
    store?.close();
  }
}

main();
