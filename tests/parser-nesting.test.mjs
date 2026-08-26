import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";

async function symbolsOf(source, file) {
  const { symbols } = await parseFile(source, file);
  return symbols;
}

const byName = (symbols, name) => symbols.filter((s) => s.name === name);
const one = (symbols, name) => {
  const matches = byName(symbols, name);
  assert.equal(matches.length, 1, `expected exactly one symbol named ${name}`);
  return matches[0];
};

test("Rust mod blocks index as namespaces owning their members", async () => {
  const symbols = await symbolsOf(
    "mod net { pub struct Conn { pub id: u32 } impl Conn { pub fn open() {} } pub fn ping() {} }",
    "x.rs"
  );
  const net = one(symbols, "net");
  assert.equal(net.kind, "namespace");
  assert.equal(net.parent, undefined);

  const conn = symbols.find((s) => s.name === "Conn" && s.kind === "struct");
  assert.ok(conn);
  assert.equal(conn.parent, "net");

  const open = one(symbols, "open");
  assert.ok(open.parent, "open should be attached to its impl/struct");

  assert.equal(one(symbols, "ping").parent, "net");
  assert.ok(net.children.includes("ping"));
});

test("Rust `mod foo;` forward declarations emit no symbol", async () => {
  const symbols = await symbolsOf("mod foo;\nfn main() {}", "x.rs");
  assert.equal(byName(symbols, "foo").length, 0);
  assert.equal(byName(symbols, "main").length, 1);
});

test("TS namespace blocks index as namespaces", async () => {
  const symbols = await symbolsOf(
    "namespace Geometry { export class Point {} export function area() {} }",
    "x.ts"
  );
  const ns = one(symbols, "Geometry");
  assert.equal(ns.kind, "namespace");
  assert.equal(one(symbols, "Point").parent, "Geometry");
  assert.equal(one(symbols, "area").parent, "Geometry");
  assert.deepEqual(
    [...ns.children].sort(),
    ["Point", "area"]
  );
});

test("TS module blocks index as namespaces", async () => {
  const symbols = await symbolsOf("module Legacy { export const X = 1; }", "x.ts");
  const ns = one(symbols, "Legacy");
  assert.equal(ns.kind, "namespace");
  assert.equal(one(symbols, "X").parent, "Legacy");
});

test("TS ambient string modules define nothing", async () => {
  const symbols = await symbolsOf(
    'declare module "some-pkg" { export function f(): void; }',
    "x.ts"
  );
  assert.deepEqual(symbols, []);
});

test("TS declare namespace indexes the namespace", async () => {
  const symbols = await symbolsOf(
    "declare namespace NS { function g(): void; }",
    "x.ts"
  );
  const ns = one(symbols, "NS");
  assert.equal(ns.kind, "namespace");
});

test("C# block namespaces keep their dotted name", async () => {
  const symbols = await symbolsOf("namespace A.B { class C {} }", "x.cs");
  const ns = one(symbols, "A.B");
  assert.equal(ns.kind, "namespace");
  assert.equal(one(symbols, "C").parent, "A.B");
});

test("C# file-scoped namespaces own every following sibling exactly once", async () => {
  const symbols = await symbolsOf(
    "namespace File.Space;\nclass B {}\nclass D {}",
    "x.cs"
  );
  const ns = one(symbols, "File.Space");
  assert.equal(ns.kind, "namespace");
  assert.equal(byName(symbols, "B").length, 1);
  assert.equal(byName(symbols, "D").length, 1);
  assert.equal(one(symbols, "B").parent, "File.Space");
  assert.equal(one(symbols, "D").parent, "File.Space");
  assert.deepEqual(ns.children, ["B", "D"]);
});

test("Python nested classes keep the outer class as parent", async () => {
  const symbols = await symbolsOf(
    "class Outer:\n    class Inner:\n        pass\n\ndef top():\n    pass\n",
    "x.py"
  );
  assert.equal(one(symbols, "Outer").parent, undefined);
  assert.equal(one(symbols, "Inner").parent, "Outer");
  assert.equal(one(symbols, "top").parent, undefined);
});

test("Go methods attach to their receiver type", async () => {
  const symbols = await symbolsOf(
    'type Widget struct{}\nfunc (w *Widget) Mount() {}\nfunc (w Widget[T]) Name() string { return "" }\nfunc (w Widget) Plain() {}',
    "x.go"
  );
  const widget = one(symbols, "Widget");
  for (const name of ["Mount", "Name", "Plain"]) {
    const method = one(symbols, name);
    assert.equal(method.kind, "method");
    assert.equal(method.parent, "Widget");
    assert.ok(widget.children.includes(name), `${name} in Widget.children`);
  }
});

test("Go methods keep a cross-file receiver as parent", async () => {
  const symbols = await symbolsOf("package x\nfunc (s *Server) Run() {}", "x.go");
  assert.equal(one(symbols, "Run").parent, "Server");
});

test("C++ namespaces still own nested classes", async () => {
  const symbols = await symbolsOf("namespace ui { class Widget {}; }", "x.cpp");
  assert.equal(one(symbols, "ui").kind, "namespace");
  assert.equal(one(symbols, "Widget").parent, "ui");
});
