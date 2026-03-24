#!/usr/bin/env node

/**
 * Adaptive Context Engine — CLI
 *
 * A codebase retrieval tool that gives AI coding agents efficient,
 * multi-level access to code symbols. Uses tree-sitter AST parsing
 * to provide signatures, targeted symbol reads, and reference tracing
 * instead of forcing full file reads.
 *
 * Usage:
 *   ace inspect <file> [--level L0|L1|L2|L3] [--symbols name1,name2]
 *   ace search <query> [--max N]
 *   ace refs <symbol>
 *   ace ls [dir]
 *   ace stats
 *   ace reindex
 *
 * The index is cached to .ace-index.json in your project root.
 * On subsequent runs, only changed files are re-parsed.
 */

import { execFile as execFileCb } from "child_process";
import { stat } from "fs/promises";
import { resolve } from "path";
import { promisify } from "util";
import { IndexStore } from "./index-store.js";
import { Retrieval, BudgetTracker } from "./retrieval.js";

const execFile = promisify(execFileCb);

// ── Arg parsing (zero dependencies) ────────────────────────────────

interface Args {
  command: string;
  positional: string[];
  flags: Record<string, string>;
}

function parseArgs(argv: string[]): Args {
  const args = argv.slice(2); // skip node + script
  const command = args[0] || "help";
  const positional: string[] = [];
  const flags: Record<string, string> = {};

  for (let i = 1; i < args.length; i++) {
    const arg = args[i];
    if (arg.startsWith("--")) {
      const key = arg.slice(2);
      const next = args[i + 1];
      if (next && !next.startsWith("--")) {
        flags[key] = next;
        i++;
      } else {
        flags[key] = "true";
      }
    } else {
      positional.push(arg);
    }
  }

  return { command, positional, flags };
}

// ── Project root detection ─────────────────────────────────────────

async function ensureDirectory(path: string, source: string): Promise<string> {
  const root = resolve(path);
  let info;
  try {
    info = await stat(root);
  } catch {
    throw new Error(`${source} does not exist: ${root}`);
  }

  if (!info.isDirectory()) {
    throw new Error(`${source} is not a directory: ${root}`);
  }

  return root;
}

async function detectGitRoot(cwd: string): Promise<string | null> {
  try {
    const { stdout } = await execFile("git", ["rev-parse", "--show-toplevel"], {
      cwd,
    });
    const root = stdout.trim();
    return root ? resolve(root) : null;
  } catch {
    return null;
  }
}

