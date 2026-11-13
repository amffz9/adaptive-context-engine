import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import test from "node:test";
import { copyJavaFixture, tempFixturePrefix } from "./helpers.mjs";
import { runAce } from "./cli-helpers.mjs";

async function javaRoot(t) {
  const root = await mkdtemp(tempFixturePrefix());
  await copyJavaFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });
  return root;
}

test("ace inspect L0/L1 nest Java class/interface/enum/record members", async (t) => {
  const root = await javaRoot(t);

  const l0 = await runAce(root, ["inspect", "com/example/Widget.java", "--level", "L0", "--quiet"]);
  assert.equal(l0.code, 0, l0.stderr);
  assert.match(l0.stdout, /class Widget -> \{ MAX_SIZE, name, Widget, draw, getName, Inner \}/);
  assert.match(l0.stdout, /interface Drawable -> \{ DEFAULT_SIZE, draw, reset \}/);
  assert.match(l0.stdout, /enum Color -> \{ RED, GREEN, BLUE, fromName \}/);

  const l1 = await runAce(root, ["inspect", "com/example/Widget.java", "--quiet"]);
  assert.match(l1.stdout, /^public class Widget implements Drawable\n {2}public static final int MAX_SIZE = 100/m);
  assert.match(l1.stdout, /^interface Drawable\n {2}int DEFAULT_SIZE = 10/m);
  assert.match(l1.stdout, /^enum Color\n {2}RED/m);
  assert.doesNotMatch(l1.stdout, /owner not defined/);
});

test("ace inspect L2 renders a Java method body by bare or qualified name", async (t) => {
  const root = await javaRoot(t);

  const result = await runAce(root, [
    "inspect",
    "com/example/Widget.java",
    "--level",
    "L2",
    "--symbol",
    "draw",
    "--quiet",
  ]);
  assert.match(result.stdout, /public void draw\(\) \{/);
});

test("ace search --exact finds a Java class and constructor", async (t) => {
  const root = await javaRoot(t);

  const result = await runAce(root, ["search", "Widget", "--exact", "--kinds", "class", "--quiet"]);
  assert.match(result.stdout, /com\/example\/Widget\.java:\d+\s+(.*\b)?class Widget/);
});

test("ace refs --exact finds both interface and implementation of a Java method", async (t) => {
  const root = await javaRoot(t);

  const result = await runAce(root, ["refs", "draw", "--exact", "--quiet"]);
  assert.match(result.stdout, /com\/example\/Widget\.java:\d+\s+(method draw|.*\bdraw\()/);
  // Definitions are `path:line  kind name` + signature (oracle) or one `path:line  signature` line (C1).
  const definitions = result.stdout.split(/^(?:Exports|Imports|Usages|Member references):/m)[0];
  const matches = definitions.match(/^\s+\S+:\d+\s/gm) ?? [];
  assert.equal(matches.length, 2, result.stdout);
});

test("ace stats counts the Java fixture file", async (t) => {
  const root = await javaRoot(t);

  const result = await runAce(root, ["stats", "--quiet"]);
  assert.equal(result.code, 0, result.stderr);
  assert.match(result.stdout, /Files indexed: 1/);
  assert.match(result.stdout, /\.java: 1 files/);
});
