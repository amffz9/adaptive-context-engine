import { resolveIndexLocation } from "../dist/index-location.js";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, realpath, rm, stat, symlink, utimes, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import Database from "better-sqlite3";
import { createFakeEmbedder } from "../dist/embeddings.js";
import { IndexStore } from "../dist/index-store.js";
import { tempFixturePrefix } from "./helpers.mjs";

async function project(t, files = {}) {
  const root = await mkdtemp(tempFixturePrefix());
  for (const [name, source] of Object.entries(files)) {
    await writeFile(join(root, name), source, "utf-8");
  }
  t.after(async () => rm(root, { recursive: true, force: true }));
  return root;
}

test("canonical root aliases preserve indexed ids and vector coverage", async (t) => {
  const root = await project(t, { "main.ts": "export function alpha() { return alpha(); }\n" });
  const alias = `${root}-alias`;
  await symlink(root, alias);
  t.after(async () => rm(alias, { force: true }));

  let store = new IndexStore(root);
  await store.init();
  await store.embedProject(createFakeEmbedder(8));
  const beforeId = store.getFile(join(root, "main.ts")).symbols[0].id;
  const beforeStatus = store.getEmbeddingStatus();
  store.close();

  // Simulate a v8 cache written before root canonicalization.
  const legacy = new Database(resolveIndexLocation(root).indexPath);
  legacy.prepare("UPDATE meta SET value = ? WHERE key = 'projectRoot'").run(alias);
  legacy.prepare("UPDATE files SET filePath = ? || '/' || relativePath").run(alias);
  legacy.close();

  store = new IndexStore(alias);
  await store.init();
  assert.equal(store.projectPath, await realpath(root));
  assert.equal(store.getFile(join(alias, "main.ts")).symbols[0].id, beforeId);
  assert.deepEqual(store.getEmbeddingStatus(), beforeStatus);
  const validated = await store.validateFile(join(alias, "main.ts"));
  assert.equal(validated.indexed, false);
  store.close();
});

test("additive extraction migration preserves symbol ids and vectors", async (t) => {
  const root = await project(t, { "main.ts": "export function alpha() { return alpha(); }\n" });
  let store = new IndexStore(root);
  await store.init();
  await store.embedProject(createFakeEmbedder(8));
  const symbolId = store.getFile(join(root, "main.ts")).symbols[0].id;
  const status = store.getEmbeddingStatus();
  store.close();

  const db = new Database(resolveIndexLocation(root).indexPath);
  db.prepare("UPDATE meta SET value = '1' WHERE key = 'referenceExtractorVersion'").run();
  db.close();

  store = new IndexStore(root);
  const refreshed = await store.init();
  assert.equal(refreshed.indexed, 1);
  assert.equal(store.getFile(join(root, "main.ts")).symbols[0].id, symbolId);
  assert.deepEqual(store.getEmbeddingStatus(), status);
  store.close();
});

test("a symbol extractor upgrade reparses unchanged files and relinks their vectors", async (t) => {
  const root = await project(t, {
    "main.ts": "export function alpha() { return 1; }\nexport const beta = 2;\n",
  });
  let store = new IndexStore(root);
  await store.init();
  await store.embedProject(createFakeEmbedder(8));
  const status = store.getEmbeddingStatus();
  store.close();

  // Simulate rows written by an older extractor: a stale signature and an
  // older version stamp, with the file itself untouched.
  const db = new Database(resolveIndexLocation(root).indexPath);
  db.prepare("UPDATE symbols SET signature = 'stale' WHERE name = 'alpha'").run();
  db.prepare("UPDATE meta SET value = '0' WHERE key = 'symbolExtractorVersion'").run();
  db.close();

  store = new IndexStore(root);
  const refreshed = await store.init();
  assert.equal(refreshed.indexed, 1);
  const alpha = store.getFile(join(root, "main.ts")).symbols.find((symbol) => symbol.name === "alpha");
  assert.equal(alpha.signature, "function alpha()");
  assert.deepEqual(store.getEmbeddingStatus(), status, "vectors relink from the cache");
  assert.notEqual(store.getMeta("symbolExtractorVersion"), "0");
  assert.equal((await store.init()).indexed, 0, "the refresh runs once");
  store.close();
});

test("a symbol extractor upgrade relinks vectors embedded before embedMaxChars was recorded", async (t) => {
  const root = await project(t, { "main.ts": "export function alpha() { return 1; }\n" });
  // A real model id, so its configured maxChars is known without the meta row.
  const embedder = { ...createFakeEmbedder(8), model: "Snowflake/snowflake-arctic-embed-xs" };
  let store = new IndexStore(root);
  await store.init();
  await store.embedProject(embedder);
  const status = store.getEmbeddingStatus();
  assert.equal(status.embedded, 1);
  store.close();

  const db = new Database(resolveIndexLocation(root).indexPath);
  db.prepare("DELETE FROM meta WHERE key = 'embedMaxChars'").run();
  db.prepare("UPDATE meta SET value = '0' WHERE key = 'symbolExtractorVersion'").run();
  db.close();

  store = new IndexStore(root);
  assert.equal((await store.init()).indexed, 1);
  assert.deepEqual(store.getEmbeddingStatus(), status);
  store.close();
});

