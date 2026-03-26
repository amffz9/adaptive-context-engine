import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import { runAce } from "./cli-helpers.mjs";
import { tempFixturePrefix } from "./helpers.mjs";

test("ace search --json returns a structured envelope", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "auth.ts"),
    "export function refreshToken() { return 'x'; }\n",
    "utf-8"
  );

  const result = await runAce(root, ["search", "refresh", "--json"]);
  assert.equal(result.code, 0);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, true);
  assert.equal(payload.command, "search");
  assert.equal(payload.data.query, "refresh");
  assert.match(payload.data.results[0].name, /refreshToken/);
  assert.match(payload.suggestions[0].command, /ace inspect auth\.ts --symbol refreshToken/);
});

test("ace search --exact --json reports no_match with exit code 4", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.js"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["search", "unmount", "--exact", "--json"]);
  assert.equal(result.code, 4);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, false);
  assert.equal(payload.error.code, "no_match");
});

test("ace --quiet suppresses indexing logs on stderr", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.js"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["search", "mount", "--quiet"]);
  assert.equal(result.code, 0);
  assert.equal(result.stderr, "");
});
