import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import { runAce } from "./cli-helpers.mjs";
import { tempFixturePrefix } from "./helpers.mjs";

test("ace query finds likely symbols from natural language", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "auth.ts"),
    [
      "/** refresh token flow for API sessions */",
      "export function refreshTokenFlow() {",
      "  return 'ok';",
      "}",
      "",
    ].join("\n"),
    "utf-8"
  );
  await writeFile(join(root, "view.ts"), "export function renderHome() {}\n", "utf-8");

  const result = await runAce(root, ["query", "refresh token flow"]);
  assert.equal(result.code, 0);
  assert.match(result.stdout, /auth\.ts:2\s+function refreshTokenFlow/);
  assert.doesNotMatch(result.stdout, /refreshTokenFlow\(\)/);
});

test("ace query --exact --json can target an exact symbol", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "auth.ts"), "export function refreshTokenFlow() {}\n", "utf-8");

  const result = await runAce(root, ["query", "refreshTokenFlow", "--exact", "--json"]);
  assert.equal(result.code, 0);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, true);
  assert.equal(payload.command, "query");
  assert.equal(payload.data.results[0].symbol, "refreshTokenFlow");
});

test("ace query ignores stopword-only matches and keeps output terse", async (t) => {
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
  await writeFile(join(root, "and.ts"), "export function andOperator() {}\n", "utf-8");

  const result = await runAce(root, ["query", "refresh token flow and"]);
  assert.equal(result.code, 0);
  const lines = result.stdout.trim().split("\n");
  assert.match(lines[0], /^auth\.ts:2\s+function refreshTokenFlow\s+\[[a-z]+ \d+\/\d+\]$/);
  assert.equal(lines.length, 1);
});

test("ace query defaults to five results but respects an explicit max", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  for (let index = 0; index < 7; index++) {
    await writeFile(
      join(root, `alpha-${index}.ts`),
      `export function alphaThing${index}() {}\n`,
      "utf-8"
    );
  }

  const defaultResult = await runAce(root, ["query", "alpha"]);
  assert.equal(defaultResult.code, 0);
  assert.equal(defaultResult.stdout.trim().split("\n").length, 5);

  const expandedResult = await runAce(root, ["query", "alpha", "--max", "6"]);
  assert.equal(expandedResult.code, 0);
  assert.equal(expandedResult.stdout.trim().split("\n").length, 6);
});

test("ace query supports symbols-only, files-only, kinds, and explain", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "auth.ts"),
    [
      "export const TOKEN_CACHE = 1;",
      "/** refresh token flow */",
      "export function refreshTokenFlow() {}",
      "",
    ].join("\n"),
    "utf-8"
  );

  const symbolsOnly = await runAce(root, ["query", "refresh token flow", "--symbols-only"]);
  assert.equal(symbolsOnly.code, 0);
  assert.match(symbolsOnly.stdout, /function refreshTokenFlow/);
  assert.doesNotMatch(symbolsOnly.stdout, /^auth\.ts\s+\[/m);

  const filesOnly = await runAce(root, ["query", "refresh token flow", "--files-only"]);
  assert.equal(filesOnly.code, 0);
  assert.match(filesOnly.stdout, /^auth\.ts\s+\[[a-z]+ \d+\/\d+\]$/m);
  assert.doesNotMatch(filesOnly.stdout, /function refreshTokenFlow/);

  const constantsOnly = await runAce(root, [
    "query",
    "token",
    "--symbols-only",
    "--kinds",
    "constant",
  ]);
  assert.equal(constantsOnly.code, 0);
  assert.match(constantsOnly.stdout, /constant TOKEN_CACHE/);
  assert.doesNotMatch(constantsOnly.stdout, /function refreshTokenFlow/);

  const explain = await runAce(root, ["query", "refresh token flow", "--explain"]);
  assert.equal(explain.code, 0);
  assert.match(explain.stdout, /matched: refresh, token, flow/);
  assert.match(explain.stdout, /reasons: /);
});
