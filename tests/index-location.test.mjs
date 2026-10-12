import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import { realpathSync, mkdtempSync, writeFileSync, readFileSync, existsSync, rmSync, chmodSync, symlinkSync, statSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve, win32 } from "node:path";
import test from "node:test";
import Database from "better-sqlite3";
import { IndexStore } from "../dist/index-store.js";
import { createFakeEmbedder } from "../dist/embeddings.js";
import { cacheDirectory, resolveIndexLocation, rootKey, listCachedIndexes, touchRootMetadata } from "../dist/index-location.js";

function fixture(t) {
  const base = realpathSync.native(mkdtempSync(join(tmpdir(), "ace-location-")));
  const root = join(base, "source");
  mkdirSync(root);
  writeFileSync(join(root, "main.ts"), "export function alpha() { return 1; }\n");
  const old = process.env.ACE_INDEX_DIR;
  process.env.ACE_INDEX_DIR = join(base, "indexes");
  t.after(() => {
    if (old === undefined) delete process.env.ACE_INDEX_DIR;
    else process.env.ACE_INDEX_DIR = old;
    rmSync(base, { recursive: true, force: true });
  });
  return { root, base };
}
function cli(root, ...args) {
  return spawnSync(process.execPath, [resolve("dist/cli.js"), "cache", ...args, "--root", root, "--json", "--quiet"], { encoding: "utf8", env: process.env });
}

test("platform defaults and override precedence are independent of host", t => {
  const { root, base } = fixture(t);
  for (const platform of ["linux", "darwin"]) {
    assert.equal(cacheDirectory({ platform, env: {}, home: "/home/test" }), "/home/test/.cache/ace/indexes");
    assert.equal(cacheDirectory({ platform, env: { XDG_CACHE_HOME: "/cache" }, home: "/home/test" }), "/cache/ace/indexes");
  }
  assert.equal(cacheDirectory({ platform: "win32", env: { LOCALAPPDATA: "C:\\Local", XDG_CACHE_HOME: "/ignored" }, home: "C:\\Users\\test" }), "C:\\Local\\ace\\indexes");
  assert.equal(cacheDirectory({ platform: "win32", env: {}, home: "C:\\Users\\test" }), "C:\\Users\\test\\AppData\\Local\\ace\\indexes");
  const windows = resolveIndexLocation(root, { platform: "win32", env: { LOCALAPPDATA: "C:\\Local" } });
  assert.equal(windows.indexPath, win32.join("C:\\Local", "ace", "indexes", rootKey(root), "index.db"));
  writeFileSync(join(root, ".ace.json"), JSON.stringify({ indexDir: "." }));
  assert.equal(resolveIndexLocation(root, { env: {} }).indexPath, join(root, ".ace-index.db"));
  const override = resolveIndexLocation(root, { env: { ACE_INDEX_DIR: join(base, "override") } });
  assert.equal(override.repoLocal, false);
  assert.equal(override.indexPath, join(base, "override", rootKey(root), "index.db"));
  writeFileSync(join(root, ".ace.json"), JSON.stringify({ indexDir: "other" }));
  assert.throws(() => resolveIndexLocation(root, { env: {} }), /indexDir must be/);
  const invalid = cli(root, "clear");
  assert.equal(invalid.status, 2);
  assert.equal(JSON.parse(invalid.stdout).error.code, "usage");
  writeFileSync(join(root, ".ace.json"), "{broken");
  assert.equal(resolveIndexLocation(root).repoLocal, false);
 });

test("two roots differ and symlink aliases share the canonical index", t => {
  const { root, base } = fixture(t);
  const other = join(base, "other"); mkdirSync(other);
  assert.notEqual(rootKey(root), rootKey(other));
  const alias = join(base, "alias"); symlinkSync(root, alias, "junction");
  assert.equal(rootKey(alias), rootKey(root));
  assert.equal(resolveIndexLocation(alias).indexPath, resolveIndexLocation(root).indexPath);
});

