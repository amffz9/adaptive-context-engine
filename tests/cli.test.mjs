import assert from "node:assert/strict";
import { execFile as execFileCb } from "node:child_process";
import { access, mkdir, mkdtemp, realpath, rename, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { promisify } from "node:util";
import { copyWebFixture, tempFixturePrefix } from "./helpers.mjs";
import { runAce } from "./cli-helpers.mjs";

const execFile = promisify(execFileCb);

async function initGitRepo(root) {
  await execFile("git", ["init", "-q"], { cwd: root });
}

test("ace inspect surfaces HTML and SCSS symbols end to end", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const html = await runAce(root, ["inspect", "src/index.html", "--level", "L0"]);
  assert.match(html.stdout, /element #app/);
  assert.match(html.stdout, /component hero-banner/);

  const scss = await runAce(root, ["inspect", "src/styles.scss", "--level", "L1"]);
  assert.match(scss.stdout, /@mixin button-base/);
  assert.match(scss.stdout, /^(L\d+ )?\.btn$/m);
});

test("ace search finds fixture PHP symbols", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await copyWebFixture(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const result = await runAce(root, ["search", "helper"]);
  assert.match(result.stdout, /api\/index\.php:\d+\s+function helper/);
});

test("ace locate finds exact basenames before extension-only noise", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "auth.ts"), "export function login() {}\n", "utf-8");
  await writeFile(join(root, "parser.ts"), "export function parse() {}\n", "utf-8");
  await writeFile(join(root, "widget.ts"), "export function mount() {}\n", "utf-8");

  const result = await runAce(root, ["locate", "auth.ts"]);
  assert.equal(result.code, 0);
  assert.ok(result.stdout.startsWith("auth.ts\n"));
  assert.doesNotMatch(result.stdout, /^parser\.ts$/m);
});

test("ace locate and inspect include newly supported non-TS extensions", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "schema.sql"), "CREATE TABLE users (id INTEGER PRIMARY KEY);\n", "utf-8");
  await writeFile(join(root, "config.yaml"), "name: ace\nmode: test\n", "utf-8");
  await writeFile(join(root, "widget.ts"), "export class Widget {\n  mount(): void {}\n}\n", "utf-8");

  const locate = await runAce(root, ["locate", "schema.sql"]);
  assert.equal(locate.code, 0);
  assert.match(locate.stdout, /^schema\.sql$/m);

  const inspectYaml = await runAce(root, ["inspect", "config.yaml", "--level", "L3"]);
  assert.equal(inspectYaml.code, 0);
  assert.match(inspectYaml.stdout, /name: ace/);

  const inspectTs = await runAce(root, ["inspect", "widget.ts", "--level", "L1"]);
  assert.equal(inspectTs.code, 0);
  assert.match(inspectTs.stdout, /class Widget/);
  assert.match(inspectTs.stdout, /mount\(\): void/);
});

test("ace locate uses --from to bias ambiguous basenames", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await mkdir(join(root, "src", "auth"), { recursive: true });
  await mkdir(join(root, "src", "ui"), { recursive: true });
  await writeFile(
    join(root, "src", "auth", "index.ts"),
    "export function login() {}\n",
    "utf-8"
  );
  await writeFile(
    join(root, "src", "ui", "index.ts"),
    "export function render() {}\n",
    "utf-8"
  );

  const result = await runAce(root, ["locate", "index.ts", "--from", "src/auth"]);
  assert.equal(result.code, 0);
  assert.ok(result.stdout.startsWith("src/auth/index.ts\n"));
  assert.match(result.stdout, /^src\/ui\/index\.ts$/m);
});

test("ace auto-detects the git root from a subdirectory", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await mkdir(join(root, "src"), { recursive: true });
  await writeFile(join(root, "src", "app.ts"), "export function mountApp() {}\n", "utf-8");
  await initGitRepo(root);
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const cwd = join(root, "src");
  const result = await runAce(cwd, ["inspect", "src/app.ts", "--level", "L0", "--json"]);

  assert.equal(result.code, 0);
  assert.match(result.stdout, /mountApp/);
  assert.equal(JSON.parse(result.stdout).root, await realpath(root));
  await assert.rejects(access(join(root, "src", ".ace-index.db")));
  await assert.rejects(access(join(root, "src", ".ace.db")));
});

