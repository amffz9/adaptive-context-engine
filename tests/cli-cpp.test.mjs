import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import test from "node:test";
import { copyCppFixture, tempFixturePrefix } from "./helpers.mjs";
import { runAce } from "./cli-helpers.mjs";

async function cppRoot(t) {
  const root = await mkdtemp(tempFixturePrefix());
  await copyCppFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });
  return root;
}

test("ace inspect L0/L1 nest C++ members under namespaced owners", async (t) => {
  const root = await cppRoot(t);

  const l0 = await runAce(root, ["inspect", "widget.h", "--level", "L0", "--quiet"]);
  assert.equal(l0.code, 0, l0.stderr);
  assert.match(l0.stdout, /class ui::Widget -> \{ .*draw.*m_callback \}/);
  assert.match(l0.stdout, /struct Widget::Bounds -> \{ x, y, w, h \}/);
  assert.match(l0.stdout, /enum Color -> \{ Red, Green, Blue \}/);
  assert.match(l0.stdout, /macro MAX_WIDGETS/);
  assert.doesNotMatch(l0.stdout, /owner not defined/);
  assert.doesNotMatch(l0.stdout, /prototype/);

  const l1 = await runAce(root, ["inspect", "widget.h", "--quiet"]);
  assert.match(l1.stdout, /^namespace ui\n  class Widget : public Base\n    Widget\(\)/m);
  assert.match(l1.stdout, /^    struct Bounds\n      int x\n      int y/m);
  assert.doesNotMatch(l1.stdout, /owner not defined/);
});

test("ace inspect --symbol matches the bare name of a qualified C++ definition", async (t) => {
  const root = await cppRoot(t);

  const bare = await runAce(root, ["inspect", "widget.cpp", "--level", "L2", "--symbol", "draw", "--quiet"]);
  assert.match(bare.stdout, /\/\/ function Widget::draw L\d+-\d+/);
  assert.match(bare.stdout, /void Widget::draw\(Renderer& r\) const \{/);

  const qualified = await runAce(root, ["inspect", "widget.cpp", "--level", "L2", "--symbol", "Widget::draw", "--quiet"]);
  assert.match(qualified.stdout, /void Widget::draw\(Renderer& r\) const \{/);
});

test("ace refs --exact links C++ declarations to out-of-line definitions without self-usages", async (t) => {
  const root = await cppRoot(t);

  const result = await runAce(root, ["refs", "draw", "--exact", "--quiet"]);
  // Deviation C1 prints one `file:line  signature` line per definition (no kind word).
  assert.match(result.stdout, /widget\.cpp:\d+\s+(function Widget::draw|.*\bWidget::draw\()/);
  assert.match(result.stdout, /widget\.h:\d+\s+(method draw|.*\bdraw\()/);
  assert.doesNotMatch(result.stdout, /used in Widget::draw/);
  assert.match(result.stdout, /Member references:/);
  assert.match(result.stdout, /widget\.cpp:\d+\s+member draw used in fileLocal/);

  const typeUsage = await runAce(root, ["refs", "Widget", "--exact", "--quiet"]);
  assert.match(typeUsage.stdout, /usage Widget used in fileLocal/);
});

test("ace search --exact does not report C++ forward declarations", async (t) => {
  const root = await cppRoot(t);

  const result = await runAce(root, ["search", "Widget", "--exact", "--kinds", "class", "--quiet"]);
  const classLines = result.stdout.split("\n").filter((line) => /^\S+:\d+\s+.*\bclass Widget\b/.test(line));
  assert.equal(classLines.length, 1, result.stdout);
  assert.match(classLines[0], /widget\.h:\d+/);

  const forward = await runAce(root, ["search", "Renderer", "--exact", "--quiet"]);
  assert.doesNotMatch(forward.stdout, /class Renderer/);
});

test("ace accepts global flags before the command", async (t) => {
  const root = await cppRoot(t);

  const result = await runAce(root, ["--quiet", "--root", root, "stats"]);
  assert.equal(result.code, 0, result.stderr);
  assert.match(result.stdout, /Files indexed: 2/);
});

test("ace strips macros from .ace.json and auto-seeded #defines, and reindexes when the list changes", async (t) => {
  const root = await cppRoot(t);
  const { writeFile } = await import("node:fs/promises");
  const { join } = await import("node:path");

  await writeFile(
    join(root, "player.h"),
    [
      "#define Cpp11(x) x",
      "enum class Mode Cpp11(: int) { Off, On };",
      "class Player { public: long ApiCall Query(int x); };",
      "",
    ].join("\n"),
    "utf-8"
  );

  // Seeded identity macro works without config; ApiCall is unknown (not ALL_CAPS).
  const before = await runAce(root, ["inspect", "player.h", "--level", "L0", "--quiet"]);
  assert.match(before.stdout, /enum Mode -> \{ Off, On \}/);
  assert.doesNotMatch(before.stdout, /method Query/);

  await writeFile(join(root, ".ace.json"), JSON.stringify({ ignoreMacros: ["ApiCall"] }), "utf-8");

  const after = await runAce(root, ["inspect", "player.h", "--level", "L0", "--quiet"]);
  assert.match(after.stdout, /class Player -> \{ Query \}/, after.stdout);

  const bad = await runAce(root, ["inspect", "player.h", "--quiet"], {});
  assert.equal(bad.code, 0);
});

test("changing an auto-seeded macro invalidates dependent cached files", async (t) => {
  const root = await cppRoot(t);
  const { writeFile } = await import("node:fs/promises");
  const { join } = await import("node:path");

  const macroPath = join(root, "compat.h");
  await writeFile(macroPath, "#define Cpp11(x) x\n", "utf-8");
  await writeFile(
    join(root, "consumer.h"),
    "enum class Other Cpp11(: int) { A, B };\n",
    "utf-8"
  );

  const before = await runAce(root, ["search", "Other", "--exact", "--kinds", "enum", "--quiet"]);
  assert.equal(before.code, 0, before.stderr);
  assert.match(before.stdout, /enum (class )?Other/);

  // This body is no longer an empty/identity compatibility macro. The macro
  // snapshot must change and force consumer.h to be reparsed without stripping.
  await writeFile(macroPath, "#define Cpp11(x) int x\n", "utf-8");
  const after = await runAce(root, [
    "search",
    "Other",
    "--exact",
    "--kinds",
    "enum",
    "--json",
    "--quiet",
  ]);
  assert.equal(after.code, 4, after.stderr);
  assert.equal(JSON.parse(after.stdout).error.code, "no_match");
});
