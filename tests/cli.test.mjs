import assert from "node:assert/strict";
import { execFile as execFileCb } from "node:child_process";
import { access, mkdtemp, rm } from "node:fs/promises";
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
