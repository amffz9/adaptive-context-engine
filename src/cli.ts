#!/usr/bin/env node

import { execFile as execFileCb } from "child_process";
import { stat } from "fs/promises";
import { relative, resolve } from "path";
import { promisify } from "util";
import {
  type AceCommand,
  type CommandEnvelope,
  type ErrorCode,
  type InspectData,
  type LocateData,
  type LsData,
  type QueryData,
  type RefsData,
  type ReindexData,
  type SearchData,
  type StatsData,
  type Suggestion,
} from "./contracts.js";
import { IndexStore } from "./index-store.js";
import { runQuery } from "./query.js";
import { renderJson, renderText } from "./render.js";
import { Retrieval, BudgetTracker } from "./retrieval.js";
import type { RetrievalLevel, SymbolKind } from "./types.js";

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

const commandAliases: Record<string, AceCommand> = {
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

function parseArgs(argv: string[]): Args {
  const args = argv.slice(2);
  const command = args[0] || "help";
  const positional: string[] = [];
  const flags: Record<string, string | string[]> = {};

  for (let i = 1; i < args.length; i++) {
    const arg = args[i];
    if (arg.startsWith("--")) {
      const key = arg.slice(2);
      const next = args[i + 1];
      const value = next && !next.startsWith("--") ? next : "true";
      if (next && !next.startsWith("--")) {
        i++;
      }

      const current = flags[key];
      if (current === undefined) {
        flags[key] = value;
      } else if (Array.isArray(current)) {
        current.push(value);
      } else {
        flags[key] = [current, value];
      }
    } else {
      positional.push(arg);
    }
  }

  return { command, positional, flags };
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

  return values.length > 0 ? (values as SymbolKind[]) : undefined;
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
  command: AceCommand,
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

async function getStore(root: string, quiet: boolean): Promise<{ store: IndexStore; init: StoreInit }> {
  const store = new IndexStore(root);
  const init = await store.init();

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

  const level = (getLastFlagValue(args, "level") || "L1") as RetrievalLevel;
  const symbols = [
    ...getFlagValues(args, "symbols").flatMap((value) =>
      value.split(",").map((symbol) => symbol.trim())
    ),
    ...getFlagValues(args, "symbol").map((symbol) => symbol.trim()),
  ].filter(Boolean);
  const kinds = parseKindFlags(args);
  const retrieval = new Retrieval(store, new BudgetTracker());

  try {
    const result = await retrieval.inspectData(
      resolveProjectPath(root, filePath),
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
    throw new CliError("unsupported", 3, (error as Error).message);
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
    results.usages.length;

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
  const files = store.getAllFiles();
  let totalTokens = 0;
  let totalSigTokens = 0;
  const langCount = new Map<string, number>();

  for (const file of files) {
    totalTokens += file.totalTokens;
    for (const symbol of file.symbols) {
      totalSigTokens += symbol.signatureTokens;
    }
    const ext = file.relativePath.split(".").pop() || "?";
    langCount.set(ext, (langCount.get(ext) || 0) + 1);
  }

  const savingsPct = totalTokens > 0
    ? Math.round((1 - totalSigTokens / totalTokens) * 100)
    : 0;

  return makeEnvelope(
    root,
    "stats",
    {
      project: store.projectPath,
      indexedFiles: files.length,
      totalSymbols: store.totalSymbols,
      fullReadTokens: totalTokens,
      signatureTokens: totalSigTokens,
      savingsPct,
      languages: [...langCount.entries()]
        .sort((a, b) => b[1] - a[1])
        .map(([extension, count]) => ({ extension, files: count })),
    },
    [],
    {
      indexedFiles: files.length,
      indexedSymbols: store.totalSymbols,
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
      "Usage: ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--explain] [--json] [--quiet]"
    );
  }

  const from = resolveFrom(root, args);
  const exact = hasFlag(args, "exact");
  const kindFilter = parseKindFlags(args);
  const symbolsOnly = hasFlag(args, "symbols-only");
  const filesOnly = hasFlag(args, "files-only");
  const explain = hasFlag(args, "explain");
  if (symbolsOnly && filesOnly) {
    throw new CliError(
      "usage",
      2,
      "Use either --symbols-only or --files-only, not both."
    );
  }

  const maxWasExplicit = getLastFlagValue(args, "max") !== undefined;
  const max = parseMax(args, 5);
  const candidateFiles = store.queryCandidates(query, max);
  const results = runQuery(candidateFiles, {
    query,
    from,
    max,
    exact,
    kindFilter,
    symbolsOnly,
    filesOnly,
    applyScoreCutoff: !maxWasExplicit,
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
      results,
    },
    results.slice(0, 3).map((result) => ({
      label: "follow-up",
      command: result.suggestedCommand,
    })),
    { resultCount: results.length }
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
      Find definitions, exports, imports, and in-body usages.

  ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--explain]
      Find likely files and symbols from a natural-language query.

  ace ls [dir] [--tree]
      List indexed files and their symbols in a directory.
      Use --tree for a recursive view of all subdirectories.

  ace stats
      Show codebase statistics and token savings.

  ace reindex
      Force a full reindex and save cache.

Options:
  --json         Render a machine-readable envelope on stdout
  --quiet        Suppress indexing logs on stderr
  --root <path>  Project root directory (overrides ACE_ROOT and git auto-detection)

Environment:
  ACE_ROOT    Project root directory (used when --root is not set)

The index is cached to .ace-index.db at the resolved project root.
Relative paths are resolved from that root. Only changed files are re-parsed.
Add .ace-index.db to .gitignore.`;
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
    default:
      throw new CliError("usage", 2, `Unknown command: ${args.command}\n\n${cmdHelp()}`);
  }
}

async function main() {
  const args = parseArgs(process.argv);
  const jsonMode = hasFlag(args, "json");
  const quiet = hasFlag(args, "quiet");
  let store: IndexStore | null = null;

  if (args.command === "help" || args.command === "--help" || args.command === "-h") {
    process.stdout.write(`${cmdHelp()}\n`);
    return;
  }

  const fallbackRoot = resolve(process.cwd());

  try {
    const root = await findProjectRoot(args);
    const storeInit = await getStore(root, quiet);
    store = storeInit.store;
    const { init } = storeInit;
    const envelope = await runCommand(store, init, root, args);
    process.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
  } catch (error) {
    if (error instanceof CliError) {
      const command = commandAliases[args.command] ?? "inspect";
      const envelope = makeErrorEnvelope(fallbackRoot, command, error);
      process.stdout.write(`${jsonMode ? renderJson(envelope) : renderText(envelope)}\n`);
      process.exit(error.exitCode);
      return;
    }

    const message = (error as Error).message;
    if (jsonMode) {
      const envelope = makeErrorEnvelope(
        fallbackRoot,
        "inspect",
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