async function findProjectRoot(args: Args): Promise<string> {
  if (args.flags.root) {
    return ensureDirectory(args.flags.root, "--root");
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

// ── Init index (with disk cache) ───────────────────────────────────

async function getStore(root: string): Promise<IndexStore> {
  const store = new IndexStore(root);
  const { indexed, cached, elapsed } = await store.initWithCache();

  // Print indexing info to stderr (stdout is for the agent)
  if (indexed > 0) {
    process.stderr.write(
      `[ace] indexed ${indexed} files (${cached} cached) in ${elapsed}ms\n`
    );
  }

  return store;
}

// ── Commands ───────────────────────────────────────────────────────

async function cmdInspect(store: IndexStore, root: string, args: Args): Promise<string> {
  const filePath = args.positional[0];
  if (!filePath) {
    return "Usage: ace inspect <file> [--level L0|L1|L2|L3] [--symbols name1,name2] [--root path]";
  }

  const level = (args.flags.level || "L1") as "L0" | "L1" | "L2" | "L3";
  const symbols = args.flags.symbols?.split(",").map((s) => s.trim());

  const budget = new BudgetTracker();
  const retrieval = new Retrieval(store, budget);

  return retrieval.inspect(resolveProjectPath(root, filePath), level, symbols);
}

async function cmdSearch(store: IndexStore, args: Args): Promise<string> {
  const query = args.positional[0];
  if (!query) {
    return "Usage: ace search <query> [--max N]";
  }

  const max = parseInt(args.flags.max || "20", 10);
  const results = store.searchSymbols(query).slice(0, max);

  if (results.length === 0) {
    return `No symbols matching "${query}" found.`;
  }

  const lines: string[] = [];
  for (const { file, symbol } of results) {
    lines.push(
      `${file.relativePath}:${symbol.lineStart}  ${symbol.exported ? "export " : ""}${symbol.kind} ${symbol.name}`
    );
    lines.push(`  ${symbol.signature}`);
    lines.push(`  Lines ${symbol.lineStart}–${symbol.lineEnd}, ~${symbol.tokens} tokens`);
    lines.push("");
  }

  return lines.join("\n").trimEnd();
}

async function cmdRefs(store: IndexStore, args: Args): Promise<string> {
  const symbol = args.positional[0];
  if (!symbol) {
    return "Usage: ace refs <symbol>";
  }

  // Find definitions
  const defs = store.findSymbol(symbol);
  const refs = store.findReferences(symbol);

  const lines: string[] = [];

  if (defs.length > 0) {
    lines.push("Defined in:");
    for (const { file, symbol: sym } of defs) {
      lines.push(`  ${file.relativePath}:${sym.lineStart}  ${sym.kind} ${sym.name}`);
      lines.push(`  ${sym.signature}`);
      lines.push("");
    }
  }

  if (refs.length > 0) {
    lines.push("Referenced by:");
    for (const { file, importInfo, symbol: refSym } of refs) {
      if (importInfo) {
        lines.push(
          `  ${file.relativePath}:${importInfo.line}  import from "${importInfo.source}"`
        );
      } else if (refSym) {
        lines.push(
          `  ${file.relativePath}:${refSym.lineStart}  used in ${refSym.kind} ${refSym.name}`
        );
      }
    }
  }

  if (lines.length === 0) {
    return `No definitions or references found for "${symbol}".`;
  }

  return lines.join("\n").trimEnd();
}

async function cmdLs(store: IndexStore, root: string, args: Args): Promise<string> {
  const dirPath = args.positional[0]
    ? resolveProjectPath(root, args.positional[0])
    : store.projectPath;
  const files = store.listDirectory(dirPath);

  if (files.length === 0) {
    return `No indexed files in "${dirPath}".`;
  }

  const lines: string[] = [];
  for (const f of files) {
    lines.push(
      `${f.relativePath}  (${f.symbolCount} symbols, ~${f.totalTokens.toLocaleString()} tokens)`
    );
    if (f.symbols.length > 0) {
      lines.push(`  ${f.symbols.join(", ")}`);
    }
    lines.push("");
  }

  return lines.join("\n").trimEnd();
}

async function cmdStats(store: IndexStore): Promise<string> {
  const files = store.getAllFiles();
  let totalTokens = 0;
  let totalSigTokens = 0;
  const langCount = new Map<string, number>();

  for (const fi of files) {
    totalTokens += fi.totalTokens;
    for (const sym of fi.symbols) {
      totalSigTokens += sym.signatureTokens;
    }
    const ext = fi.relativePath.split(".").pop() || "?";
    langCount.set(ext, (langCount.get(ext) || 0) + 1);
  }

  const langs = [...langCount.entries()]
    .sort((a, b) => b[1] - a[1])
    .map(([ext, count]) => `  .${ext}: ${count} files`)
    .join("\n");

  const savingsPct = totalTokens > 0
    ? Math.round((1 - totalSigTokens / totalTokens) * 100)
    : 0;

  return [
    `Project: ${store.projectPath}`,
    `Files indexed: ${files.length}`,
    `Total symbols: ${store.totalSymbols}`,
    ``,
    `Token estimates:`,
    `  Full reads (L3): ~${totalTokens.toLocaleString()} tokens`,
    `  Signatures (L1): ~${totalSigTokens.toLocaleString()} tokens`,
    `  Savings at L1:   ~${savingsPct}%`,
    ``,
    `Languages:`,
    langs,
  ].join("\n");
}

async function cmdReindex(store: IndexStore): Promise<string> {
  const start = Date.now();
  const { indexed } = await store.rebuildProject();
  await store.saveToDisk();
  const elapsed = Date.now() - start;
  return `Reindexed ${indexed} files in ${elapsed}ms. Cache saved.`;
}

function cmdHelp(): string {
  return `ace — Adaptive Context Engine

Efficient codebase retrieval for AI coding agents.
Uses tree-sitter AST parsing to serve code at multiple detail levels.

Commands:
  ace inspect <file> [--level L0|L1|L2|L3] [--symbols a,b]
      Read a file at the specified detail level (default: L1 signatures).
      L0 = metadata only, L1 = signatures, L2 = specific symbol source, L3 = full file.

  ace search <query> [--max N]
      Search for symbols by name across the codebase.

  ace refs <symbol>
      Find where a symbol is defined and imported.

  ace ls [dir]
      List indexed files and their symbols in a directory.

  ace stats
      Show codebase statistics and token savings.

  ace reindex
      Force a full reindex and save cache.

Options:
  --root <path>  Project root directory (overrides ACE_ROOT and git auto-detection)

Environment:
  ACE_ROOT    Project root directory (used when --root is not set)

The index is cached to .ace-index.json at the resolved project root.
Relative paths are resolved from that root. Only changed files are re-parsed.
Add .ace-index.json to .gitignore.`;
}

// ── Main ───────────────────────────────────────────────────────────

async function main() {
  const args = parseArgs(process.argv);

  if (args.command === "help" || args.command === "--help" || args.command === "-h") {
    console.log(cmdHelp());
    return;
  }

  const root = await findProjectRoot(args);
  const store = await getStore(root);

  let output: string;

  switch (args.command) {
    case "inspect":
    case "i":
      output = await cmdInspect(store, root, args);
      break;
    case "search":
    case "s":
      output = await cmdSearch(store, args);
      break;
    case "refs":
    case "r":
      output = await cmdRefs(store, args);
      break;
    case "ls":
    case "l":
      output = await cmdLs(store, root, args);
      break;
    case "stats":
      output = await cmdStats(store);
      break;
    case "reindex":
      output = await cmdReindex(store);
      break;
    default:
      output = `Unknown command: ${args.command}\n\n${cmdHelp()}`;
  }

  console.log(output);
}

main().catch((err) => {
  console.error(`[ace] error: ${err.message}`);
  process.exit(1);
});
