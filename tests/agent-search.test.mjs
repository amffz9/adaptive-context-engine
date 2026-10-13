import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import test from "node:test";
import { tempFixturePrefix } from "./helpers.mjs";
import { runAce } from "./cli-helpers.mjs";

// Searches agents actually ran against a real PHP/JS codebase, reduced to
// fixtures. Each case once sent an agent back to grep.

async function project(t, files) {
  const root = await mkdtemp(tempFixturePrefix());
  t.after(async () => {
    await rm(root, { recursive: true, force: true });
  });
  for (const [path, content] of Object.entries(files)) {
    await mkdir(dirname(join(root, path)), { recursive: true });
    await writeFile(join(root, path), content, "utf-8");
  }
  return root;
}

async function aceJson(root, args) {
  const result = await runAce(root, [...args, "--json", "--quiet"]);
  assert.ok(result.stdout, `no output for ${args.join(" ")}: ${result.stderr}`);
  return { code: result.code, body: JSON.parse(result.stdout) };
}

async function indexedFiles(root) {
  const { body } = await aceJson(root, ["ls", "--tree"]);
  return JSON.stringify(body.data);
}

const minifiedLine = `var a=1;${"function f(){return 1};".repeat(250)}\n`;

test("generated and minified files are not indexed", async (t) => {
  const root = await project(t, {
    "src/app.js": "export function appMain() { return 1; }\n",
    "src/vendor.min.js": "function vendorMin(){return 1}\n",
    "src/style.min.css": ".vendor-min { color: red; }\n",
    "src/editor.bundle.js": "var Editor=(()=>{function bundled(){}return{bundled}})();\n",
    "src/huge.js": minifiedLine.repeat(3),
  });

  const listing = await indexedFiles(root);
  assert.match(listing, /app\.js/);
  for (const skipped of ["vendor.min.js", "style.min.css", "editor.bundle.js", "huge.js"]) {
    assert.doesNotMatch(listing, new RegExp(skipped.replace(/\./g, "\\.")), skipped);
  }
  const { code } = await aceJson(root, ["search", "vendorMin"]);
  assert.equal(code, 3);
});

test("a hand-written file with one long line is still indexed", async (t) => {
  const body = Array.from({ length: 40 }, (_, i) => `export function helper${i}() { return ${i}; }`).join("\n");
  const root = await project(t, {
    "src/data.js": `export const TABLE = "${"x".repeat(5000)}";\n${body}\n`,
  });

  const { code, body: result } = await aceJson(root, ["search", "helper7", "--exact"]);
  assert.equal(code, 0);
  assert.equal(result.data.results[0].name, "helper7");
});