test("ace resolves --root before ACE_ROOT and cwd", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await mkdir(join(root, "src"), { recursive: true });
  await mkdir(join(root, "api"), { recursive: true });
  await writeFile(join(root, "src", "app.ts"), "export function mountApp() {}\n", "utf-8");
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const cwd = join(root, "src");
  const result = await runAce(
    cwd,
    ["inspect", "src/app.ts", "--level", "L0", "--root", root],
    { ACE_ROOT: join(root, "api") }
  );

  assert.match(result.stdout, /function mountApp/);
});

test("ace search drops deleted files from the cached index", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  await mkdir(join(root, "api"), { recursive: true });
  await writeFile(join(root, "api", "index.js"), "function helper() {\n  return 1;\n}\n", "utf-8");
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const initial = await runAce(root, ["search", "helper"]);
  assert.match(initial.stdout, /api\/index\.js:\d+\s+function helper/);

  await rename(join(root, "api", "index.js"), join(root, "api", "index.js.bak"));

  const afterDelete = await runAce(root, ["search", "helper"]);
  assert.equal(afterDelete.code, 3);
  assert.doesNotMatch(afterDelete.stdout, /api\/index\.js:\d+\s+function helper/);
  assert.match(afterDelete.stdout, /No symbols matching "helper" found\./);

  const afterReload = await runAce(root, ["search", "helper"]);
  assert.equal(afterReload.code, 3);
  assert.match(afterReload.stdout, /No symbols matching "helper" found\./);
});

test("ace ls only returns files within the requested directory", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await mkdir(join(root, "src"));
  await mkdir(join(root, "src-other"));
  await writeFile(join(root, "src", "a.ts"), "export function a() {}\n", "utf-8");
  await writeFile(join(root, "src-other", "b.ts"), "export function b() {}\n", "utf-8");

  const result = await runAce(root, ["ls", "src"]);
  assert.match(result.stdout, /^src\/a\.ts/m);
  assert.doesNotMatch(result.stdout, /^src-other\/b\.ts/m);
});

test("ace ls --tree shows nested directory structure", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await mkdir(join(root, "src", "auth"), { recursive: true });
  await mkdir(join(root, "src", "ui"), { recursive: true });
  await mkdir(join(root, "lib"), { recursive: true });
  await writeFile(join(root, "src", "auth", "login.ts"), "export function login() {}\n", "utf-8");
  await writeFile(join(root, "src", "ui", "button.ts"), "export function render() {}\n", "utf-8");
  await writeFile(join(root, "lib", "utils.ts"), "export function hash() {}\n", "utf-8");

  const tree = await runAce(root, ["ls", "--tree"]);
  assert.equal(tree.code, 0);
  assert.match(tree.stdout, /^lib\/$/m);
  assert.match(tree.stdout, /^\s+utils\.ts/m);
  assert.match(tree.stdout, /^src\/$/m);
  assert.match(tree.stdout, /^\s+auth\/$/m);
  assert.match(tree.stdout, /^\s+login\.ts/m);
  assert.match(tree.stdout, /^\s+ui\/$/m);
  assert.match(tree.stdout, /^\s+button\.ts/m);

  // Without --tree, flat listing should not show subdirectory files
  const flat = await runAce(root, ["ls", "lib"]);
  assert.equal(flat.code, 0);
  assert.match(flat.stdout, /^lib\/utils\.ts/m);
  assert.doesNotMatch(flat.stdout, /^src\//m);
});

test("ace ls shows token counts for unparsed files and skips binaries", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "a.ts"), "export function a() {}\n", "utf-8");
  await writeFile(join(root, "README.md"), "# Notes\n\nSome project notes.\n", "utf-8");
  await writeFile(join(root, "logo.png"), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x00, 0x0d, 0x0a]));

  const result = await runAce(root, ["ls"]);
  assert.equal(result.code, 0, result.stderr);
  assert.match(result.stdout, /^a\.ts {2}\(1 symbols, ~\d+ tokens\)/m);
  assert.match(result.stdout, /^README\.md {2}\(~\d+ tokens, no symbols\)/m);
  assert.doesNotMatch(result.stdout, /logo\.png/);
});

test("ace stats separates raw (unparsed) files from parsed files", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "a.ts"), "export function a() {}\n", "utf-8");
  await writeFile(join(root, "README.md"), "# Notes\n", "utf-8");
  await writeFile(join(root, ".env"), "API_KEY=secret\n", "utf-8");
  await writeFile(join(root, "logo.png"), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x00, 0x0d, 0x0a]));

  const result = await runAce(root, ["stats"]);
  assert.equal(result.code, 0, result.stderr);
  // Dot files are skipped like every other dot path; binaries are skipped entirely.
  assert.match(result.stdout, /Files indexed: 2/);
  assert.match(result.stdout, /\.ts: 1 files/);
  assert.doesNotMatch(result.stdout, /\.md: \d+ files/);
  assert.match(result.stdout, /Other files \(no symbols\): 1 files, ~\d+ tokens/);
});

