import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";

function usageNames(result) {
  return result.references
    .filter((reference) => reference.kind === "usage")
    .map((reference) => reference.name);
}

test("language declaration identifiers are not emitted as usages", async () => {
  const cases = [
    {
      file: "x.rs",
      source: "mod net { pub struct Conn; pub fn ping() { helper(); } }",
      forbidden: ["net", "Conn", "ping"],
      required: "helper",
    },
    {
      file: "x.cs",
      source: "namespace A { class Box<T> { void Open(){ Helper(); } } }",
      forbidden: ["A", "T", "Open"],
      required: "Helper",
    },
    {
      file: "x.java",
      source: "package p; class Box<T> { void open(){ helper(); } }",
      forbidden: ["p", "T", "open"],
      required: "helper",
    },
    {
      file: "x.go",
      source: "package p\nfunc Run(){ helper() }",
      forbidden: ["p", "Run"],
      required: "helper",
    },
  ];

  for (const { file, source, forbidden, required } of cases) {
    const result = await parseFile(source, file);
    assert.ok(result, file);
    const names = usageNames(result);
    assert.ok(names.includes(required), `${file} should retain the real call to ${required}`);
    for (const name of forbidden) {
      assert.ok(!names.includes(name), `${file} emitted declaration ${name} as a usage`);
    }
  }
});

test("CSS selectors and SCSS mixin declarations stay symbols without false usages", async () => {
  const css = await parseFile(".card { color: red; }", "x.css");
  assert.ok(css.symbols.some((symbol) => symbol.name === ".card"));
  assert.ok(!usageNames(css).includes("card"));

  const scss = await parseFile(
    "@mixin tone { color:red; }\n.card { @include tone; }",
    "x.scss"
  );
  assert.ok(scss.symbols.some((symbol) => symbol.name === "tone"));
  assert.deepEqual(
    scss.references
      .filter((reference) => reference.kind === "usage" && reference.name === "tone")
      .map(({ line, column }) => ({ line, column })),
    [{ line: 2, column: 18 }]
  );
});

test("enum, record, trait, and SCSS function names stay declarations", async () => {
  const rust = await parseFile(
    "trait T { type Item; fn go(x: Input); } enum E { Red, Blue(i32), Named { x: Other } }",
    "x.rs"
  );
  const java = await parseFile("record R(Input x) {} enum E { Red, Blue; }", "x.java");
  const csharp = await parseFile("record R(Input X); enum E { Red, Blue }", "x.cs");
  for (const [result, forbidden] of [
    [rust, ["T", "Item", "go", "E", "Red", "Blue", "Named", "x"]],
    [java, ["R", "x", "E", "Red", "Blue"]],
    [csharp, ["R", "X", "E", "Red", "Blue"]],
  ]) {
    const names = usageNames(result);
    for (const name of forbidden) assert.ok(!names.includes(name), `false declaration usage ${name}`);
    assert.ok(names.includes("Input"));
  }

  const scss = await parseFile(
    "@function tone($x) { @return $x; }\n.card { color: tone(1); }\n.#{$name}-#{tone(2)} {}",
    "x.scss"
  );
  assert.deepEqual(
    scss.references
      .filter((reference) => reference.kind === "usage" && reference.name === "tone")
      .map(({ line }) => line),
    [2, 3]
  );
});

test("field and parameter names are skipped while their type and body siblings remain usages", async () => {
  const cases = [
    ["x.rs", "struct W { field: Other } fn f(x: Input){ body(); }", ["field", "x"], ["Other", "Input", "body"]],
    ["x.java", "class W { Other field; void f(Input x){ body(); } }", ["field", "x"], ["Other", "Input", "body"]],
    ["x.cs", "class W { Other field; void F(Input x){ Body(); } }", ["field", "x"], ["Other", "Input", "Body"]],
    ["x.go", "package p\ntype W struct { Value Other }\nfunc f(x Input){ body() }", ["Value", "x"], ["Other", "Input", "body"]],
  ];
  for (const [file, source, forbidden, required] of cases) {
    const result = await parseFile(source, file);
    const names = usageNames(result);
    for (const name of forbidden) assert.ok(!names.includes(name), `${file} emitted field/parameter ${name}`);
    for (const name of required) assert.ok(names.includes(name), `${file} dropped type/body usage ${name}`);
  }
});

test("Java imports expose normalized names and import references", async () => {
  const result = await parseFile(
    [
      "package example;",
      "import java.util.List;",
      "import static java.util.Collections.emptyList;",
      "import java.util.*;",
      "class Box { List<String> values = emptyList(); }",
      "",
    ].join("\n"),
    "Box.java"
  );

  assert.deepEqual(
    result.imports.map(({ source, names }) => ({ source, names })),
    [
      { source: "java.util.List", names: ["List"] },
      { source: "java.util.Collections.emptyList", names: ["emptyList"] },
      { source: "java.util", names: ["*"] },
    ]
  );
  assert.deepEqual(
    result.references
      .filter((reference) => reference.kind === "import")
      .map(({ name, source }) => ({ name, source })),
    [
      { name: "List", source: "java.util.List" },
      { name: "emptyList", source: "java.util.Collections.emptyList" },
      { name: "*", source: "java.util" },
    ]
  );
  assert.ok(usageNames(result).includes("emptyList"));
});