test("signatures of large values are capped but the body stays inspectable", async (t) => {
  const inner = Array.from({ length: 50 }, (_, i) => `  function part${i}() { return ${i}; }`).join("\n");
  const root = await project(t, {
    "src/big.js": `var Big = (function () {\n${inner}\n  return { part0: part0 };\n})();\n`,
  });

  const { body: search } = await aceJson(root, ["search", "Big", "--exact"]);
  const signature = search.data.results[0].signature;
  assert.ok(signature.length <= 202, `signature is ${signature.length} chars`);
  assert.match(signature, /^var Big = \(function \(\) \{/);
  assert.ok(signature.endsWith("…"));

  const inspect = await runAce(root, ["inspect", "src/big.js", "--level", "L2", "--symbol", "Big", "--quiet"]);
  assert.equal(inspect.code, 0);
  assert.match(inspect.stdout, /function part49\(\)/);
});

test("long parameter lists keep their full signature", async (t) => {
  const params = Array.from({ length: 20 }, (_, i) => `string $parameterNumber${i} = ''`).join(", ");
  const root = await project(t, {
    "src/Component.php": `<?php\nclass Component {\n    public static function Card(${params}): string { return ''; }\n}\n`,
  });

  const { body } = await aceJson(root, ["search", "Card", "--exact"]);
  assert.match(body.data.results[0].signature, /\$parameterNumber19 = ''\): string$/);
});

test("a search with no name match says so before the partial matches", async (t) => {
  const root = await project(t, {
    "src/pm.php": [
      "<?php",
      "",
      "/** Paginate a query. */",
      "function pm_paginate($query, $bindings, $tiebreaker_column) { return []; }",
      "",
      "/** Mark the query row as tracked. */",
      "function markRow($queryRow, $trackId) { return 1; }",
      "",
    ].join("\n"),
  });

  // "$tQ" splits into "$t" and "q"; neither is a whole word in pm_paginate.
  const none = await runAce(root, ["search", "$tQ", "--quiet"]);
  assert.equal(none.code, 3, none.stdout);

  const partial = await runAce(root, ["search", "query tracked", "--quiet"]);
  assert.equal(partial.code, 0);
  assert.match(partial.stdout, /^No symbol named "query tracked"\. Partial matches:\n/);
  assert.match(partial.stdout, /function markRow/);
  const { body } = await aceJson(root, ["search", "query tracked"]);
  assert.equal(body.data.nameMatched, false);
  assert.equal(body.data.results[0].nameMatch, false);
});

test("a search that matches a name has no partial-match header", async (t) => {
  const root = await project(t, {
    "src/rows.js": "export function rowStatus(row) { return row.status; }\n",
  });

  const found = await runAce(root, ["search", "rowStatus", "--quiet"]);
  assert.equal(found.code, 0);
  assert.doesNotMatch(found.stdout, /No symbol named/);
  const { body } = await aceJson(root, ["search", "rowStat"]);
  assert.equal(body.data.nameMatched, true);
  assert.equal(body.data.results[0].nameMatch, true);
});

test("short query words match whole words, longer ones may prefix", async (t) => {
  const root = await project(t, {
    "src/db.php": [
      "<?php",
      "function runQuery($query) { return 1; }",
      "",
      "/** Split a script into statements. */",
      "function splitBatches($sql) { return []; }",
      "",
    ].join("\n"),
  });

  // Before, "q" matched inside "$query" and "run" in the signature: a hit.
  const { code: shortWord } = await aceJson(root, ["search", "q run"]);
  assert.equal(shortWord, 3, "q is not a word anywhere");
  const { body: prefix } = await aceJson(root, ["search", "split statement"]);
  assert.equal(prefix.data.results[0].name, "splitBatches");
});

test("PHP traits and their members are indexed", async (t) => {
  const root = await project(t, {
    "src/DB/DBMethods.php": [
      "<?php",
      "namespace COC\\DB;",
      "",
      "trait DBMethods",
      "{",
      "    protected static function db_fetchAll($query, $bindings = []) { return []; }",
      "    public $connection;",
      "}",
      "",
    ].join("\n"),
    "src/Report.php": "<?php\nfunction fetchReport() { return []; }\n",
  });

  const { body: trait } = await aceJson(root, ["search", "DBMethods", "--exact"]);
  assert.equal(trait.data.results[0].kind, "trait");
  const { body: method } = await aceJson(root, ["search", "db_fetchAll"]);
  assert.equal(method.data.results[0].name, "db_fetchAll");
  assert.equal(method.data.results[0].file, "src/DB/DBMethods.php");
  const { body: property } = await aceJson(root, ["search", "connection", "--kinds", "property"]);
  assert.equal(property.data.results[0].name, "$connection");
});

test("chained prototype assignments index every link", async (t) => {
  const root = await project(t, {
    "src/dom.js": [
      "Document.prototype.$tQ = HTMLElement.prototype.$tQ = HTMLElement.prototype.templateQuery = function (selector) {",
      "  return this.querySelector(selector);",
      "};",
      "",
      "Element.prototype.$empty = function () {",
      "  this.replaceChildren();",
      "};",
      "",
    ].join("\n"),
  });

  const { body: chained } = await aceJson(root, ["search", "$tQ", "--exact"]);
  const owners = chained.data.results.map((result) => result.signature.length < 120 && result.lineStart);
  assert.equal(chained.data.results.length, 2, JSON.stringify(chained.data.results));
  assert.deepEqual(owners, [1, 1]);
  assert.match(chained.data.results[0].signature, /= function \(selector\)$/);
  const { body: alias } = await aceJson(root, ["search", "templateQuery", "--exact"]);
  assert.equal(alias.data.results[0].kind, "method");

  const outline = await runAce(root, ["inspect", "src/dom.js", "--level", "L0", "--quiet"]);
  assert.match(outline.stdout, /\$empty/, "a plain prototype assignment still works");
});

const componentFiles = {
  "src/Component.php": [
    "<?php",
    "namespace COC\\UI;",
    "",
    "class Component",
    "{",
    "    public static function Select(string $name, array $options): string { return ''; }",
    "    public static function Field(string $name): string { return ''; }",
    "}",
    "",
  ].join("\n"),
  "src/Picker.php": "<?php\nclass Picker\n{\n    public static function Select(): string { return ''; }\n}\n",
  "src/search.js": [
    "/** Marks the selected row and keeps the selection in the component state. */",
    "export function markSelected(id) { return id; }",
    "",
  ].join("\n"),
};

test("qualified names rank the owner's member first", async (t) => {
  const root = await project(t, componentFiles);

  for (const query of ["Component::Select", "Component.Select", "Component->Select", "COC\\UI\\Component::Select"]) {
    const { body } = await aceJson(root, ["search", query]);
    const top = body.data.results[0];
    assert.equal(`${top.file}:${top.name}`, "src/Component.php:Select", query);
    assert.equal(body.data.nameMatched, true, query);
  }
});

test("a leading declaration keyword filters by kind", async (t) => {
  const root = await project(t, {
    ...componentFiles,
    "src/Asset.php": [
      "<?php",
      "namespace App\\Models;",
      "",
      "class Asset",
      "{",
      "    public static function search(): array { return []; }",
      "}",
      "",
    ].join("\n"),
    "src/assets.js": "/** List each asset class. */\nexport function assetList() { return []; }\n",
    "src/DBMethods.php": "<?php\ntrait DBMethods\n{\n    protected static function db_fetchAll($query) { return []; }\n}\n",
  });

  const { body: asClass } = await aceJson(root, ["search", "class Asset"]);
  assert.equal(asClass.data.results[0].name, "Asset");
  assert.ok(asClass.data.results.every((result) => result.kind === "class"), JSON.stringify(asClass.data.results));

  const { body: asFunction } = await aceJson(root, ["search", "function db_fetchAll"]);
  assert.equal(asFunction.data.results[0].name, "db_fetchAll");

  const { body: namespaced } = await aceJson(root, ["search", "App\\Models\\Asset"]);
  assert.equal(namespaced.data.results[0].name, "Asset");
  assert.equal(namespaced.data.results[0].kind, "class");
});

test("keyword and qualified forms fall back to plain search when nothing matches", async (t) => {
  const root = await project(t, {
    "src/dialog.js": "export function openDialog() { return 1; }\n",
  });

  const { body } = await aceJson(root, ["search", "function openDialo"]);
  assert.equal(body.data.results[0].name, "openDialog");
});

test("definitions inside if-guards are indexed, their locals are not", async (t) => {
  const root = await project(t, {
    "src/dom.ts": [
      "if (!HTMLElement.prototype.templateQuery) {",
      "    Document.prototype.$tQ =",
      "        HTMLElement.prototype.$tQ =",
      "            HTMLElement.prototype.templateQuery = function (selector: string) {",
      "                return this.querySelector(selector);",
      "            };",
      "} else {",
      "    function fallbackQuery() {}",
      "}",
      "if (ready) { const guardedLocal = 2; }",
      "",
    ].join("\n"),
    "src/helpers.php": "<?php\nif (!function_exists('hsc')) {\n    function hsc($value) { return $value; }\n}\n",
  });

  for (const name of ["$tQ", "templateQuery", "fallbackQuery", "hsc"]) {
    const { code, body } = await aceJson(root, ["search", name, "--exact"]);
    assert.equal(code, 0, name);
    assert.equal(body.data.results[0].name, name);
  }
  const { code } = await aceJson(root, ["search", "guardedLocal", "--exact"]);
  assert.equal(code, 4);
});
