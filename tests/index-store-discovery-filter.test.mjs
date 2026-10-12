import { resolveIndexLocation } from "../dist/index-location.js";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import Database from "better-sqlite3";
import { IndexStore } from "../dist/index-store.js";
import { tempFixturePrefix } from "./helpers.mjs";

async function fixture(t) {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => rm(root, { recursive: true, force: true }));
  return root;
}

test("nonfiles and broken symlinks do not block indexing or extractor migration", async (t) => {
  const root = await fixture(t);
  await writeFile(join(root, "main.ts"), "export function main() { return 1; }\n");
  await mkdir(join(root, "generated.ts"));
  try {
    await symlink(join(root, "missing-target"), join(root, "broken.ts"));
  } catch (error) {
    if (error?.code === "EPERM" || error?.code === "EACCES") {
      t.skip("symlinks are unavailable on this platform");
      return;
    }
    throw error;
  }

  let store = new IndexStore(root);
  const initial = await store.indexProject();
  assert.equal(initial.indexed, 1);
  assert.equal(initial.skipped, 2);
  assert.equal(store.fileCount, 1);
  store.close();

  const db = new Database(resolveIndexLocation(root).indexPath);
  db.prepare("UPDATE meta SET value = '1' WHERE key = 'referenceExtractorVersion'").run();
  db.close();

  store = new IndexStore(root);
  const migrated = await store.indexProject();
  assert.equal(migrated.indexed, 1);
  assert.equal(migrated.skipped, 2);
  assert.equal(store.fileCount, 1);
  assert.equal(store.getMeta("referenceExtractorVersion"), "4");
  store.close();
});

test("a leaf symlink that becomes broken is removed from the live index", async (t) => {
  const root = await fixture(t);
  const target = join(root, "source.txt");
  await writeFile(target, "export function linked() { return 1; }\n");
  try {
    await symlink(target, join(root, "linked.ts"));
  } catch (error) {
    if (error?.code === "EPERM" || error?.code === "EACCES") {
      t.skip("symlinks are unavailable on this platform");
      return;
    }
    throw error;
  }

  const store = new IndexStore(root);
  t.after(() => store.close());
  assert.equal((await store.indexProject()).indexed, 1);
  assert.equal(store.fileCount, 1);

  await rm(target);
  const refreshed = await store.indexProject();
  assert.equal(refreshed.removed, 1);
  assert.equal(refreshed.skipped, 1);
  assert.equal(store.fileCount, 0);
});
