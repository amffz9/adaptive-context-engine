import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";
import { readJavaFixture } from "./helpers.mjs";

function pick(symbols, name, parent) {
  return symbols.find(
    (symbol) => symbol.name === name && (parent === undefined || symbol.parent === parent)
  );
}

test("Java: imports extract plain, wildcard, and static forms", async () => {
  const result = await parseFile(
    await readJavaFixture("com/example/Widget.java"),
    "com/example/Widget.java"
  );

  // Bindings are covered by the cross-language import tests.
  assert.deepEqual(result.imports.map(({ source, names, line }) => ({ source, names, line })), [
    { source: "java.util.List", names: ["List"], line: 3 },
    { source: "java.util", names: ["*"], line: 4 },
    { source: "java.lang.Math.PI", names: ["PI"], line: 5 },
  ]);
});

test("Java: class members (constant/property/constructor/method/nested class) attach to their owner", async () => {
  const result = await parseFile(
    await readJavaFixture("com/example/Widget.java"),
    "com/example/Widget.java"
  );

  const widget = pick(result.symbols, "Widget", undefined);
  assert.equal(widget.kind, "class");
  assert.deepEqual(widget.children, ["MAX_SIZE", "name", "Widget", "draw", "getName", "Inner"]);
  assert.equal(widget.docComment, "/**\n * A widget in the UI tree.\n */");

  assert.equal(pick(result.symbols, "MAX_SIZE", "Widget").kind, "constant");
  assert.equal(pick(result.symbols, "name", "Widget").kind, "property");
  assert.equal(pick(result.symbols, "Widget", "Widget").kind, "method");
  assert.equal(pick(result.symbols, "draw", "Widget").kind, "method");

  const inner = pick(result.symbols, "Inner", "Widget");
  assert.equal(inner.kind, "class");
  assert.deepEqual(inner.children, ["tick"]);
  assert.equal(pick(result.symbols, "tick", "Inner").kind, "method");
});

test("Java: interface constants and default methods are extracted", async () => {
  const result = await parseFile(
    await readJavaFixture("com/example/Widget.java"),
    "com/example/Widget.java"
  );

  const drawable = pick(result.symbols, "Drawable", undefined);
  assert.equal(drawable.kind, "interface");
  assert.deepEqual(drawable.children, ["DEFAULT_SIZE", "draw", "reset"]);
  assert.equal(pick(result.symbols, "DEFAULT_SIZE", "Drawable").kind, "constant");
  assert.equal(pick(result.symbols, "reset", "Drawable").kind, "method");
});

test("Java: enum constants and enum-body-declarations methods are extracted", async () => {
  const result = await parseFile(
    await readJavaFixture("com/example/Widget.java"),
    "com/example/Widget.java"
  );

  const color = pick(result.symbols, "Color", undefined);
  assert.equal(color.kind, "enum");
  assert.deepEqual(color.children, ["RED", "GREEN", "BLUE", "fromName"]);
  assert.equal(pick(result.symbols, "RED", "Color").kind, "constant");
  assert.equal(pick(result.symbols, "fromName", "Color").kind, "method");
});

test("Java: record declarations and compact constructors are indexed", async () => {
  const result = await parseFile(
    await readJavaFixture("com/example/Widget.java"),
    "com/example/Widget.java"
  );

  const point = pick(result.symbols, "Point", undefined);
  assert.equal(point.kind, "class");
  assert.equal(pick(result.symbols, "Point", "Point").kind, "method");
});
