#!/usr/bin/env node
// Cross-platform stand-in for `node --test tests/*.test.mjs`: shells
// (cmd.exe in particular) don't expand globs, so we expand it ourselves.

import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { glob } from "glob";

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const files = await glob("tests/*.test.mjs", { cwd: rootDir, absolute: true });

if (files.length === 0) {
  console.error("No test files matched tests/*.test.mjs");
  process.exit(1);
}

const temporaryCache = process.env.ACE_INDEX_DIR === undefined
  ? mkdtempSync(resolve(tmpdir(), "ace-test-indexes-")) : undefined;
if (temporaryCache) process.env.ACE_INDEX_DIR = temporaryCache;
if (process.env.ACE_NO_DAEMON === undefined) process.env.ACE_NO_DAEMON = "1";

const result = spawnSync(process.execPath, ["--test", ...files, ...process.argv.slice(2)], {
  cwd: rootDir,
  stdio: "inherit",
});
if (temporaryCache) rmSync(temporaryCache, { recursive: true, force: true });
if (result.error) throw result.error;
process.exit(result.status ?? 1);
