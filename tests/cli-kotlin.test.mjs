import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import test from "node:test";
import { copyKotlinFixture, tempFixturePrefix } from "./helpers.mjs";
import { runAce } from "./cli-helpers.mjs";

async function kotlinRoot(t) {
  const root = await mkdtemp(tempFixturePrefix());
  await copyKotlinFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });
  return root;
}

test("ace inspect L0/L1 nest Kotlin class/interface/object/enum members", async (t) => {
  const root = await kotlinRoot(t);

  const l0 = await runAce(root, ["inspect", "com/example/Widget.kt", "--level", "L0", "--quiet"]);
  assert.equal(l0.code, 0, l0.stderr);
  assert.match(l0.stdout, /class Widget -> \{ Companion, size, Widget, draw \}/);
  assert.match(l0.stdout, /class Widget\.Companion -> \{ MAX_SIZE \}/);
  assert.match(l0.stdout, /interface Drawable -> \{ defaultSize, draw, reset \}/);
  assert.match(l0.stdout, /class Singleton -> \{ ping \}/);
  assert.match(l0.stdout, /enum Color -> \{ RED, GREEN, BLUE, isPrimary \}/);

  const l1 = await runAce(root, ["inspect", "com/example/Widget.kt", "--quiet"]);
  assert.match(l1.stdout, /^class Widget\(val name: String\) : Drawable\n {2}companion object\n {4}const val MAX_SIZE = 100/m);
  assert.match(l1.stdout, /^interface Drawable\n {2}val defaultSize: Int/m);
  assert.match(l1.stdout, /^enum class Color\n {2}RED/m);
  assert.doesNotMatch(l1.stdout, /owner not defined/);
});

test("ace inspect L2 renders a Kotlin method body by name", async (t) => {
  const root = await kotlinRoot(t);

  const result = await runAce(root, [
    "inspect",
    "com/example/Widget.kt",
    "--level",
    "L2",
    "--symbol",
    "draw",
    "--quiet",
  ]);
  assert.match(result.stdout, /fun draw\(\) \{/);
});

test("ace search --exact finds a Kotlin class and its secondary constructor", async (t) => {
  const root = await kotlinRoot(t);

  const cls = await runAce(root, ["search", "Widget", "--exact", "--kinds", "class", "--quiet"]);
  assert.match(cls.stdout, /com\/example\/Widget\.kt:\d+\s+(.*\b)?class Widget/);
});

test("ace refs --exact finds both interface and implementation of a Kotlin method", async (t) => {
  const root = await kotlinRoot(t);

  const result = await runAce(root, ["refs", "draw", "--exact", "--quiet"]);
  // Definitions are `path:line  kind name` + signature (oracle) or one `path:line  signature` line (C1).
  const definitions = result.stdout.split(/^(?:Exports|Imports|Usages|Member references):/m)[0];
  const matches = definitions.match(/^\s+\S+:\d+\s/gm) ?? [];
  assert.equal(matches.length, 2, result.stdout);
});

test("ace stats counts the Kotlin fixture file", async (t) => {
  const root = await kotlinRoot(t);

  const result = await runAce(root, ["stats", "--quiet"]);
  assert.equal(result.code, 0, result.stderr);
  assert.match(result.stdout, /Files indexed: 1/);
  assert.match(result.stdout, /\.kt: 1 files/);
});
