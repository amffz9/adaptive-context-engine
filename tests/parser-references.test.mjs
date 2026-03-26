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
