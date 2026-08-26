import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";
import { readCppFixture } from "./helpers.mjs";

function pick(symbols, name, parent) {
  return symbols.find(
    (symbol) => symbol.name === name && (parent === undefined || symbol.parent === parent)
  );
}

test("C++: classes nested in a namespace keep their members", async () => {
  const result = await parseFile(await readCppFixture("widget.h"), "widget.h");

  const widget = pick(result.symbols, "Widget", "ui");
  assert.ok(widget, "class Widget under namespace ui");
  assert.equal(widget.kind, "class");
  for (const member of ["draw", "create", "m_id", "Bounds", "Inner", "convert", "operator="]) {
    assert.ok(widget.children.includes(member), `Widget.children includes ${member}`);
  }

  const fixedArray = pick(result.symbols, "FixedArray", "ui");
  assert.deepEqual(fixedArray.children, ["at", "data"]);
});

test("C++: reference-returning functions and function-pointer fields get clean names", async () => {
  const result = await parseFile(await readCppFixture("widget.h"), "widget.h");

  assert.equal(pick(result.symbols, "name", "Widget").kind, "method");
  assert.equal(pick(result.symbols, "operator=", "Widget").kind, "method");
  assert.equal(pick(result.symbols, "at", "FixedArray").kind, "method");
  assert.equal(pick(result.symbols, "m_callback", "Widget").kind, "property");

  const badNames = result.symbols.filter((symbol) => /^[&(*]/.test(symbol.name));
  assert.deepEqual(badNames.map((symbol) => symbol.name), []);
});

test("C++: macros, typedefs, enumerators, nested types, and inline/template members are indexed", async () => {
  const result = await parseFile(await readCppFixture("widget.h"), "widget.h");

  assert.equal(pick(result.symbols, "MAX_WIDGETS").kind, "macro");
  assert.equal(pick(result.symbols, "MAX_WIDGETS").signature, "#define MAX_WIDGETS 64");
  assert.equal(pick(result.symbols, "WIDGET_API").kind, "macro");
  assert.equal(pick(result.symbols, "WidgetId").kind, "type");
  assert.equal(pick(result.symbols, "WidgetList").kind, "type");

  assert.deepEqual(pick(result.symbols, "Color").children, ["Red", "Green", "Blue"]);
  assert.equal(pick(result.symbols, "Red", "Color").kind, "constant");
  assert.equal(pick(result.symbols, "On", "Mode").signature, "On = 1");

  const bounds = pick(result.symbols, "Bounds", "Widget");
  assert.equal(bounds.kind, "struct");
  assert.deepEqual(bounds.children, ["x", "y", "w", "h"]);
  assert.equal(pick(result.symbols, "w", "Bounds").signature, "int w");

  const inner = pick(result.symbols, "Inner", "Widget");
  assert.equal(inner.kind, "class");
  assert.deepEqual(inner.children, ["tick"]);

  assert.equal(pick(result.symbols, "convert", "Widget").kind, "method");
  assert.equal(pick(result.symbols, "name", "Widget").kind, "method");
});

test("C++: forward declarations are not indexed as definitions", async () => {
  const result = await parseFile(await readCppFixture("widget.h"), "widget.h");

  assert.equal(pick(result.symbols, "Renderer"), undefined);
  assert.equal(pick(result.symbols, "Point"), undefined);
});

test("C++: out-of-line ctors/dtors are methods, other bodies stay functions", async () => {
  const result = await parseFile(await readCppFixture("widget.cpp"), "widget.cpp");

  const ctors = result.symbols.filter((symbol) => symbol.name === "Widget::Widget");
  assert.equal(ctors.length, 2);
  assert.ok(ctors.every((symbol) => symbol.kind === "method"));
  assert.equal(pick(result.symbols, "Widget::~Widget").kind, "method");
  assert.equal(pick(result.symbols, "Widget::draw").kind, "function");
  assert.equal(pick(result.symbols, "Widget::operator=").kind, "function");
  assert.equal(pick(result.symbols, "Widget::Inner::tick").kind, "function");
});

test("C++: a definition's own qualified name is not a usage, but type mentions are", async () => {
  const result = await parseFile(await readCppFixture("widget.cpp"), "widget.cpp");
  const usages = result.references.filter((reference) => reference.kind === "usage");

  assert.equal(
    usages.find((usage) => usage.name === "draw" && usage.contextSymbol === "Widget::draw"),
    undefined,
    "definition name is not a self-usage"
  );
  assert.ok(
    usages.find((usage) => usage.name === "helper" && usage.contextSymbol === "Widget::draw"),
    "call inside the body is a usage"
  );
  assert.ok(
    usages.find((usage) => usage.name === "Widget" && usage.contextSymbol === "fileLocal"),
    "`ui::Widget w;` is a usage of Widget"
  );
});

test("C++: ruler comments are ignored, trailing ///< and leading /// are captured, #define is not a doc", async () => {
  const result = await parseFile(
    `//------------------------------------------------------------
// Adds two numbers.
//------------------------------------------------------------
int add(int a, int b);

int x; ///< The x coordinate.

#define FOO 1
int y;

//------------------------------------------------------------
int z;
`,
    "math.h"
  );

  const docs = Object.fromEntries(
    result.symbols.map((symbol) => [symbol.name, symbol.docComment ?? null])
  );
  assert.equal(docs.add, "// Adds two numbers.");
  assert.equal(docs.x, "The x coordinate.");
  assert.equal(docs.y, null);
  assert.equal(docs.z, null);

  const header = await parseFile(await readCppFixture("widget.h"), "widget.h");
  assert.equal(pick(header.symbols, "Widget", "ui").docComment, "/// A widget in the UI tree.");
});

test("C++: unexpanded ALL_CAPS macros are salvaged from error-recovered declarations", async () => {
  const result = await parseFile(
    `enum AudioAffect CPP_11(: Int) { AudioAffect_Music = 1, AudioAffect_Sound };
class CSimplePlayer {
public:
  HRESULT STDMETHODCALLTYPE QueryInterface(int x);
};
HRESULT STDMETHODCALLTYPE CSimplePlayer::QueryInterface(int x) { return 0; }
static void CALLBACK WaveProc(int a) {}
`,
    "player.cpp"
  );

  const names = result.symbols.map((symbol) => `${symbol.kind} ${symbol.name}`);
  assert.ok(names.includes("enum AudioAffect"), names.join(", "));
  assert.ok(names.includes("constant AudioAffect_Music"));
  assert.ok(names.includes("constant AudioAffect_Sound"));
  assert.ok(names.includes("method QueryInterface"));
  assert.ok(names.includes("function CSimplePlayer::QueryInterface"));
  assert.ok(names.includes("function WaveProc"));
  assert.ok(!names.some((name) => /CPP_11|STDMETHODCALLTYPE|CALLBACK/.test(name)), names.join(", "));
  assert.equal(pick(result.symbols, "AudioAffect_Music").parent, "AudioAffect");
});

test("C++: parseFile applies macro rules before parsing", async () => {
  const source = `#define Cpp11(x) x
enum class Mode Cpp11(: int) { Off, On };
`;
  const withoutRules = await parseFile(source, "mode.h");
  assert.ok(
    !withoutRules.symbols.some((symbol) => symbol.name === "Off"),
    "lower-case macro is not caught by the ALL_CAPS heuristic"
  );

  const withRules = await parseFile(source, "mode.h", {
    macroRules: [{ name: "Cpp11", mode: "identity" }],
  });
  const mode = pick(withRules.symbols, "Mode");
  assert.equal(mode.kind, "enum");
  assert.equal(mode.signature, "enum class Mode : int");
  assert.deepEqual(mode.children, ["Off", "On"]);
  assert.equal(mode.lineStart, 2, "line numbers are preserved");
});