test("repo-local mode and migration preserve linked vectors and skip reindex", async t => {
  const { root } = fixture(t);
  const cache = process.env.ACE_INDEX_DIR;
  delete process.env.ACE_INDEX_DIR;
  writeFileSync(join(root, ".ace.json"), JSON.stringify({ indexDir: "." }));
  let store = new IndexStore(root);
  await store.init(); await store.embedProject(createFakeEmbedder(8));
  assert.equal(store.cachePath, join(root, ".ace-index.db"));
  const status = store.getEmbeddingStatus();
  store.close();
  const db = new Database(join(root, ".ace-index.db"));
  const links = db.prepare("SELECT * FROM symbol_vectors ORDER BY symbolId").all();
  const vectors = db.prepare("SELECT * FROM vector_cache ORDER BY textHash").all();
  assert.ok(links.length);
  db.close();
  process.env.ACE_INDEX_DIR = cache;
  store = new IndexStore(root);
  assert.equal((await store.init()).indexed, 0);
  assert.deepEqual(store.getEmbeddingStatus(), status);
  assert.equal(existsSync(join(root, ".ace-index.db")), false);
  assert.equal(existsSync(join(root, ".ace-index.db-wal")), false);
  assert.equal(existsSync(join(root, ".ace-index.db-shm")), false);
  const migrated = new Database(store.cachePath, { readonly: true });
  assert.deepEqual(migrated.prepare("SELECT * FROM symbol_vectors ORDER BY symbolId").all(), links);
  assert.deepEqual(migrated.prepare("SELECT * FROM vector_cache ORDER BY textHash").all(), vectors);
  migrated.close(); store.close();
});

test("metadata writes at most hourly and list includes WAL bytes", async t => {
  const { root } = fixture(t);
  const store = new IndexStore(root); await store.init();
  const location = resolveIndexLocation(root);
  const metadataPath = join(location.indexPath, "..", "root.json");
  const metadata = JSON.parse(readFileSync(metadataPath, "utf8"));
  const before = statSync(metadataPath).mtimeMs;
  touchRootMetadata(location, Date.parse(metadata.lastUsedAt) + 3599_000);
  assert.equal(statSync(metadataPath).mtimeMs, before);
  const row = listCachedIndexes()[0];
  assert.equal(row.sizeBytes, statSync(store.cachePath).size + statSync(store.cachePath + "-wal").size);
  assert.equal(row.rootExists, true);
  touchRootMetadata(location, Date.parse(metadata.lastUsedAt) + 3600_000);
  const updated = JSON.parse(readFileSync(metadataPath, "utf8"));
  assert.equal(updated.createdAt, metadata.createdAt);
  assert.notEqual(updated.lastUsedAt, metadata.lastUsedAt);
  store.close();
});

test("cache prune respects age, removes missing roots, and clear selects roots", async t => {
  const { root, base } = fixture(t);
  const roots = [root, join(base, "old"), join(base, "missing")];
  for (const source of roots) {
    mkdirSync(source, { recursive: true });
    const store = new IndexStore(source); await store.init(); store.close();
  }
  const oldLocation = resolveIndexLocation(roots[1]);
  const oldMetadataPath = join(oldLocation.indexPath, "..", "root.json");
  const metadata = JSON.parse(readFileSync(oldMetadataPath, "utf8"));
  metadata.lastUsedAt = new Date(Date.now() - 40 * 86400_000).toISOString();
  writeFileSync(oldMetadataPath, JSON.stringify(metadata));
  rmSync(roots[2], { recursive: true });
  const listed = cli(root, "list"); assert.equal(listed.status, 0);
  assert.equal(JSON.parse(listed.stdout).data.indexes.length, 3);
  assert.equal(cli(root, "prune", "--older-than", "bad").status, 2);
  assert.equal(cli(root, "prune", "--older-than", "50d").status, 0);
  assert.equal(listCachedIndexes().length, 2);
  assert.equal(cli(root, "prune").status, 0);
  assert.deepEqual(listCachedIndexes().map(entry => entry.root), [resolveIndexLocation(root).root]);
  const current = spawnSync(process.execPath, [resolve("dist/cli.js"), "cache", "clear", "--json"], { encoding: "utf8", env: { ...process.env, ACE_ROOT: root } });
  assert.equal(current.status, 0);
  assert.equal(listCachedIndexes().length, 0);
  for (const source of roots.slice(0, 2)) { const store = new IndexStore(source); store.close(); }
  const all = spawnSync(process.execPath, [resolve("dist/cli.js"), "cache", "clear", "--all", "--json"], { encoding: "utf8", env: process.env });
  assert.equal(all.status, 0); assert.equal(listCachedIndexes().length, 0);

});

