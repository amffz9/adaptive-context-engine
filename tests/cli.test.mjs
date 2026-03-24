import assert from "node:assert/strict";
import { execFile as execFileCb } from "node:child_process";
import { access, mkdir, mkdtemp, rename, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyWebFixture, tempFixturePrefix } from "./helpers.mjs";

const execFile = promisify(execFileCb);
const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const cliPath = resolve(repoRoot, "dist/cli.js");

async function runAce(cwd, args, env = {}) {
  return execFile(process.execPath, [cliPath, ...args], {
    cwd,
    env: { ...process.env, ...env },
  });
}

async function initGitRepo(root) {
  await execFile("git", ["init", "-q"], { cwd: root });
}

test("ace inspect surfaces HTML and SCSS symbols end to end", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const html = await runAce(root, ["inspect", "src/index.html", "--level", "L0"]);
  assert.match(html.stdout, /element #app/);
  assert.match(html.stdout, /component hero-banner/);

  const scss = await runAce(root, ["inspect", "src/styles.scss", "--level", "L1"]);
  assert.match(scss.stdout, /@mixin button-base/);
  assert.match(scss.stdout, /^\.btn$/m);
});

test("ace search finds fixture PHP symbols", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["search", "helper"]);
  assert.match(result.stdout, /api\/index\.php:\d+\s+function helper/);
});

test("ace auto-detects the git root from a subdirectory", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  await initGitRepo(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const cwd = join(root, "src");
  const result = await runAce(cwd, ["inspect", "src/index.html", "--level", "L0"]);

  assert.match(result.stdout, /element #app/);
  await access(join(root, ".ace-index.json"));
  await assert.rejects(access(join(root, "src", ".ace-index.json")));
});

test("ace resolves --root before ACE_ROOT and cwd", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const cwd = join(root, "src");
  const result = await runAce(
    cwd,
    ["inspect", "src/index.html", "--level", "L0", "--root", root],
    { ACE_ROOT: join(root, "api") }
  );

  assert.match(result.stdout, /element #app/);
});

test("ace search drops deleted files from the cached index", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const initial = await runAce(root, ["search", "helper"]);
  assert.match(initial.stdout, /api\/index\.php:\d+\s+function helper/);

  await rename(join(root, "api", "index.php"), join(root, "api", "index.php.bak"));

  const afterDelete = await runAce(root, ["search", "helper"]);
  assert.doesNotMatch(afterDelete.stdout, /api\/index\.php:\d+\s+function helper/);
  assert.match(afterDelete.stdout, /No symbols matching "helper" found\./);

  const afterReload = await runAce(root, ["search", "helper"]);
  assert.match(afterReload.stdout, /No symbols matching "helper" found\./);
});

test("ace ls only returns files within the requested directory", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await mkdir(join(root, "src"));
  await mkdir(join(root, "src-other"));
  await writeFile(join(root, "src", "a.ts"), "export function a() {}\n", "utf-8");
  await writeFile(join(root, "src-other", "b.ts"), "export function b() {}\n", "utf-8");

  const result = await runAce(root, ["ls", "src"]);
  assert.match(result.stdout, /^src\/a\.ts/m);
  assert.doesNotMatch(result.stdout, /^src-other\/b\.ts/m);
});

test("ace refs finds TS re-export references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "foo.ts"), "export function foo() {}\n", "utf-8");
  await writeFile(join(root, "index.ts"), 'export { foo } from "./foo"\n', "utf-8");

  const result = await runAce(root, ["refs", "foo"]);
  assert.match(result.stdout, /Defined in:/);
  assert.match(result.stdout, /foo\.ts:1\s+function foo/);
  assert.match(result.stdout, /Referenced by:/);
  assert.match(result.stdout, /index\.ts:1\s+import from "\.\/foo"/);
});

test("ace refs finds Go import references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "main.go"),
    'package main\nimport "fmt"\nfunc hello() { fmt.Println("x") }\n',
    "utf-8"
  );

  const result = await runAce(root, ["refs", "fmt"]);
  assert.match(result.stdout, /Referenced by:/);
  assert.match(result.stdout, /main\.go:2\s+import from "fmt"/);
});

test("ace refs finds PHP use references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "main.php"),
    "<?php\nuse App\\\\Foo;\nfunction x() {}\n",
    "utf-8"
  );

  const result = await runAce(root, ["refs", "Foo"]);
  assert.match(result.stdout, /Referenced by:/);
  assert.match(result.stdout, /main\.php:2\s+import from "App\\\\Foo"/);
});

test("ace reindex fully rebuilds stale cached symbols", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const filePath = join(root, "builtins.js");
  await writeFile(
    filePath,
    "Array.prototype.sum = function sum() { return 0; };\n",
    "utf-8"
  );

  const staleCache = {
    version: 1,
    projectRoot: root,
    savedAt: Date.now(),
    files: [[filePath, {
      filePath,
      relativePath: "builtins.js",
      fileHash: "stale",
      totalTokens: 0,
      symbols: [],
      imports: [],
      lastIndexed: Date.now() + 60_000,
    }]],
  };

  await writeFile(
    join(root, ".ace-index.json"),
    JSON.stringify(staleCache),
    "utf-8"
  );

  const reindex = await runAce(root, ["reindex"]);
  assert.match(reindex.stdout, /Reindexed 1 files/);

  const inspect = await runAce(root, ["inspect", "builtins.js", "--level", "L0"]);
  assert.match(inspect.stdout, /method sum/);

  const search = await runAce(root, ["search", "sum"]);
  assert.match(search.stdout, /builtins\.js:1\s+method sum/);
});