test("root aliases preserve file symlink identities across validation and removal", async (t) => {
  // Every non-ignored file is indexed, so the target sits in an ignored directory.
  const root = await project(t);
  await mkdir(join(root, "node_modules"));
  await writeFile(join(root, "node_modules", "source.txt"), "export function linked() { return 1; }\n");
  await symlink("node_modules/source.txt", join(root, "linked.ts"));
  const alias = `${root}-alias`;
  await symlink(root, alias);
  t.after(async () => rm(alias, { force: true }));
  const store = new IndexStore(alias);
  t.after(() => store.close());

  assert.equal((await store.init()).indexed, 1);
  const file = store.getFile(join(alias, "linked.ts"));
  assert.equal(file.relativePath, "linked.ts");
  assert.equal(file.symbols[0].name, "linked");
  const id = file.symbols[0].id;
  assert.equal((await store.init()).indexed, 0);
  assert.equal(store.getFile(join(root, "linked.ts")).symbols[0].id, id);
  assert.equal((await store.validateFile(join(root, "linked.ts"))).indexed, false);
  assert.equal(store.fileCount, 1);

  await rm(join(root, "linked.ts"));
  await store.init();
  assert.equal(store.fileCount, 0);
});

test("reindex relinks unchanged symbol texts from vector_cache", async (t) => {
  const root = await project(t, { "main.ts": "export function alpha() { return 1; }\n" });
  const store = new IndexStore(root);
  await store.init();
  const embedder = createFakeEmbedder(8);
  await store.embedProject(embedder);
  const before = store.getEmbeddingStatus();

  await writeFile(join(root, "main.ts"), "export function alpha() { return 1; }\n\n", "utf-8");
  await store.init();
  assert.deepEqual(store.getEmbeddingStatus(), before);
  store.close();
});

test("exact ref lookups use indexed name, baseName, and source seeks", async (t) => {
  const root = await project(t, {
    "main.cpp": "int mount(); int main() { return Widget::mount(); }\n",
  });
  const store = new IndexStore(root);
  await store.init();
  const result = store.findReferencesDetailed("mount", { exact: true });
  assert.ok(result.definitions.length + result.usages.length + result.members.length > 0);
  store.close();

  const db = new Database(resolveIndexLocation(root).indexPath, { readonly: true });
  const details = (sql, ...params) =>
    db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(...params).map((row) => row.detail).join(" | ");
  assert.match(details("SELECT * FROM refs WHERE name = ? COLLATE NOCASE UNION SELECT * FROM refs WHERE baseName = ? COLLATE NOCASE", "mount", "mount"), /SEARCH refs USING INDEX idx_ref_name/);
  assert.match(details("SELECT * FROM refs WHERE name = ? COLLATE NOCASE UNION SELECT * FROM refs WHERE baseName = ? COLLATE NOCASE", "mount", "mount"), /SEARCH refs USING INDEX idx_ref_baseName/);
  assert.match(details("SELECT * FROM symbols WHERE name = ? COLLATE NOCASE UNION SELECT * FROM symbols WHERE baseName = ? COLLATE NOCASE", "mount", "mount"), /SEARCH symbols USING INDEX idx_sym_name/);
  assert.match(details("SELECT * FROM symbols WHERE name = ? COLLATE NOCASE UNION SELECT * FROM symbols WHERE baseName = ? COLLATE NOCASE", "mount", "mount"), /SEARCH symbols USING INDEX idx_sym_baseName/);
  assert.match(details("SELECT * FROM refs WHERE source = ? COLLATE NOCASE", "mount"), /SEARCH refs USING INDEX idx_ref_source/);
  db.close();
});

test("locate, search, query fallback, and refs avoid unrelated reference hydration", async (t) => {
  const root = await project(t, {
    "main.ts": "export function alpha() { return alpha(); }\n",
    "other.ts": "export function beta() { return beta(); }\n",
  });
  const store = new IndexStore(root);
  await store.init();
  assert.ok(store.searchFilesDetailed("main")[0]);
  assert.equal("references" in store.searchFilesDetailed("main")[0].file, false);
  assert.ok(store.searchSymbolsDetailed("alpha")[0]);
  assert.deepEqual(store.searchSymbolsDetailed("alpha")[0].file.references, []);
  assert.ok(store.queryCandidates("term-with-no-seed", 5).length > 0);
  assert.ok(store.queryCandidates("term-with-no-seed", 5).every((row) => row.file.references.length === 0));
  const refs = store.findReferencesDetailed("alpha", { exact: true });
  assert.ok(refs.definitions.length > 0);
  assert.ok(refs.definitions.every((row) => !("references" in row.file)));
  assert.ok([...refs.exports, ...refs.imports, ...refs.usages, ...refs.members].every((row) => !("references" in row.file)));
  store.close();
});

test("stats use aggregate values and validateFile catches same-stat content edits", async (t) => {
  const root = await project(t, {
    "main.ts": "export function alpha() { return 1; }\n",
    "style.css": ".thing { color: red; }\n",
  });
  const store = new IndexStore(root);
  await store.init();
  const summary = store.getStatsSummary();
  assert.equal(summary.indexedFiles, 2);
  assert.ok(summary.totalSymbols >= 2);
  assert.deepEqual(summary.languages, [
    { extension: "css", files: 1 },
    { extension: "ts", files: 1 },
  ]);

  const file = join(root, "main.ts");
  const oldStat = await stat(file);
  await writeFile(file, "export function bravo() { return 1; }\n", "utf-8");
  await utimes(file, oldStat.atime, oldStat.mtime);
  const validated = await store.validateFile(file);
  assert.match(validated.source, /bravo/);
  assert.equal(store.searchSymbolsDetailed("alpha", { exact: true }).length, 0);
  assert.equal(store.searchSymbolsDetailed("bravo", { exact: true }).length, 1);
  store.close();
});
