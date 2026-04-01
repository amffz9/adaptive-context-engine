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

test("ace locate --json returns file matches with inspect suggestions", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "auth.ts"), "export function refreshToken() {}\n", "utf-8");

  const result = await runAce(root, ["locate", "auth.ts", "--json"]);
  assert.equal(result.code, 0);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, true);
  assert.equal(payload.command, "locate");
  assert.equal(payload.data.query, "auth.ts");
  assert.equal(payload.data.results[0].file, "auth.ts");
  assert.match(payload.data.results[0].matchedOn[0], /^exact-(path|basename)$/);
  assert.equal(payload.data.results[0].suggestedCommand, "ace inspect auth.ts");
  assert.equal(payload.suggestions[0].command, "ace inspect auth.ts");
});

test("ace query --json returns additive relevance fields", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "auth.ts"),
    [
      "/** refresh token flow for API sessions */",
      "export function refreshTokenFlow() {}",
      "",
    ].join("\n"),
    "utf-8"
  );

  const result = await runAce(root, ["query", "refresh token flow", "--json"]);
  assert.equal(result.code, 0);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, true);
  assert.equal(payload.command, "query");
  assert.equal(payload.data.results[0].matchType, "symbol");
  assert.equal(payload.data.results[0].primaryReason, "name");
  assert.deepEqual(payload.data.results[0].matchedTokens, ["refresh", "token", "flow"]);
  assert.equal(payload.data.results[0].matchedSemanticTokens, 3);
  assert.equal(payload.data.results[0].totalSemanticTokens, 3);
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

test("ace locate --exact --json reports no_match with exit code 4", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.js"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["locate", "widget", "--exact", "--json"]);
  assert.equal(result.code, 4);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, false);
  assert.equal(payload.command, "locate");
  assert.equal(payload.error.code, "no_match");
});

test("ace query rejects conflicting result-shape flags", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.js"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["query", "mount", "--symbols-only", "--files-only"]);
  assert.equal(result.code, 2);
  assert.match(result.stdout, /Use either --symbols-only or --files-only/);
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
