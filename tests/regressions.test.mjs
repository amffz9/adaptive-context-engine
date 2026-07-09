import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, utimes, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { tempFixturePrefix } from "./helpers.mjs";
import { runAce } from "./cli-helpers.mjs";

// Regression tests for a batch of bug fixes:
//   1. Flag parsing: boolean flags never consume the next token; value flags
//      accept "--flag value" or "--flag=value"; missing/unknown flags error out.
//   2. Stale-mtime reindex: files whose content changed but whose mtime was set
//      into the past are now re-parsed.
//   3. Level validation accepts lowercase and rejects out-of-range levels.
//   4. Kinds validation lists valid kinds on error.
//   5. Search coverage: a lone signature-token hit no longer satisfies a
//      multi-token query.
//   6. Inspect error codes: not_found vs unsupported.

test("ace ls --tree <dir> scopes output to <dir> even with the boolean flag first", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await mkdir(join(root, "src", "nested"), { recursive: true });
  await mkdir(join(root, "other"), { recursive: true });
  await writeFile(join(root, "src", "a.ts"), "export function a() {}\n", "utf-8");
  await writeFile(join(root, "src", "nested", "b.ts"), "export function b() {}\n", "utf-8");
  await writeFile(join(root, "other", "c.ts"), "export function c() {}\n", "utf-8");

  const result = await runAce(root, ["ls", "--tree", "src"]);
  assert.equal(result.code, 0);
  assert.match(result.stdout, /a\.ts/);
  assert.match(result.stdout, /nested\//);
  assert.match(result.stdout, /b\.ts/);
  assert.doesNotMatch(result.stdout, /c\.ts/);
  assert.doesNotMatch(result.stdout, /^other/m);
});

test("ace search --exact <name> treats <name> as the query, not a value for --exact", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.ts"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["search", "--exact", "mount"]);
  assert.equal(result.code, 0);
  assert.match(result.stdout, /widget\.ts:\d+/);
  assert.match(result.stdout, /function mount/);
});

test("value flags accept --flag=value syntax", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.ts"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["inspect", "widget.ts", "--level=L0"]);
  assert.equal(result.code, 0);
  assert.match(result.stdout, /function mount/);
});

test("a value flag with no value (end of args) exits 2 with Missing value message", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["search", "foo", "--kinds"]);
  assert.equal(result.code, 2);
  assert.match(result.stdout + result.stderr, /Missing value for --kinds/);
});

test("a value flag followed by another flag exits 2 with Missing value message", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["search", "foo", "--kinds", "--json"]);
  assert.equal(result.code, 2);
  assert.match(result.stdout + result.stderr, /Missing value for --kinds/);
});

test("unknown flags exit 2 with Unknown flag message", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["search", "foo", "--bogus"]);
  assert.equal(result.code, 2);
  assert.match(result.stdout + result.stderr, /Unknown flag: --bogus/);
});

test("unknown flags with --json still emit a valid JSON error envelope on stdout", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["search", "foo", "--bogus", "--json"]);
  assert.equal(result.code, 2);
  const parsed = JSON.parse(result.stdout);
  assert.equal(parsed.ok, false);
  assert.equal(parsed.error.code, "usage");
  assert.match(parsed.error.message, /Unknown flag: --bogus/);
});

test("--tree=false behaves as if --tree was absent", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await mkdir(join(root, "src"), { recursive: true });
  await writeFile(join(root, "src", "a.ts"), "export function a() {}\n", "utf-8");

  const treeFalse = await runAce(root, ["ls", "src", "--tree=false"]);
  const flat = await runAce(root, ["ls", "src"]);
  assert.equal(treeFalse.code, 0);
  assert.equal(treeFalse.stdout, flat.stdout);
});

test("stale mtime reindex: content change with a backdated mtime is still picked up", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const filePath = join(root, "widget.ts");
  await writeFile(filePath, "export function alphaOriginal() {}\n", "utf-8");

  // First run indexes the file.
  const initial = await runAce(root, ["search", "alphaOriginal"]);
  assert.match(initial.stdout, /function alphaOriginal/);

  // Modify content and set mtime into the past so a naive mtime-only check
  // would consider the file unchanged.
  await writeFile(filePath, "export function alphaRenamed() {}\n", "utf-8");
  const past = new Date("2020-01-01T00:00:00Z");
  await utimes(filePath, past, past);

  const renamed = await runAce(root, ["search", "alphaRenamed"]);
  assert.equal(renamed.code, 0);
  assert.match(renamed.stdout, /function alphaRenamed/);
});

test("--level l0 (lowercase) works and returns L0 output", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.ts"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["inspect", "widget.ts", "--level", "l0"]);
  assert.equal(result.code, 0);
  assert.match(result.stdout, /function mount/);
});

test("--level L9 exits 2 with a usage error mentioning L0-L3", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.ts"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["inspect", "widget.ts", "--level", "L9"]);
  assert.equal(result.code, 2);
  const output = result.stdout + result.stderr;
  assert.match(output, /L0/);
  assert.match(output, /L3/);
});

test("--kinds funtcion exits 2 and lists valid kinds", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "widget.ts"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["search", "mount", "--kinds", "funtcion"]);
  assert.equal(result.code, 2);
  const output = result.stdout + result.stderr;
  assert.match(output, /function, class, method/);
});

test("search coverage: a lone signature-token hit no longer satisfies a two-token query", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "widget.ts"),
    "export function alphaOne() {}\nexport function alphaFinal() {}\n",
    "utf-8"
  );

  const missing = await runAce(root, ["search", "alphaTwo"]);
  assert.equal(missing.code, 3);
  assert.doesNotMatch(missing.stdout, /alphaOne|alphaFinal/);

  const found = await runAce(root, ["search", "alphaOne"]);
  assert.equal(found.code, 0);
  assert.match(found.stdout, /function alphaOne/);
});

test("ace inspect on a missing file exits 3 with error code not_found", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["inspect", "does-not-exist.ts", "--json"]);
  assert.equal(result.code, 3);
  const parsed = JSON.parse(result.stdout);
  assert.equal(parsed.ok, false);
  assert.equal(parsed.error.code, "not_found");
});

test("ace inspect on an unsupported file extension exits 3 with error code unsupported", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "notes.txt"), "just some text\n", "utf-8");

  const result = await runAce(root, ["inspect", "notes.txt", "--json"]);
  assert.equal(result.code, 3);
  const parsed = JSON.parse(result.stdout);
  assert.equal(parsed.ok, false);
  assert.equal(parsed.error.code, "unsupported");
});
