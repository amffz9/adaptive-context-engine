#!/usr/bin/env node
// TEMPORARY (Rust port, deleted at cutover): dumps the oracle's index content for one root as
// newline-delimited JSON, one object per file in code-point path order, so the parity harness can
// compare it with `ace debug dump-index` from the Rust build.
//
// usage: node scripts/dump-index.mjs <root> [--index-dir <dir>] [--no-refresh]
//   Brings the index up to date first (one-shot `ace stats`), unless --no-refresh.
//   Without --index-dir, ACE_INDEX_DIR or the default cache location is used.
//
// Line 1 is {"format":"ace-index-dump/1", ...}; every later line is one file:
//   {"path","tokens","symbols":[...],"imports":[...],"refs":[...]}
// Row ids, baseName columns, hashes, times and vector tables are left out: they are internal
// or masked. Symbols, imports and refs keep the order the oracle extracted them in.

import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import Database from "better-sqlite3";
import { resolveIndexLocation } from "../dist/index-location.js";
import { compareCodePoints } from "../dist/util.js";

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const root = args.find((a) => !a.startsWith("--") && args[args.indexOf(a) - 1] !== "--index-dir");
const indexDirAt = args.indexOf("--index-dir");
if (!root) {
  console.error("usage: node scripts/dump-index.mjs <root> [--index-dir <dir>] [--no-refresh]");
  process.exit(2);
}
const env = { ...process.env, ACE_NO_DAEMON: "1" };
if (indexDirAt !== -1) env.ACE_INDEX_DIR = resolve(args[indexDirAt + 1]);

if (!args.includes("--no-refresh")) {
  const run = spawnSync(process.execPath, [resolve(here, "../dist/cli.js"), "stats", "--root", root, "--quiet", "--json"], {
    env, encoding: "utf8", maxBuffer: 1 << 28,
  });
  if (run.status !== 0) {
    console.error("indexing failed:\n" + run.stderr + run.stdout);
    process.exit(1);
  }
}
Object.assign(process.env, env);
const location = resolveIndexLocation(resolve(root));
const db = new Database(location.indexPath, { readonly: true });

const files = db.prepare("SELECT id, relativePath, totalTokens FROM files").all()
  .sort((a, b) => compareCodePoints(a.relativePath, b.relativePath));
const symbols = db.prepare("SELECT * FROM symbols WHERE fileId = ? ORDER BY id");
const imports = db.prepare("SELECT * FROM imports WHERE fileId = ? ORDER BY id");
const refs = db.prepare("SELECT * FROM refs WHERE fileId = ? ORDER BY id");
const nul = (v) => (v === null || v === undefined ? null : v);

const out = [JSON.stringify({ format: "ace-index-dump/1", files: files.length })];
for (const file of files) {
  out.push(JSON.stringify({
    path: file.relativePath,
    tokens: file.totalTokens,
    symbols: symbols.all(file.id).map((s) => ({
      name: s.name, kind: s.kind, lineStart: s.lineStart, lineEnd: s.lineEnd,
      docComment: nul(s.docComment), signature: s.signature, tokens: s.tokens,
      signatureTokens: s.signatureTokens, children: JSON.parse(s.children),
      exported: s.exported === 1, parent: nul(s.parent),
    })),
    imports: imports.all(file.id).map((i) => ({
      source: i.source, names: JSON.parse(i.names), bindings: JSON.parse(i.bindings), line: i.line,
    })),
    refs: refs.all(file.id).map((r) => ({
      kind: r.kind, name: r.name, line: r.line, column: r.col,
      source: nul(r.source), contextSymbol: nul(r.contextSymbol),
    })),
  }));
}
process.stdout.write(out.join("\n") + "\n");
