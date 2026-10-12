import assert from "node:assert/strict";
import { mkdir, mkdtemp, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { resolveRequestRoot, runAce } from "../dist/engine.js";

function capture() {
  let value = "";
  return { stream: { write(chunk) { value += String(chunk); } }, read: () => value };
}

async function fixture(label) {
  const base = await mkdtemp(join(tmpdir(), `ace-engine-${label}-`));
  const root = join(base, "project");
  await mkdir(root);
  await writeFile(join(root, `${label}.ts`), `export function ${label}Symbol() { return "${label}"; }\n`);
  return { base, root };
}

test("runAce isolates cwd, env, and output across concurrent requests", async (t) => {
  const left = await fixture("left");
  const right = await fixture("right");
  t.after(async () => Promise.all([
    rm(left.base, { recursive: true, force: true }),
    rm(right.base, { recursive: true, force: true }),
  ]));

  const invoke = async ({ base }, expected) => {
    const stdout = capture();
    const stderr = capture();
    const code = await runAce({
      argv: ["node", "ace", "stats", "--json"],
      cwd: base,
      env: { HOME: base, ACE_ROOT: "project", ACE_INDEX_DIR: "indexes", ACE_EMBEDDER: "fake" },
      stdout: stdout.stream,
      stderr: stderr.stream,
    });
    assert.equal(code, 0, stderr.read());
    const envelope = JSON.parse(stdout.read());
    assert.equal(envelope.root, await realpath(join(base, "project")));
    assert.equal(envelope.data.indexedFiles, 1);
    assert.match(stderr.read(), /\[ace\] indexed 1 files/);
    assert.equal(envelope.data.languages[0].extension, "ts");
    assert.equal(envelope.data.project.includes(expected), true);
  };

  await Promise.all([invoke(left, "left"), invoke(right, "right")]);
  assert.equal((await readdir(join(left.base, "indexes"))).length, 1);
  assert.equal((await readdir(join(right.base, "indexes"))).length, 1);
});

test("runAce returns errors and attaches fallback diagnostics only to JSON", async (t) => {
  const fixtureRoot = await fixture("errors");
  t.after(() => rm(fixtureRoot.base, { recursive: true, force: true }));
  const env = { HOME: fixtureRoot.base, ACE_ROOT: "project", ACE_INDEX_DIR: "indexes" };

  const jsonOut = capture();
  const jsonErr = capture();
  const jsonCode = await runAce({
    argv: ["node", "ace", "search", "missing", "--exact", "--json", "--quiet"],
    cwd: fixtureRoot.base,
    env,
    stdout: jsonOut.stream,
    stderr: jsonErr.stream,
    fallbackReason: "test transport failure",
  });
  assert.equal(jsonCode, 4);
  const envelope = JSON.parse(jsonOut.read());
  assert.deepEqual(envelope.diagnostics, { daemonFallback: "test transport failure" });
  assert.equal(envelope.error.code, "no_match");

  const textOut = capture();
  const textErr = capture();
  const usageCode = await runAce({
    argv: ["node", "ace", "--unknown"],
    cwd: fixtureRoot.base,
    env,
    stdout: textOut.stream,
    stderr: textErr.stream,
    fallbackReason: "hidden in text mode",
  });
  assert.equal(usageCode, 2);
  assert.match(textOut.read(), /Unknown flag: --unknown/);
  assert.doesNotMatch(textOut.read(), /hidden in text mode/);
  assert.equal(textErr.read(), "");
});

test("request root resolution keeps empty environment paths relative to request cwd", async (t) => {
  const item = await fixture("emptyenv");
  t.after(() => rm(item.base, { recursive: true, force: true }));
  const argv = ["node", "ace", "stats", "--root", "project"];

  const explicitEmpty = await resolveRequestRoot({
    argv,
    cwd: item.base,
    env: { HOME: "", ACE_INDEX_DIR: "" },
  });
  assert.equal(explicitEmpty.indexPath.startsWith(`${item.base}/`), true);
  assert.equal(explicitEmpty.indexPath.includes("/.cache/"), false);

  const emptyHome = await resolveRequestRoot({ argv, cwd: item.base, env: { HOME: "" } });
  assert.equal(emptyHome.indexPath.startsWith(join(item.base, ".cache", "ace", "indexes")), true);
});
