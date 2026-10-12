import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";

test("parseFile extracts import and usage references", async () => {
  const result = await parseFile(
    [
      'import { helper } from "./helper";',
      "export function main() {",
      "  return helper();",
      "}",
      "",
    ].join("\n"),
    "main.js"
  );

  assert.ok(result);
  assert.ok(
    result.references.some((reference) =>
      reference.kind === "import" &&
      reference.name.includes("helper") &&
      reference.source === "./helper"
    )
  );
  assert.ok(
    result.references.some((reference) =>
      reference.kind === "usage" &&
      reference.name === "helper" &&
      reference.contextSymbol === "main"
    )
  );
});

test("parseFile extracts re-export references", async () => {
  const result = await parseFile('export { foo } from "./foo";\n', "index.js");

  assert.ok(result);
  assert.ok(
    result.references.some((reference) =>
      reference.kind === "export" &&
      reference.name === "foo" &&
      reference.source === "./foo"
    )
  );
});

async function refs(source, file) {
  const result = await parseFile(source, file);
  assert.ok(result, `parse failed for ${file}`);
  return result.references;
}

const has = (list, kind, name) =>
  list.some((reference) => reference.kind === kind && reference.name === name);

test("member access call sites are recorded as member references", async () => {
  const cases = [
    ["a.b();\n", "x.js", "b"],
    ["class W { draw() {} go() { this.draw(); } }\n", "x.ts", "draw"],
    ["void f(Widget* p) { p->draw(); }\n", "x.cpp", "draw"],
    ["void f() { Foo::bar(); }\n", "x.cpp", "bar"],
    ["fn f(x: Vec<u8>) { x.len(); }\n", "x.rs", "len"],
    ["class W:\n    def go(self):\n        self.draw()\n", "x.py", "draw"],
    ["class A { void M() { obj.Draw(); } }\n", "x.cs", "Draw"],
    ["package m\nfunc f() { pkg.Fn() }\n", "x.go", "Fn"],
    ["<?php $this->draw();\n", "x.php", "draw"],
    ["<?php Foo::bar();\n", "x.php", "bar"],
  ];
  for (const [source, file, name] of cases) {
    const list = await refs(source, file);
    assert.ok(has(list, "member", name), `${file}: expected member ref ${name}`);
    assert.ok(!has(list, "usage", name), `${file}: ${name} must not also be a usage`);
  }
});

test("member references carry the enclosing symbol as context", async () => {
  const list = await refs("function go() { a.b(); }\n", "x.js");
  const member = list.find((reference) => reference.kind === "member" && reference.name === "b");
  assert.ok(member);
  assert.equal(member.contextSymbol, "go");
});

test("C++ scope of a qualified call remains a plain usage", async () => {
  const list = await refs("void f() { Foo::bar(); }\n", "x.cpp");
  assert.ok(has(list, "usage", "Foo"));
  assert.ok(!has(list, "member", "Foo"));
});

test("bare identifiers are still plain usages, not members", async () => {
  const list = await refs("function go() { return helper(x); }\n", "x.js");
  assert.ok(has(list, "usage", "helper"));
  assert.ok(has(list, "usage", "x"));
  assert.ok(!list.some((reference) => reference.kind === "member"));
});

test("a C++ out-of-line definition does not reference its own name", async () => {
  const list = await refs("void Widget::draw() {}\n", "x.cpp");
  assert.ok(!has(list, "member", "draw"));
  assert.ok(!has(list, "usage", "draw"));
  assert.ok(!has(list, "usage", "Widget"));
});

test("prototype is never recorded as a reference", async () => {
  const list = await refs("Widget.prototype.draw = function () {};\n", "x.js");
  assert.ok(!list.some((reference) => reference.name === "prototype"));
  assert.ok(has(list, "member", "draw"));
  assert.ok(has(list, "usage", "Widget"));
});

test("PHP global calls are recorded without definition or qualified-name duplicates", async () => {
  const list = await refs(
    [
      "before html",
      "<?php",
      "function localHelper() {}",
      "localHelper();",
      "Vendor\\formatValue();",
      "\\GlobalFns\\formatValue();",
      "?>",
      "<?= templateHelper() ?>",
    ].join("\n"),
    "view.phtml"
  );

  assert.deepEqual(
    list
      .filter((reference) => reference.kind === "usage")
      .map(({ name, line, column }) => ({ name, line, column })),
    [
      { name: "localHelper", line: 4, column: 1 },
      { name: "Vendor\\formatValue", line: 5, column: 1 },
      { name: "\\GlobalFns\\formatValue", line: 6, column: 1 },
      { name: "templateHelper", line: 8, column: 5 },
    ]
  );
  assert.equal(list.filter((reference) => reference.name === "localHelper").length, 1);
  assert.ok(!list.some((reference) => ["Vendor", "GlobalFns", "formatValue"].includes(reference.name)));
});

