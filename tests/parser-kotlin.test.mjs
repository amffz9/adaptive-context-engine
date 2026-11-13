import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";
import { readKotlinFixture } from "./helpers.mjs";

function pick(symbols, name, parent) {
  return symbols.find(
    (symbol) => symbol.name === name && (parent === undefined || symbol.parent === parent)
  );
}

test("Kotlin: imports extract plain, wildcard, and aliased forms", async () => {
  const result = await parseFile(
    await readKotlinFixture("com/example/Widget.kt"),
    "com/example/Widget.kt"
  );

  // Bindings are covered by the cross-language import tests.
  assert.deepEqual(result.imports.map(({ source, names, line }) => ({ source, names, line })), [
    { source: "java.util.List", names: ["List"], line: 3 },
    { source: "kotlin.collections", names: ["*"], line: 4 },
    { source: "kotlin.math.PI", names: ["Pi"], line: 5 },
  ]);
});

test("Kotlin: class members, an unnamed companion object, and a secondary constructor", async () => {
  const result = await parseFile(
    await readKotlinFixture("com/example/Widget.kt"),
    "com/example/Widget.kt"
  );

  const widget = pick(result.symbols, "Widget", undefined);
  assert.equal(widget.kind, "class");
  assert.equal(widget.signature, "class Widget(val name: String) : Drawable");
  assert.deepEqual(widget.children, ["Companion", "size", "Widget", "draw"]);
  assert.equal(widget.docComment, "/**\n * A widget in the UI tree.\n */");

  const companion = pick(result.symbols, "Companion", "Widget");
  assert.equal(companion.kind, "class");
  assert.deepEqual(companion.children, ["MAX_SIZE"]);
  assert.equal(pick(result.symbols, "MAX_SIZE", "Companion").kind, "constant");

  assert.equal(pick(result.symbols, "size", "Widget").kind, "property");
  assert.equal(pick(result.symbols, "Widget", "Widget").kind, "method");
  assert.equal(pick(result.symbols, "draw", "Widget").kind, "method");
});

test("Kotlin: interface properties, abstract and default methods", async () => {
  const result = await parseFile(
    await readKotlinFixture("com/example/Widget.kt"),
    "com/example/Widget.kt"
  );

  const drawable = pick(result.symbols, "Drawable", undefined);
  assert.equal(drawable.kind, "interface");
  assert.deepEqual(drawable.children, ["defaultSize", "draw", "reset"]);
  assert.equal(pick(result.symbols, "defaultSize", "Drawable").kind, "property");
  assert.equal(pick(result.symbols, "draw", "Drawable").kind, "method");
});

test("Kotlin: object declarations and enum classes", async () => {
  const result = await parseFile(
    await readKotlinFixture("com/example/Widget.kt"),
    "com/example/Widget.kt"
  );

  const singleton = pick(result.symbols, "Singleton", undefined);
  assert.equal(singleton.kind, "class");
  assert.deepEqual(singleton.children, ["ping"]);
  assert.equal(pick(result.symbols, "ping", "Singleton").kind, "method");

  const color = pick(result.symbols, "Color", undefined);
  assert.equal(color.kind, "enum");
  assert.deepEqual(color.children, ["RED", "GREEN", "BLUE", "isPrimary"]);
  assert.equal(pick(result.symbols, "RED", "Color").kind, "constant");
  assert.equal(pick(result.symbols, "isPrimary", "Color").kind, "method");
});
