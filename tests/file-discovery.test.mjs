import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { glob } from "glob";

import { discoverSourceFiles } from "../dist/file-discovery.js";

const GLOB_IGNORE = [
  "**/node_modules/**",
  "**/dist/**",
  "**/build/**",
  "**/.git/**",
  "**/vendor/**",
  "**/__pycache__/**",
  "**/target/**",
  "**/venv/**",
  "**/.venv/**",
];

const IGNORED_DIRECTORIES = [
  "node_modules",
  "dist",
  "build",
  ".git",
  "vendor",
  "__pycache__",
  "target",
  "venv",
  ".venv",
];

async function currentGlobResults(root, extensions) {
  const patterns = extensions.map((extension) => `**/*.${extension}`);
  return (await glob(patterns, { cwd: root, ignore: GLOB_IGNORE, absolute: true })).sort();
}

test("directory discovery preserves current glob traversal semantics", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "ace-file-discovery-"));
  t.after(async () => rm(root, { recursive: true, force: true }));

  await mkdir(join(root, "src", "nested"), { recursive: true });
  await writeFile(join(root, "src", "main.ts"), "");
  await writeFile(join(root, "src", "nested", "worker.js"), "");
  await writeFile(join(root, "src", "nested", "handler.php"), "");
  await writeFile(join(root, "src", "nested", "notes.md"), "");
  await writeFile(join(root, "src", "UPPER.TS"), "");
  await writeFile(join(root, ".hidden.ts"), "");
  await mkdir(join(root, ".hidden"));
  await writeFile(join(root, ".hidden", "secret.ts"), "");

  // Glob includes matching directories themselves while walking through them.
  await mkdir(join(root, "src", "generated.ts"));
  await writeFile(join(root, "src", "generated.ts", "inside.js"), "");

  for (const ignored of IGNORED_DIRECTORIES) {
    if (ignored === "dist") continue;
    await mkdir(join(root, "src", "nested", ignored), { recursive: true });
    await writeFile(join(root, "src", "nested", ignored, "ignored.ts"), "");
  }
  await mkdir(join(root, "src", "nested", "DiSt"));
  await writeFile(join(root, "src", "nested", "DiSt", "case-sensitive-ignore.ts"), "");

  let symlinksAvailable = true;
  try {
    await symlink(join(root, "src", "main.ts"), join(root, "linked.ts"));
    await symlink(join(root, "src"), join(root, "linked-directory"));
    await symlink(join(root, "missing.ts"), join(root, "broken.ts"));
  } catch (error) {
    if (error?.code !== "EPERM" && error?.code !== "EACCES") throw error;
    symlinksAvailable = false;
  }

  const extensions = ["ts", "js", "php"];
  const expected = await currentGlobResults(root, extensions);
  const actual = await discoverSourceFiles(root, extensions);

  assert.deepEqual(actual, expected);
  assert.deepEqual(await discoverSourceFiles(root, extensions), actual);
  assert.deepEqual(actual, [...actual].sort());
  assert.equal(actual.some((path) => path.includes("/.hidden")), false);
  assert.equal(actual.some((path) => path.endsWith("/linked-directory/main.ts")), false);
  if (symlinksAvailable) {
    assert.equal(actual.some((path) => path.endsWith("/linked.ts")), true);
    assert.equal(actual.some((path) => path.endsWith("/broken.ts")), true);
  }
});

test("directory discovery matches glob for an absent root and empty extensions", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "ace-file-discovery-missing-"));
  await rm(root, { recursive: true, force: true });
  t.after(async () => rm(root, { recursive: true, force: true }));

  assert.deepEqual(await discoverSourceFiles(root, ["ts"]), await currentGlobResults(root, ["ts"]));
  assert.deepEqual(await discoverSourceFiles(root, []), []);
});

test("discovered paths are ordered by code point, not UTF-16 code unit", async () => {
  const root = await mkdtemp(join(tmpdir(), "ace-discovery-order-"));
  try {
    // U+FF21 is one UTF-16 unit above the surrogate range; U+1F600 is a surrogate pair that
    // sorts before it by code unit but after it by code point (and by UTF-8 byte order).
    await writeFile(join(root, "aＡ.ts"), "export const a = 1;\n");
    await writeFile(join(root, "a\u{1F600}.ts"), "export const b = 2;\n");
    await writeFile(join(root, "aB.ts"), "export const c = 3;\n");
    const found = (await discoverSourceFiles(root, ["ts"])).map((p) => p.slice(root.length + 1));
    assert.deepEqual(found, ["aB.ts", "aＡ.ts", "a\u{1F600}.ts"]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
