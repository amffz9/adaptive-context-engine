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

test("bare PHP names do not produce references", async () => {
  const list = await refs("<?php foo();\n", "x.php");
  assert.ok(!list.some((reference) => reference.name === "foo"));
});