test("Python imports expose individual remote and local lookup names", async () => {
  const result = await parseFile(
    [
      "import alpha, beta as local",
      "from pkg import one, two as alias",
      "from .relative import item",
      "from allmod import *",
      "",
    ].join("\n"),
    "x.py"
  );

  assert.deepEqual(
    result.imports.map(({ source, names }) => ({ source, names })),
    [
      { source: "alpha", names: ["alpha"] },
      { source: "beta", names: ["beta", "local"] },
      { source: "pkg", names: ["one", "two", "alias"] },
      { source: ".relative", names: ["item"] },
      { source: "allmod", names: ["*"] },
    ]
  );
  assert.deepEqual(
    result.references
      .filter((reference) => reference.kind === "import")
      .map((reference) => reference.name),
    ["alpha", "beta", "local", "one", "two", "alias", "item", "*"]
  );
});

test("PHP aliased and grouped use clauses expose individual bindings", async () => {
  const lines = [
      "<?php",
      "use Vendor\\Thing as Local;",
      "use Vendor\\{Other, More as LocalMore};",
      "use function Vendor\\Fns\\doThing;",
      "use const Vendor\\Flags\\READY;",
      "Local::run();",
      "doThing();",
      "",
    ];
  const result = await parseFile(lines.join("\n"), "x.php");

  assert.deepEqual(
    result.imports.map(({ source, names }) => ({ source, names })),
    [
      { source: "Vendor\\Thing", names: ["Thing", "Local"] },
      { source: "Vendor\\Other", names: ["Other"] },
      { source: "Vendor\\More", names: ["More", "LocalMore"] },
      { source: "Vendor\\Fns\\doThing", names: ["doThing"] },
      { source: "Vendor\\Flags\\READY", names: ["READY"] },
    ]
  );
  assert.deepEqual(
    result.imports.flatMap((entry) => entry.bindings ?? []).map((binding) => ({
      importedName: binding.importedName,
      line: binding.line,
      column: binding.column,
      localName: binding.localName,
      localColumn: binding.localColumn,
    })),
    [
      { importedName: "Thing", line: 2, column: lines[1].indexOf("Thing") + 1, localName: "Local", localColumn: lines[1].indexOf("Local") + 1 },
      { importedName: "Other", line: 3, column: lines[2].indexOf("Other") + 1, localName: "Other", localColumn: undefined },
      { importedName: "More", line: 3, column: lines[2].indexOf("More") + 1, localName: "LocalMore", localColumn: lines[2].indexOf("LocalMore") + 1 },
      { importedName: "doThing", line: 4, column: lines[3].indexOf("doThing") + 1, localName: "doThing", localColumn: undefined },
      { importedName: "READY", line: 5, column: lines[4].indexOf("READY") + 1, localName: "READY", localColumn: undefined },
    ]
  );
  assert.deepEqual(
    result.references
      .filter((reference) => reference.kind === "import")
      .map((reference) => reference.name),
    ["Thing", "Local", "Other", "More", "LocalMore", "doThing", "READY"]
  );
  assert.ok(usageNames(result).includes("doThing"));
});

test("Go grouped imports preserve inferred and explicit lookup names", async () => {
  const result = await parseFile(
    [
      "package p",
      "import (",
      '  "fmt"',
      '  alias "example/pkg"',
      '  _ "example/side"',
      '  . "example/dot"',
      ")",
      "",
    ].join("\n"),
    "x.go"
  );
  assert.deepEqual(
    result.imports.map(({ source, names }) => ({ source, names })),
    [
      { source: "fmt", names: ["fmt"] },
      { source: "example/pkg", names: ["alias"] },
      { source: "example/side", names: ["_"] },
      { source: "example/dot", names: ["."] },
    ]
  );
  assert.deepEqual(
    result.references
      .filter((reference) => reference.kind === "import")
      .map(({ name, line, column }) => ({ name, line, column })),
    [
      { name: "fmt", line: 3, column: 4 },
      { name: "alias", line: 4, column: 3 },
      { name: "_", line: 5, column: 3 },
      { name: ".", line: 6, column: 3 },
    ]
  );
});

test("Unicode declaration text does not shift lexical reference columns", async () => {
  const source = "class Ω { void open(){ helper(); } }";
  const result = await parseFile(source, "Unicode.java");
  const helper = result.references.find(
    (reference) => reference.kind === "usage" && reference.name === "helper"
  );
  assert.deepEqual(
    { line: helper?.line, column: helper?.column },
    { line: 1, column: source.indexOf("helper") + 1 }
  );
  assert.ok(!usageNames(result).includes("Ω"));
});
