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
  assert.match(result.stdout, /ace inspect auth\.ts --symbol refreshTokenFlow/);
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