test("cache clear leaves repo-local indexes untouched without inspecting the user cache", t => {
  const { root, base } = fixture(t);
  writeFileSync(join(root, ".ace.json"), '{"indexDir":"."}');
  const env = { ...process.env }; delete env.ACE_INDEX_DIR;
  env.XDG_CACHE_HOME = join(base, "xdg"); env.LOCALAPPDATA = join(base, "local");
  const local = join(root, ".ace-index.db"); writeFileSync(local, "local");
  const result = spawnSync(process.execPath, [resolve("dist/cli.js"), "cache", "clear", "--root", root, "--json"], { env, encoding: "utf8" });
  assert.equal(result.status, 0); assert.equal(readFileSync(local, "utf8"), "local");
});

test("both indexes use cache with a single quiet-aware notice; failed migration retains source", async t => {
  const { root } = fixture(t);
  let store = new IndexStore(root); await store.init(); store.close();
  const legacy = join(root, ".ace-index.db"); writeFileSync(legacy, "sentinel");
  let result = spawnSync(process.execPath, [resolve("dist/cli.js"), "stats", "--root", root, "--json"], { env: process.env, encoding: "utf8" });
  assert.equal(result.status, 0);
  assert.equal((result.stderr.match(/leaving .* untouched/g) ?? []).length, 1);
  assert.equal(readFileSync(legacy, "utf8"), "sentinel");
  result = spawnSync(process.execPath, [resolve("dist/cli.js"), "stats", "--root", root, "--quiet"], { env: process.env, encoding: "utf8" });
  assert.equal(result.stderr, "");
  rmSync(join(resolveIndexLocation(root).indexPath, ".."), { recursive: true });
  store = new IndexStore(root, { quiet: true }); await store.init(); store.close();
  assert.equal(readFileSync(legacy, "utf8"), "sentinel");
  assert.ok(existsSync(resolveIndexLocation(root).indexPath));
});

test("indexing works with a read-only source directory", async t => {
  const { root } = fixture(t);
  chmodSync(root, 0o555);
  try {
    const store = new IndexStore(root);
    try { assert.equal((await store.init()).indexed, 1); assert.equal(existsSync(join(root, ".ace-index.db")), false); }
    finally { store.close(); }
  } finally { chmodSync(root, 0o755); }
});


test("cross-device migration copies before deleting and retains source on copy failure", async t => {
  const { root } = fixture(t);
  let store = new IndexStore(root); await store.init(); await store.embedProject(createFakeEmbedder(8));
  const status = store.getEmbeddingStatus(); store.close();
  const location = resolveIndexLocation(root);
  const legacy = join(root, ".ace-index.db");
  fs.renameSync(location.indexPath, legacy);
  rmSync(join(location.indexPath, ".."), { recursive: true });
  const originalCopy = fs.copyFileSync;
  const renameMock = t.mock.method(fs, "renameSync", () => { throw Object.assign(new Error("different devices"), { code: "EXDEV" }); });
  syncBuiltinESMExports();
  try {
    store = new IndexStore(root); await store.init();
    assert.deepEqual(store.getEmbeddingStatus(), status); store.close();
    assert.equal(existsSync(legacy), false);
    originalCopy(location.indexPath, legacy);
    rmSync(join(location.indexPath, ".."), { recursive: true });
    const originalBytes = readFileSync(legacy);
    const copyMock = t.mock.method(fs, "copyFileSync", () => { throw new Error("copy denied"); });
    syncBuiltinESMExports();
    try {
      store = new IndexStore(root, { quiet: true }); await store.init(); store.close();
      assert.deepEqual(readFileSync(legacy), originalBytes);
      assert.ok(existsSync(location.indexPath));
    } finally { copyMock.mock.restore(); syncBuiltinESMExports(); }
  } finally { renameMock.mock.restore(); syncBuiltinESMExports(); }
});
