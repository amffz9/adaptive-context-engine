import { test } from "node:test";
import assert from "node:assert/strict";
import { compareCodePoints } from "../dist/util.js";

const sorted = (values) => [...values].sort(compareCodePoints);

test("compareCodePoints orders by code point, not locale", () => {
  // Locale order would put "a" before "B"; code point order puts upper case first.
  assert.deepEqual(sorted(["b", "B", "a", "A"]), ["A", "B", "a", "b"]);
  // Punctuation and digits keep their ASCII positions.
  assert.deepEqual(sorted(["a_b", "a-b", "a.b", "a1"]), ["a-b", "a.b", "a1", "a_b"]);
});

test("compareCodePoints treats a prefix as smaller and equal strings as equal", () => {
  assert.equal(compareCodePoints("src", "src/a.ts"), -1);
  assert.equal(compareCodePoints("src/a.ts", "src"), 1);
  assert.equal(compareCodePoints("same", "same"), 0);
  assert.equal(compareCodePoints("", "a"), -1);
});

test("compareCodePoints puts astral characters after the whole basic plane", () => {
  const astral = "\u{1F600}"; // surrogate pair D83D DE00
  const highBmp = "Ａ"; // U+FF21, above the surrogate range in UTF-16 order
  // Plain `<` would say the surrogate pair sorts first; code points say it sorts last.
  assert.ok(astral < highBmp);
  assert.equal(compareCodePoints(astral, highBmp), 1);
  assert.equal(compareCodePoints(highBmp, astral), -1);
  // Two astral characters compare by code point.
  assert.equal(compareCodePoints("\u{1F600}", "\u{1F601}"), -1);
  // Astral against a BMP character below the surrogate range.
  assert.equal(compareCodePoints("\u{10000}", "z"), 1);
});

test("compareCodePoints agrees with UTF-8 byte order on valid strings", () => {
  const samples = ["a", "B", "é", "z\u{1F600}", "zＡ", "日本", "src/Ünï.ts", "src/a.ts", ""];
  const byBytes = [...samples].sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  assert.deepEqual(sorted(samples), byBytes);
});
