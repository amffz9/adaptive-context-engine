import { resolveIndexLocation } from "../dist/index-location.js";
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import Database from "better-sqlite3";
import { createFakeEmbedder } from "../dist/embeddings.js";
import { IndexStore } from "../dist/index-store.js";
import { tempFixturePrefix } from "./helpers.mjs";

async function project(t, files) {
  const root = await mkdtemp(tempFixturePrefix());
  for (const [name, source] of Object.entries(files)) {
    await writeFile(join(root, name), source, "utf-8");
  }
  t.after(async () => rm(root, { recursive: true, force: true }));
  return root;
}

function columnNames(db, table) {
  return db.prepare(`PRAGMA table_info(${table})`).all().map((row) => row.name);
}

function indexNames(db, table) {
  return db.prepare(`PRAGMA index_list(${table})`).all().map((row) => row.name);
}

test("legacy v8 schema upgrades additively while preserving ids and vectors", async (t) => {
  const root = await project(t, {
    "source.ts": "export function alpha(value: number) { return value; }\n",
    "consumer.ts": [
      'import { alpha as localAlpha } from "./source";',
      "export function useAlpha() { return localAlpha(1); }",
      "",
    ].join("\n"),
  });
  const dbPath = resolveIndexLocation(root).indexPath;

  let store = new IndexStore(root);
  await store.init();
  await store.embedProject(createFakeEmbedder(8));
  const statusBefore = store.getEmbeddingStatus();
  store.close();

  let db = new Database(dbPath);
  const fileIdsBefore = db.prepare("SELECT id, relativePath FROM files ORDER BY id").all();
  const symbolIdsBefore = db.prepare("SELECT id, fileId, name FROM symbols ORDER BY id").all();
  const vectorLinksBefore = db
    .prepare("SELECT symbolId, textHash, hex(bits) AS bits FROM symbol_vectors ORDER BY symbolId")
    .all();
  const vectorCacheBefore = db
    .prepare(
      "SELECT model, textHash, dim, hex(bits) AS bits, hex(vec) AS vec FROM vector_cache ORDER BY model, textHash"
    )
    .all();

  // Recreate the pre-addition v8 shape while retaining all legacy data.
  db.exec(`
    DROP INDEX IF EXISTS idx_sym_baseName;
    DROP INDEX IF EXISTS idx_ref_baseName;
    DROP INDEX IF EXISTS idx_ref_source;
    ALTER TABLE symbols DROP COLUMN baseName;
    ALTER TABLE refs DROP COLUMN baseName;
    ALTER TABLE imports DROP COLUMN bindings;
    DELETE FROM meta WHERE key = 'referenceExtractorVersion';
  `);
  assert.equal(db.prepare("SELECT value FROM meta WHERE key = 'version'").get().value, "8");
  assert.ok(!columnNames(db, "symbols").includes("baseName"));
  assert.ok(!columnNames(db, "refs").includes("baseName"));
  assert.ok(!columnNames(db, "imports").includes("bindings"));
  db.close();

  store = new IndexStore(root);
  const migration = await store.init();
  assert.equal(migration.indexed, 2, "both files refresh their extracted imports/references");
  assert.deepEqual(store.getEmbeddingStatus(), statusBefore);
  store.close();

  db = new Database(dbPath, { readonly: true });
  assert.deepEqual(db.prepare("SELECT id, relativePath FROM files ORDER BY id").all(), fileIdsBefore);
  assert.deepEqual(
    db.prepare("SELECT id, fileId, name FROM symbols ORDER BY id").all(),
    symbolIdsBefore
  );
  assert.deepEqual(
    db.prepare("SELECT symbolId, textHash, hex(bits) AS bits FROM symbol_vectors ORDER BY symbolId").all(),
    vectorLinksBefore
  );
  assert.deepEqual(
    db
      .prepare(
        "SELECT model, textHash, dim, hex(bits) AS bits, hex(vec) AS vec FROM vector_cache ORDER BY model, textHash"
      )
      .all(),
    vectorCacheBefore
  );
  assert.ok(columnNames(db, "symbols").includes("baseName"));
  assert.ok(columnNames(db, "refs").includes("baseName"));
  assert.ok(columnNames(db, "imports").includes("bindings"));
  assert.ok(indexNames(db, "symbols").includes("idx_sym_baseName"));
  assert.ok(indexNames(db, "refs").includes("idx_ref_baseName"));
  assert.ok(indexNames(db, "refs").includes("idx_ref_source"));
  assert.equal(
    db.prepare("SELECT value FROM meta WHERE key = 'referenceExtractorVersion'").get().value,
    "4"
  );
  assert.equal(db.prepare("SELECT baseName FROM symbols WHERE name = 'alpha'").get().baseName, "alpha");
  assert.ok(
    JSON.parse(db.prepare("SELECT bindings FROM imports WHERE source = './source'").get().bindings)
      .some(
        (binding) =>
          binding.importedName === "alpha" && binding.localName === "localAlpha"
      )
  );
  db.close();
});

test("failed extractor refresh retains its version and succeeds on retry", async (t) => {
  const root = await project(t, {
    "alpha.ts": "export function alpha() { return alpha(); }\n",
    "beta.ts": "export function beta() { return beta(); }\n",
  });
  const dbPath = resolveIndexLocation(root).indexPath;

  let store = new IndexStore(root);
  await store.init();
  store.close();

  let db = new Database(dbPath);
  db.prepare("UPDATE meta SET value = '1' WHERE key = 'referenceExtractorVersion'").run();
  db.close();

  store = new IndexStore(root);
  const originalIndexFile = store.indexFile.bind(store);
  let injected = false;
  store.indexFile = async (...args) => {
    if (!injected) {
      injected = true;
      throw new Error("injected extractor refresh failure");
    }
    return originalIndexFile(...args);
  };

  await assert.rejects(
    store.init(),
    /Reference index refresh failed for 1 file\(s\).*injected extractor refresh failure/s
  );
  assert.equal(store.getMeta("referenceExtractorVersion"), "1");

  const retried = await store.init();
  assert.equal(retried.indexed, 2);
  assert.equal(store.getMeta("referenceExtractorVersion"), "4");
  assert.ok(store.findReferencesDetailed("alpha", { exact: true }).usages.length > 0);
  assert.ok(store.findReferencesDetailed("beta", { exact: true }).usages.length > 0);
  store.close();

  db = new Database(dbPath, { readonly: true });
  assert.equal(
    db.prepare("SELECT value FROM meta WHERE key = 'referenceExtractorVersion'").get().value,
    "4"
  );
  db.close();
});
