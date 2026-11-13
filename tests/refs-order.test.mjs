import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { runAce } from "./cli-helpers.mjs";

// References tied on path, line and column used to come back in SQL row order: rows matched by
// name first, then rows matched only by source. They are now ordered by content, so any
// implementation (and any index layout) gives the same list.
test("references on the same position are ordered by kind, name, source and context", async () => {
  const root = await mkdtemp(join(tmpdir(), "ace-refs-order-"));
  const indexDir = await mkdtemp(join(tmpdir(), "ace-refs-order-index-"));
  try {
    await mkdir(join(root, "p"), { recursive: true });
    // `import zed from "./zed"` yields two import rows at 1:8: local name `zed` (matches by
    // name) and imported name `default` (matches only through its source "./zed").
    await writeFile(join(root, "p/a.ts"), 'import zed from "./zed";\nzed();\n');
    await writeFile(join(root, "p/zed.ts"), "export default function zed() {}\n");
    const result = await runAce(root, ["refs", "zed", "--json", "--quiet", "--root", root], {
      ACE_INDEX_DIR: indexDir,
      ACE_NO_DAEMON: "1",
    });
    assert.equal(result.code, 0, result.stderr);
    const imports = JSON.parse(result.stdout).data.imports;
    assert.deepEqual(
      imports.map((r) => [r.file, r.line, r.column, r.name]),
      [["p/a.ts", 1, 8, "default"], ["p/a.ts", 1, 8, "zed"]]
    );
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(indexDir, { recursive: true, force: true });
  }
});
