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
      { name: "UserController", kind: "class", parent: null },
      { name: "index", kind: "method", parent: "UserController" },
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

test("preserves owner metadata for prototype methods when the owner is not defined locally", async () => {
  const result = await parseFile(
    `Array.prototype.sum = function sum() {
  return 0;
};
Namespace.Widget.prototype.mount = (node) => node;
`,
    "builtins.js"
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
        name: "sum",
        kind: "method",
        parent: "Array",
        children: [],
        signature: "Array.prototype.sum = function sum()",
      },
      {
        name: "mount",
        kind: "method",
        parent: "Namespace.Widget",
        children: [],
        signature: "Namespace.Widget.prototype.mount = (node)",
      },
    ]
  );
});

test("parses JavaScript constants, variables, and class properties", async () => {
  const result = await parseFile(
    `const FOO = 1;
let bar = 2;
class Widget {
  static SIZE = 3;
  name = "x";
}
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
        name: "FOO",
        kind: "constant",
        parent: null,
        children: [],
        signature: "const FOO = 1",
      },
      {
        name: "bar",
        kind: "variable",
        parent: null,
        children: [],
        signature: "let bar = 2",
      },
      {
        name: "Widget",
        kind: "class",
        parent: null,
        children: ["SIZE", "name"],
        signature: "class Widget",
      },
      {
        name: "SIZE",
        kind: "property",
        parent: "Widget",
        children: [],
        signature: "static SIZE = 3",
      },
      {
        name: "name",
        kind: "property",
        parent: "Widget",
        children: [],
        signature: 'name = "x"',
      },
    ]
  );
});

test("parses PHP constants and properties", async () => {
  const result = await parseFile(
    `<?php
const TOP = 1;
class Foo {
  public const BAR = 2;
  private int $x = 3;
  public static string $name = "n";
}
`,
    "foo.php"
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
        name: "TOP",
        kind: "constant",
        parent: null,
        children: [],
        signature: "const TOP = 1",
      },
      {
        name: "Foo",
        kind: "class",
        parent: null,
        children: ["BAR", "$x", "$name"],
        signature: "class Foo",
      },
      {
        name: "BAR",
        kind: "constant",
        parent: "Foo",
        children: [],
        signature: "public const BAR = 2",
      },
      {
        name: "$x",
        kind: "property",
        parent: "Foo",
        children: [],
        signature: "private int $x = 3",
      },
      {
        name: "$name",
        kind: "property",
        parent: "Foo",
        children: [],
        signature: 'public static string $name = "n"',
      },
    ]
  );
});

test("parses Go constants, variables, and struct fields", async () => {
  const result = await parseFile(
    `package main
const Pi = 3.14
var Count = 1
type Config struct {
  Name string
  Age int
}
`,
    "config.go"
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
        name: "Pi",
        kind: "constant",
        parent: null,
        children: [],
        signature: "const Pi = 3.14",
      },
      {
        name: "Count",
        kind: "variable",
        parent: null,
        children: [],
        signature: "var Count = 1",
      },
      {
        name: "Config",
        kind: "type",
        parent: null,
        children: ["Name", "Age"],
        signature: "type Config struct",
      },
      {
        name: "Name",
        kind: "property",
        parent: "Config",
        children: [],
        signature: "Name string",
      },
      {
        name: "Age",
        kind: "property",
        parent: "Config",
        children: [],
        signature: "Age int",
      },
    ]
  );
});

test("parses C# classes, constructors, methods, and properties", async () => {
  const result = await parseFile(
    `public class Widget {
  public Widget(string name) {
    Name = name;
  }

  public string Name { get; }

  public void Mount() {}
}
`,
    "Widget.cs"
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
        kind: "class",
        parent: null,
        children: ["Widget", "Name", "Mount"],
        signature: "public class Widget",
      },
      {
        name: "Widget",
        kind: "method",
        parent: "Widget",
        children: [],
        signature: "public Widget(string name)",
      },
      {
        name: "Name",
        kind: "property",
        parent: "Widget",
        children: [],
        signature: "public string Name { get; }",
      },
      {
        name: "Mount",
        kind: "method",
        parent: "Widget",
        children: [],
        signature: "public void Mount()",
      },
    ]
  );
});

test("parses C++ namespaces, classes, structs, enums, and templates", async () => {
  const result = await parseFile(
    `namespace app {

struct Point {
  int x;
  int y;
};

enum class Color { Red, Green, Blue };

class Widget {
 public:
  Widget(int id);
  void mount(int node);

 private:
  int id_;
};

Widget::Widget(int id) : id_(id) {}

void Widget::mount(int node) {
  id_ = node;
}

template <typename T>
T add(T a, T b) {
  return a + b;
}

const int kMaxWidgets = 10;

}  // namespace app
`,
    "widget.cpp"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, kind, parent, signature }) => ({
      name,
      kind,
      parent: parent ?? null,
      signature,
    })),
    [
      { name: "app", kind: "namespace", parent: null, signature: "namespace app" },
      { name: "Point", kind: "struct", parent: "app", signature: "struct Point" },
      { name: "x", kind: "property", parent: "Point", signature: "int x" },
      { name: "y", kind: "property", parent: "Point", signature: "int y" },
      { name: "Color", kind: "enum", parent: "app", signature: "enum class Color" },
      { name: "Red", kind: "constant", parent: "Color", signature: "Red" },
      { name: "Green", kind: "constant", parent: "Color", signature: "Green" },
      { name: "Blue", kind: "constant", parent: "Color", signature: "Blue" },
      { name: "Widget", kind: "class", parent: "app", signature: "class Widget" },
      { name: "Widget", kind: "method", parent: "Widget", signature: "Widget(int id)" },
      { name: "mount", kind: "method", parent: "Widget", signature: "void mount(int node)" },
      { name: "id_", kind: "property", parent: "Widget", signature: "int id_" },
      {
        name: "Widget::Widget",
        kind: "method",
        parent: "app",
        signature: "Widget::Widget(int id) : id_(id)",
      },
      {
        name: "Widget::mount",
        kind: "function",
        parent: "app",
        signature: "void Widget::mount(int node)",
      },
      { name: "add", kind: "function", parent: "app", signature: "T add(T a, T b)" },
      {
        name: "kMaxWidgets",
        kind: "variable",
        parent: "app",
        signature: "const int kMaxWidgets = 10",
      },
    ]
  );
});

test("attaches leading doc comments to C++ symbols", async () => {
  const result = await parseFile(
    `// Adds two numbers together.
int add(int a, int b) {
  return a + b;
}
`,
    "math.cpp"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, docComment, signature }) => ({
      name,
      docComment: docComment ?? null,
      signature,
    })),
    [
      {
        name: "add",
        docComment: "// Adds two numbers together.",
        signature: "int add(int a, int b)",
      },
    ]
  );
});

test("recognizes #include directives as C++ imports", async () => {
  const result = await parseFile(
    `#include <vector>
#include "widget.h"
`,
    "widget.cpp"
  );

  assert.ok(result);
  assert.deepEqual(result.imports, [
    { source: "vector", names: ["*"], line: 1 },
    { source: "widget.h", names: ["*"], line: 2 },
  ]);
});

test("supports SQL, JSON, and YAML files even when they expose no extractable symbols", async () => {
  const sql = await parseFile(
    "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
    "schema.sql"
  );
  const json = await parseFile(
    '{ "name": "ace", "features": ["query", "inspect"] }\n',
    "package.json"
  );
  const yaml = await parseFile(
    "name: ace\nfeatures:\n  - query\n  - inspect\n",
    "ace.yaml"
  );

  assert.deepEqual(sql, { symbols: [], imports: [], references: [] });
  assert.deepEqual(json, { symbols: [], imports: [], references: [] });
  assert.deepEqual(yaml, { symbols: [], imports: [], references: [] });
});

test("attaches leading block doc comments to JavaScript symbols", async () => {
  const result = await parseFile(
    `/**
 * Mount a widget.
 */
function mountWidget(node) {
  return node;
}
`,
    "widget.js"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, docComment, signature }) => ({
      name,
      docComment: docComment ?? null,
      signature,
    })),
    [
      {
        name: "mountWidget",
        docComment: ["/**", " * Mount a widget.", " */"].join("\n"),
        signature: "function mountWidget(node)",
      },
    ]
  );
});

test("attaches leading hash comments to Python symbols", async () => {
  const result = await parseFile(
    `# Normalize the incoming name.
# Keeps punctuation intact.
def normalize_name(name):
    return name
`,
    "helpers.py"
  );

  assert.ok(result);
  assert.deepEqual(
    result.symbols.map(({ name, docComment, signature }) => ({
      name,
      docComment: docComment ?? null,
      signature,
    })),
    [
      {
        name: "normalize_name",
        docComment: [
          "# Normalize the incoming name.",
          "# Keeps punctuation intact.",
        ].join("\n"),
        signature: "def normalize_name(name)",
      },
    ]
  );
});
