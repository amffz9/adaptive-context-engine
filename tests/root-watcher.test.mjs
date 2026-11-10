import assert from "node:assert/strict";
import { mkdtemp, mkdir, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { RootWatcher } from "../dist/root-watcher.js";

test("a cookie whose event never arrives times out, so the caller falls back to a full check", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "ace-root-watcher-"));
  await mkdir(join(root, ".git"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const watcher = new RootWatcher(root);
  if (!watcher.start()) {
    t.skip("recursive fs.watch is unavailable here");
    return;
  }
  t.after(() => watcher.close());
  // Drop every event, as an overloaded or broken watcher would.
  watcher.record = () => {};
  watcher.takeChanges();

  const start = Date.now();
  assert.equal(await watcher.sync(200), false);
  const elapsed = Date.now() - start;
  assert.ok(elapsed >= 150 && elapsed < 2_000, `sync took ${elapsed}ms`);
  // The cookie was written into .git, never into the indexed tree.
  assert.deepEqual((await readdir(join(root, ".git"))).filter((name) => name.startsWith(".ace-cookie-")).length, 1);
  assert.deepEqual(await readdir(root), [".git"]);
});
