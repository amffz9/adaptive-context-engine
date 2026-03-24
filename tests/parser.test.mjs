import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";
import { readFixture } from "./helpers.mjs";

test("parses HTML elements and custom components", async () => {
  const result = await parseFile(
    await readFixture("src/index.html"),
    "index.html"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, signature }) => ({ name, kind, signature })),
    [
      { name: "#app", kind: "element", signature: '<main id="app">' },
      { name: "hero-banner", kind: "component", signature: "<hero-banner>" },
    ]
  );
});

test("parses CSS selectors including nested media rules", async () => {
  const result = await parseFile(
    await readFixture("src/styles.css"),
    "styles.css"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, signature }) => ({ name, kind, signature })),
    [
      { name: ".btn, .link", kind: "selector", signature: ".btn, .link" },
      { name: ".card", kind: "selector", signature: ".card" },
    ]
  );
});

test("parses SCSS mixins, functions, and selectors", async () => {
  const result = await parseFile(
    await readFixture("src/styles.scss"),
    "styles.scss"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, signature }) => ({ name, kind, signature })),
    [
      { name: "button-base", kind: "function", signature: "@mixin button-base" },
      { name: "spacing", kind: "function", signature: "@function spacing($n)" },
      { name: ".btn", kind: "selector", signature: ".btn" },
      { name: "&--primary", kind: "selector", signature: "&--primary" },
    ]
  );
});

test("parses PHP classes, methods, and functions", async () => {
  const result = await parseFile(
    await readFixture("api/index.php"),
    "index.php"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, parent }) => ({ name, kind, parent: parent ?? null })),
    [
      { name: "index", kind: "method", parent: "UserController" },
      { name: "UserController", kind: "class", parent: null },
      { name: "helper", kind: "function", parent: null },
    ]
  );
});

test("parses Bash functions", async () => {
  const result = await parseFile(
    await readFixture("scripts/deploy.sh"),
    "deploy.sh"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, signature }) => ({ name, kind, signature })),
    [
      { name: "build_assets", kind: "function", signature: "build_assets()" },
      { name: "deploy", kind: "function", signature: "deploy()" },
    ]
  );
});

test("parses JavaScript prototype-assigned methods", async () => {
  const result = await parseFile(
    `function Widget() {}
Widget.prototype.mount = function mount(node) {
  return node;
};
Widget.prototype.unmount = (node) => node;
`,
    "widget.js"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, parent, children, signature }) => ({
      name,
      kind,
      parent: parent ?? null,
      children,
      signature,
    })),
    [
      {
        name: "Widget",
        kind: "function",
        parent: null,
        children: ["mount", "unmount"],
        signature: "function Widget()",
      },
      {
        name: "mount",
        kind: "method",
        parent: "Widget",
        children: [],
        signature: "Widget.prototype.mount = function mount(node)",
      },
      {
        name: "unmount",
        kind: "method",
        parent: "Widget",
        children: [],
        signature: "Widget.prototype.unmount = (node)",
      },
    ]
  );
});
