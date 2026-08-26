#!/usr/bin/env node
// Cross-platform stand-in for `node --test tests/*.test.mjs`: shells
// (cmd.exe in particular) don't expand globs, so we expand it ourselves.

import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { glob } from "glob";

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const files = await glob("tests/*.test.mjs", { cwd: rootDir, absolute: true });

if (files.length === 0) {
  console.error("No test files matched tests/*.test.mjs");
  process.exit(1);
}

const result = spawnSync(process.execPath, ["--test", ...files, ...process.argv.slice(2)], {
  cwd: rootDir,
  stdio: "inherit",
});
if (result.error) throw result.error;
process.exit(result.status ?? 1);