test("JavaScript imports expose structured imported and local bindings", async () => {
  const result = await parseFile(
    [
      'import defaultThing, { probeTarget as aliased, other } from "./definition.js";',
      'import * as helpers from "./helpers.js";',
      'import "./setup.js";',
      'export { sourceName as publicName, stable } from "./source.js";',
    ].join("\n"),
    "calls.js"
  );
  assert.ok(result);

  assert.deepEqual(result.imports, [
    {
      source: "./definition.js",
      names: ["default", "defaultThing", "probeTarget", "aliased", "other"],
      line: 1,
      bindings: [
        { importedName: "default", localName: "defaultThing", line: 1, column: 8, kind: "default" },
        {
          importedName: "probeTarget",
          localName: "aliased",
          line: 1,
          column: 24,
          localLine: 1,
          localColumn: 39,
          kind: "named",
        },
        { importedName: "other", localName: "other", line: 1, column: 48, kind: "named" },
      ],
    },
    {
      source: "./helpers.js",
      names: ["*", "helpers"],
      line: 2,
      bindings: [
        { importedName: "*", localName: "helpers", line: 2, column: 13, kind: "namespace" },
      ],
    },
    {
      source: "./setup.js",
      names: ["*"],
      line: 3,
      bindings: [
        { importedName: "*", localName: "*", line: 3, column: 1, kind: "side-effect" },
      ],
    },
    {
      source: "./source.js",
      names: ["sourceName", "publicName", "stable"],
      line: 4,
      bindings: [
        {
          importedName: "sourceName",
          localName: "publicName",
          line: 4,
          column: 10,
          localLine: 4,
          localColumn: 24,
          kind: "named",
        },
        { importedName: "stable", localName: "stable", line: 4, column: 36, kind: "named" },
      ],
    },
  ]);

  for (const name of ["probeTarget", "aliased", "other"]) {
    assert.ok(has(result.references, "import", name), `missing import reference ${name}`);
  }
  assert.deepEqual(
    result.references
      .filter((reference) => reference.kind === "import" && ["probeTarget", "aliased"].includes(reference.name))
      .map(({ name, line, column }) => ({ name, line, column })),
    [
      { name: "probeTarget", line: 1, column: 24 },
      { name: "aliased", line: 1, column: 39 },
    ]
  );
  assert.equal(
    result.references.filter((reference) => reference.kind === "import" && reference.name === "other").length,
    1
  );
  for (const name of ["sourceName", "publicName", "stable"]) {
    assert.ok(has(result.references, "export", name), `missing re-export reference ${name}`);
  }
});

test("TypeScript type imports retain binding kind and aliases", async () => {
  const result = await parseFile(
    [
      'import type { Remote as Local, Shared } from "./types.js";',
      'import { type Inline, runtime } from "./mixed.js";',
    ].join("\n"),
    "types.ts"
  );
  assert.ok(result);
  assert.deepEqual(
    result.imports.flatMap((entry) => entry.bindings ?? []),
    [
      { importedName: "Remote", localName: "Local", line: 1, column: 15, localLine: 1, localColumn: 25, kind: "named", typeOnly: true },
      { importedName: "Shared", localName: "Shared", line: 1, column: 32, kind: "named", typeOnly: true },
      { importedName: "Inline", localName: "Inline", line: 2, column: 15, kind: "named", typeOnly: true },
      { importedName: "runtime", localName: "runtime", line: 2, column: 23, kind: "named" },
    ]
  );
});

test("TypeScript runtime imports named type are not type-only", async () => {
  const result = await parseFile('import { type, type as renamed } from "./runtime.js";\n', "runtime.ts");
  assert.ok(result);
  assert.deepEqual(result.imports[0].bindings, [
    { importedName: "type", localName: "type", line: 1, column: 10, kind: "named" },
    {
      importedName: "type",
      localName: "renamed",
      line: 1,
      column: 16,
      localLine: 1,
      localColumn: 24,
      kind: "named",
    },
  ]);
});

test("star and namespace re-exports remain import candidates", async () => {
  const result = await parseFile(
    ['export * from "./all.js";', 'export * as namespace from "./namespace.js";'].join("\n"),
    "index.js"
  );
  assert.ok(result);
  assert.deepEqual(
    result.imports.map(({ source, names, bindings }) => ({ source, names, bindings })),
    [
      {
        source: "./all.js",
        names: ["*"],
        bindings: [
          { importedName: "*", localName: "*", line: 1, column: 1, kind: "namespace" },
        ],
      },
      {
        source: "./namespace.js",
        names: ["*", "namespace"],
        bindings: [
          { importedName: "*", localName: "namespace", line: 2, column: 13, kind: "namespace" },
        ],
      },
    ]
  );
  assert.ok(!result.references.some((reference) => reference.kind === "usage" && reference.name === "namespace"));
});

test("string-named module bindings use the exported name without quotes", async () => {
  const imported = await parseFile('import { "a-b" as value } from "./source.js";\n', "import.js");
  const exported = await parseFile('export { value as "a-b" } from "./source.js";\n', "export.js");
  assert.ok(imported);
  assert.ok(exported);
  assert.equal(imported.imports[0].bindings[0].importedName, "a-b");
  assert.equal(exported.imports[0].bindings[0].localName, "a-b");
  assert.ok(has(imported.references, "import", "a-b"));
  assert.ok(has(exported.references, "export", "a-b"));
});

test("non-JavaScript import extraction remains compatible", async () => {
  const cases = [
    ["from pkg import thing as alias\n", "x.py", [{
      source: "pkg",
      names: ["thing", "alias"],
      line: 1,
      bindings: [{
        importedName: "thing",
        localName: "alias",
        line: 1,
        column: 17,
        localLine: 1,
        localColumn: 26,
        kind: "other",
      }],
    }]],
    ['package x\nimport f "fmt"\n', "x.go", [{
      source: "fmt",
      names: ["f"],
      line: 2,
      bindings: [{ importedName: "f", localName: "f", line: 2, column: 8, kind: "other" }],
    }]],
    ['#include "widget.h"\n', "x.cpp", [{ source: "widget.h", names: ["*"], line: 1 }]],
    ["<?php use Vendor\\Package\\Thing;\n", "x.php", [{
      source: "Vendor\\Package\\Thing",
      names: ["Thing"],
      line: 1,
      bindings: [{ importedName: "Thing", localName: "Thing", line: 1, column: 26, kind: "named" }],
    }]],
  ];
  for (const [source, file, expected] of cases) {
    const result = await parseFile(source, file);
    assert.ok(result);
    assert.deepEqual(result.imports, expected, file);
  }
});