test("ace locate --exact requires an exact path or basename match", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "src-auth.ts"), "export function auth() {}\n", "utf-8");

  const result = await runAce(root, ["locate", "src-auth", "--exact"]);
  assert.equal(result.code, 4);
  assert.match(result.stdout, /No indexed files matching "src-auth" found\./);
});

test("ace refs finds TS re-export references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(join(root, "foo.ts"), "export function foo() {}\n", "utf-8");
  await writeFile(join(root, "index.ts"), 'export { foo } from "./foo"\n', "utf-8");

  const result = await runAce(root, ["refs", "foo"]);
  assert.match(result.stdout, /Definitions:/);
  assert.match(result.stdout, /foo\.ts:1\s+(export )?function foo/);
  assert.match(result.stdout, /Imports:/);
  assert.match(result.stdout, /index\.ts:1\s+import foo from "\.\/foo"/);
});

test("ace refs lists TS member accesses under Member references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "svc.ts"),
    "class Svc { refresh() {} }\nexport function run(svc: Svc) { svc.refresh(); }\n",
    "utf-8"
  );

  const result = await runAce(root, ["refs", "refresh", "--exact"]);
  assert.match(result.stdout, /Definitions:/);
  assert.match(result.stdout, /Member references:/);
  assert.match(result.stdout, /svc\.ts:2\s+member refresh used in run/);

  const json = await runAce(root, ["refs", "refresh", "--exact", "--json"]);
  const envelope = JSON.parse(json.stdout);
  assert.ok(Array.isArray(envelope.data.members));
  assert.ok(envelope.data.members.some((m) => m.kind === "member" && m.name === "refresh"));
});

test("ace refs finds Go import references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "main.go"),
    'package main\nimport "fmt"\nfunc hello() { fmt.Println("x") }\n',
    "utf-8"
  );

  const result = await runAce(root, ["refs", "fmt"]);
  assert.match(result.stdout, /Imports:/);
  assert.match(result.stdout, /main\.go:2\s+import fmt from "fmt"/);
});

test("ace refs finds PHP use references", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "main.php"),
    "<?php\nuse App\\\\Foo;\nfunction x() {}\n",
    "utf-8"
  );

  const result = await runAce(root, ["refs", "Foo"]);
  assert.match(result.stdout, /Imports:/);
  assert.match(result.stdout, /main\.php:2\s+import Foo from "App\\\\Foo"/);
});

test("ace reindex fully rebuilds stale cached symbols", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  const filePath = join(root, "builtins.js");
  await writeFile(
    filePath,
    "Array.prototype.sum = function sum() { return 0; };\n",
    "utf-8"
  );

  // First run indexes the file
  await runAce(root, ["search", "sum"]);

  // Reindex forces a full rebuild
  const reindex = await runAce(root, ["reindex"]);
  assert.match(reindex.stdout, /Reindexed 1 files/);

  const inspect = await runAce(root, ["inspect", "builtins.js", "--level", "L0"]);
  assert.match(inspect.stdout, /Symbols with owners not defined in this file:/);
  assert.match(inspect.stdout, /method Array\.prototype\.sum/);
  assert.doesNotMatch(inspect.stdout, /\[owner not defined in this file:/);

  const search = await runAce(root, ["search", "sum"]);
  assert.match(search.stdout, /builtins\.js:1\s+(method sum|.*\bsum\b)/);
});

test("ace inspect keeps unresolved prototype owners visible at L1", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "builtins.js"),
    "Namespace.Widget.prototype.mount = (node) => node;\n",
    "utf-8"
  );

  const inspect = await runAce(root, ["inspect", "builtins.js", "--level", "L1"]);
  assert.match(
    inspect.stdout,
    /Namespace\.Widget\.prototype\.mount = \(node\) \[owner not defined in this file: Namespace\.Widget\]/
  );
});

