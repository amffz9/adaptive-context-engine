import assert from "node:assert/strict";
import test from "node:test";

import { parseFile } from "../dist/parser.js";

// Out-of-line definitions whose qualified names must never be reported as usages. The check that
// recognises them compares syntax nodes; comparing JavaScript wrapper objects instead of node ids
// made the result depend on garbage-collection timing.
const SOURCE = `namespace ui {
namespace detail { int internalThing() { return 1; } }
struct Widget { struct Inner { void tick(); }; int at(int i); };
void Widget::Inner::tick() {}
int Widget::at(int i) { return ui::detail::internalThing() + i; }
}
`;

test("reference extraction gives the same result on every parse", async () => {
  const outputs = new Set();
  for (let i = 0; i < 300; i++) {
    const result = await parseFile(SOURCE, "widget.cpp");
    outputs.add(JSON.stringify(result));
  }
  assert.equal(outputs.size, 1, `${outputs.size} different results for identical input`);
});

test("names inside an out-of-line definition's own qualified name are not usages", async () => {
  for (let i = 0; i < 300; i++) {
    const result = await parseFile(SOURCE, "widget.cpp");
    const atDefinitionLine = result.references.filter((r) => r.line === 4 && r.kind === "usage");
    assert.deepEqual(atDefinitionLine.map((r) => r.name), [], `parse ${i} reported a usage on the definition line`);
  }
});
