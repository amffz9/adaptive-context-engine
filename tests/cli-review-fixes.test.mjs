import { resolveIndexLocation } from "../dist/index-location.js";
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, stat, utimes, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import { runAce } from "./cli-helpers.mjs";
import { tempFixturePrefix } from "./helpers.mjs";

async function fixtureRoot(t) {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });
  return root;
}

test("ace refs declares name-based candidate semantics in text and JSON", async (t) => {
  const root = await fixtureRoot(t);
  await writeFile(
    join(root, "source.ts"),
    "export function probeTarget(value: number) { return value; }\n",
    "utf-8"
  );
  await writeFile(
    join(root, "consumer.ts"),
    [
      'import { probeTarget as aliased } from "./source";',
      "const direct = probeTarget(3);",
      "function unrelated(probeTarget: (n: number) => number) { return probeTarget(4); }",
      "const object = { probeTarget() { return 5; } };",
      "object.probeTarget();",
      "aliased(6);",
      "",
    ].join("\n"),
    "utf-8"
  );

  const textResult = await runAce(root, ["refs", "probeTarget", "--exact", "--quiet"]);
  assert.equal(textResult.code, 0, textResult.stderr);
  assert.match(
    textResult.stdout,
    /^Name-based reference candidates \(binding identity is not resolved\)\./
  );
  assert.match(textResult.stdout, /member probeTarget/);
  assert.match(textResult.stdout, /usage probeTarget used in unrelated/);

  const jsonResult = await runAce(root, [
    "refs",
    "probeTarget",
    "--exact",
    "--json",
    "--quiet",
  ]);
  assert.equal(jsonResult.code, 0, jsonResult.stderr);
  const envelope = JSON.parse(jsonResult.stdout);
  assert.deepEqual(envelope.data.matchSemantics, {
    kind: "name-based-candidates",
    bindingResolution: false,
    caseSensitive: false,
    qualifiedNameMatching: "full-or-last-segment",
  });
  assert.deepEqual(envelope.warnings, []);
  assert.ok(envelope.data.members.some((entry) => entry.name === "probeTarget"));
  assert.ok(envelope.data.usages.some((entry) => entry.contextSymbol === "unrelated"));

  const aliasResult = await runAce(root, ["refs", "aliased", "--exact", "--json", "--quiet"]);
  assert.equal(aliasResult.code, 0, aliasResult.stderr);
  const aliasEnvelope = JSON.parse(aliasResult.stdout);
  assert.equal(aliasEnvelope.data.matchSemantics.kind, "name-based-candidates");
  assert.ok(aliasEnvelope.data.imports.some((entry) => entry.name === "aliased"));
});

test("explicit ordinary-file inspect refreshes only the requested file", async (t) => {
  const root = await fixtureRoot(t);
  const targetPath = join(root, "target.ts");
  const otherPath = join(root, "other.ts");
  await writeFile(targetPath, "export function alphaTarget() {}\n", "utf-8");
  await writeFile(otherPath, "export function beforeOther() {}\n", "utf-8");

  const initial = await runAce(root, ["stats", "--quiet"]);
  assert.equal(initial.code, 0, initial.stderr);

  const originalTargetStat = await stat(targetPath);
  await writeFile(targetPath, "export function omegaTarget() {}\n", "utf-8");
  await utimes(targetPath, originalTargetStat.atime, originalTargetStat.mtime);
  await writeFile(otherPath, "export function afterOther() {}\n", "utf-8");

  const inspected = await runAce(root, ["inspect", "target.ts", "--level", "L0", "--quiet"]);
  assert.equal(inspected.code, 0, inspected.stderr);
  assert.match(inspected.stdout, /omegaTarget/);
  assert.doesNotMatch(inspected.stdout, /alphaTarget/);

  // Inspecting one ordinary source file should leave unrelated cached files untouched.
  // Query SQLite through the already-installed driver to observe cache freshness without
  // running another global ACE command (which would intentionally validate the corpus).
  const sqlite = (await import("better-sqlite3")).default;
  const db = new sqlite(resolveIndexLocation(root).indexPath, { readonly: true });
  t.after(() => db.close());
  const target = db.prepare("SELECT fileHash FROM files WHERE relativePath = ?").get("target.ts");
  const other = db.prepare("SELECT fileHash FROM files WHERE relativePath = ?").get("other.ts");
  assert.ok(target?.fileHash);
  assert.ok(other?.fileHash);
  assert.notEqual(target.fileHash, other.fileHash);

  const staleSource = await readFile(otherPath, "utf-8");
  assert.match(staleSource, /afterOther/);
  const cachedOtherSymbols = db
    .prepare(
      "SELECT s.name FROM symbols s JOIN files f ON f.id = s.fileId WHERE f.relativePath = ?"
    )
    .all("other.ts")
    .map((row) => row.name);
  assert.deepEqual(cachedOtherSymbols, ["beforeOther"]);
});