test("ace inspect L2 without symbols returns usage guidance", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "widget.js"),
    "function Widget() {}\nWidget.prototype.mount = (node) => node;\n",
    "utf-8"
  );

  const inspect = await runAce(root, ["inspect", "widget.js", "--level", "L2"]);
  assert.match(inspect.stdout, /widget\.js  \(L2 requires symbol names\)/);
  assert.match(
    inspect.stdout,
    /Usage: ace inspect widget\.js --level L2 --symbols name1,name2/
  );
  assert.match(
    inspect.stdout,
    /or: ace inspect widget\.js --level L2 --symbol name1 --symbol name2/
  );
  assert.match(
    inspect.stdout,
    /Tip: use ace inspect widget\.js --level L1 to browse signatures first\./
  );
  assert.match(
    inspect.stdout,
    /Tip: quote shell-special names like '\$foo' or '&--primary'\./
  );
  assert.doesNotMatch(inspect.stdout, /function Widget\(\)/);
});

test("ace inspect L2 accepts repeated --symbol flags", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "widget.js"),
    [
      "function Widget() {}",
      "Widget.prototype.mount = function mount(node) {",
      "  return node;",
      "};",
      "Widget.prototype.unmount = (node) => node;",
      "",
    ].join("\n"),
    "utf-8"
  );

  const inspect = await runAce(root, [
    "inspect",
    "widget.js",
    "--level",
    "L2",
    "--symbol",
    "mount",
    "--symbol",
    "unmount",
  ]);

  assert.match(inspect.stdout, /targeted read: mount, unmount/);
  assert.match(inspect.stdout, /Widget\.prototype\.mount = function mount\(node\)/);
  assert.match(inspect.stdout, /Widget\.prototype\.unmount = \(node\) => node;/);
});

test("ace inspect L2 includes attached JavaScript doc comments", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "widget.js"),
    [
      "/**",
      " * Mount a widget.",
      " */",
      "function mountWidget(node) {",
      "  return node;",
      "}",
      "",
    ].join("\n"),
    "utf-8"
  );

  const inspect = await runAce(root, [
    "inspect",
    "widget.js",
    "--level",
    "L2",
    "--symbol",
    "mountWidget",
  ]);

  assert.match(inspect.stdout, /\/\*\*/);
  assert.match(inspect.stdout, /\* Mount a widget\./);
  assert.match(inspect.stdout, /function mountWidget\(node\)/);
});

test("ace inspect L2 includes attached Python doc comments", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "helpers.py"),
    [
      "# Normalize the incoming name.",
      "# Keeps punctuation intact.",
      "def normalize_name(name):",
      "    return name",
      "",
    ].join("\n"),
    "utf-8"
  );

  const inspect = await runAce(root, [
    "inspect",
    "helpers.py",
    "--level",
    "L2",
    "--symbol",
    "normalize_name",
  ]);

  assert.match(inspect.stdout, /# Normalize the incoming name\./);
  assert.match(inspect.stdout, /# Keeps punctuation intact\./);
  assert.match(inspect.stdout, /def normalize_name\(name\):/);
});

test("ace search and inspect support property and kind filtering", async (t) => {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  await writeFile(
    join(root, "widget.js"),
    [
      "const FOO = 1;",
      "class Widget {",
      "  static SIZE = 3;",
      "  name = \"x\";",
      "  mount(node) {",
      "    return node;",
      "  }",
      "}",
      "",
    ].join("\n"),
    "utf-8"
  );

  await writeFile(
    join(root, "foo.ts"),
    [
      "export const BAR = 2;",
      "export class Foo {",
      "  private x = 3;",
      "}",
      "",
    ].join("\n"),
    "utf-8"
  );

  const constantSearch = await runAce(root, ["search", "BAR", "--kinds", "constant"]);
  assert.match(constantSearch.stdout, /constant BAR|\bBAR\b/);
  assert.doesNotMatch(constantSearch.stdout, /property x/);

  const propertySearch = await runAce(root, ["search", "name", "--kinds", "property"]);
  assert.match(propertySearch.stdout, /widget\.js:\d+\s+(property name|name = "x")/);
  assert.doesNotMatch(propertySearch.stdout, /class Widget/);

  const inspect = await runAce(root, [
    "inspect",
    "widget.js",
    "--level",
    "L1",
    "--kinds",
    "property,method",
  ]);
  assert.match(inspect.stdout, /^(L\d+ )?static SIZE = 3$/m);
  assert.match(inspect.stdout, /^(L\d+ )?name = "x"$/m);
  assert.match(inspect.stdout, /^(L\d+ )?mount\(node\)$/m);
  assert.doesNotMatch(inspect.stdout, /^class Widget$/m);
});
