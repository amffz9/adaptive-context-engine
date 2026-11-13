#!/usr/bin/env node
// TEMPORARY (Rust port, deleted at cutover): freezes the oracle's parser output into tests/golden/.
//
//   1. Runs the whole Node suite with a loader hook that records every parseFile, stripMacros and
//      seedMacroRules call (so every inline source in every test is captured), plus every file in
//      tests/fixtures.
//   2. De-duplicates by (kind, extension, rules, source) and writes one JSON file per case:
//        tests/golden/parse/<ext>-<hash>.json         { path, source, macroRules, expected }
//        tests/golden/strip-macros/<hash>.json         { source, rules, expected }
//        tests/golden/seed-macro-rules/<hash>.json     { source, expected }
//
// usage: node scripts/make-goldens.mjs [--keep-raw <dir>]

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const keepAt = process.argv.indexOf("--keep-raw");
const raw = keepAt === -1 ? mkdtempSync(join(tmpdir(), "ace-golden-raw-")) : resolve(process.argv[keepAt + 1]);
const env = {
  ...process.env,
  ACE_GOLDEN_DIR: raw,
  NODE_OPTIONS: `--import ${pathToFileURL(join(repo, "scripts/golden/register.mjs")).href}`,
};
const run = (args) => spawnSync(process.execPath, args, { cwd: repo, env, stdio: ["ignore", "inherit", "inherit"] });

for (const step of [["scripts/golden/fixtures.mjs"], ["scripts/run-tests.mjs"]]) {
  let result = run(step);
  // The suite has timing-sensitive daemon tests that occasionally fail under load; one retry.
  if (result.status !== 0 && step[0].endsWith("run-tests.mjs")) {
    console.error("test suite failed; retrying once");
    result = run(step);
  }
  // Windows hosts fail the daemon and symlink tests for platform reasons that never touch the
  // parser; ACE_GOLDEN_TOLERATE_SUITE_FAILURES=1 keeps what the suite recorded anyway.
  if (result.status !== 0 && step[0].endsWith("run-tests.mjs") && process.env.ACE_GOLDEN_TOLERATE_SUITE_FAILURES) {
    console.error("test suite failed; recorded inputs kept (ACE_GOLDEN_TOLERATE_SUITE_FAILURES)");
    continue;
  }
  if (result.status !== 0) {
    console.error(`${step[0]} failed (exit ${result.status}); no goldens written`);
    process.exit(1);
  }
}

const cases = new Map();
for (const file of readdirSync(raw).filter((f) => f.endsWith(".ndjson"))) {
  for (const line of readFileSync(join(raw, file), "utf8").split("\n")) {
    if (!line) continue;
    const r = JSON.parse(line);
    const ext = r.path ? r.path.slice(r.path.lastIndexOf(".") + 1).toLowerCase() : "";
    const key = JSON.stringify([r.kind, ext, r.macroRules ?? r.rules ?? null, r.source]);
    if (!cases.has(key)) cases.set(key, { ...r, ext });
  }
}

const out = join(repo, "tests/golden");
rmSync(out, { recursive: true, force: true });
const counts = {};
for (const [key, r] of [...cases].sort(([a], [b]) => (a < b ? -1 : 1))) {
  const hash = createHash("sha1").update(key).digest("hex").slice(0, 10);
  let dir, name, body;
  if (r.kind === "parse") {
    dir = "parse"; name = `${r.ext || "none"}-${hash}`;
    // The oracle only reads the extension, and tests parse inside random temp directories, so
    // the recorded path is normalised to keep the goldens reproducible.
    body = { path: r.ext ? `input.${r.ext}` : "input", source: r.source, macroRules: r.macroRules, expected: r.result };
  } else if (r.kind === "stripMacros") {
    dir = "strip-macros"; name = hash;
    body = { source: r.source, rules: r.rules, expected: r.output };
  } else {
    dir = "seed-macro-rules"; name = hash;
    body = { source: r.source, expected: r.rules };
  }
  mkdirSync(join(out, dir), { recursive: true });
  writeFileSync(join(out, dir, `${name}.json`), JSON.stringify(body, null, 1) + "\n");
  counts[dir] = (counts[dir] ?? 0) + 1;
}
if (keepAt === -1) rmSync(raw, { recursive: true, force: true });
console.log("goldens written to tests/golden:", counts);
