import assert from "node:assert/strict";
import test from "node:test";

import {
  macroRulesKey,
  mergeMacroRules,
  parseMacroSpec,
  seedMacroRules,
  stripMacros,
} from "../dist/macros.js";

test("parseMacroSpec understands NAME, NAME(), and NAME(=)", () => {
  assert.deepEqual(parseMacroSpec("CALLBACK"), { name: "CALLBACK", mode: "empty" });
  assert.deepEqual(parseMacroSpec("DECLSPEC_NOTHROW()"), { name: "DECLSPEC_NOTHROW", mode: "empty-call" });
  assert.deepEqual(parseMacroSpec("CPP_11(=)"), { name: "CPP_11", mode: "identity" });
  assert.equal(parseMacroSpec("not a macro"), null);
});

test("seedMacroRules finds empty and identity macros only", () => {
  const rules = seedMacroRules(`
#define EMPTY
#define EMPTY_WITH_COMMENT   // nothing
#define EMPTY_CALL(a, b)
#define CPP_11(x) x
#define NOT_IDENTITY(x) y
#define HAS_BODY 42
#define MULTI(x) \\
  x
#define FN(x) ((x) * 2)
`);
  assert.deepEqual(
    rules.map((rule) => `${rule.name}:${rule.mode}`).sort(),
    ["CPP_11:identity", "EMPTY:empty", "EMPTY_CALL:empty-call", "EMPTY_WITH_COMMENT:empty"]
  );
});

test("stripMacros blanks tokens while preserving line structure", () => {
  const source = [
    "#define CPP_11(x) x",
    "enum Color CPP_11(: Int) { Red };",
    "HRESULT STDMETHODCALLTYPE Foo::bar(int STDMETHODCALLTYPE_NOT);",
    "void f() { NOTHROW(a, (b)) g(); }",
  ].join("\n");

  const rules = [
    { name: "CPP_11", mode: "identity" },
    { name: "STDMETHODCALLTYPE", mode: "empty" },
    { name: "NOTHROW", mode: "empty-call" },
  ];
  const stripped = stripMacros(source, rules);
  const lines = stripped.split("\n");

  assert.equal(lines.length, 4);
  assert.equal(lines[0], "#define CPP_11(x) x", "the #define line itself is untouched");
  assert.equal(lines[1].replace(/\s+/g, " "), "enum Color : Int { Red };");
  assert.equal(lines[2].replace(/\s+/g, " "), "HRESULT Foo::bar(int STDMETHODCALLTYPE_NOT);");
  assert.equal(lines[3].replace(/\s+/g, " "), "void f() { g(); }");
  for (let i = 0; i < lines.length; i++) {
    assert.equal(lines[i].length, source.split("\n")[i].length, `line ${i} keeps its length`);
  }
});

test("mergeMacroRules lets configured rules win and macroRulesKey is stable", () => {
  const merged = mergeMacroRules(
    [{ name: "X", mode: "identity" }],
    [{ name: "X", mode: "empty" }, { name: "A", mode: "empty" }]
  );
  assert.deepEqual(merged, [
    { name: "A", mode: "empty" },
    { name: "X", mode: "identity" },
  ]);
  assert.equal(macroRulesKey(merged), "A,X(=)");
  assert.equal(macroRulesKey([...merged].reverse()), "A,X(=)");
});
