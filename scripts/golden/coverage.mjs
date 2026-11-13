#!/usr/bin/env node
// TEMPORARY (Rust port, deleted at cutover). Measures how much of the oracle's node-kind vocabulary
// the goldens exercise.
//
// "Referenced" pairs (grammar, node kind): every string literal in src/parser.ts that is also the name of
// a NAMED node type in that grammar. This over-approximates what the oracle acts on (a literal such as
// "function" can be a symbol kind and a node kind) but misses nothing it names in a table or comparison.
// "Covered": some golden source of that grammar contains a node of that kind.
//
// usage: node scripts/golden/coverage.mjs [--markdown]

import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import Parser from "tree-sitter";
import { stripMacros } from "../../dist/macros.js";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const require = createRequire(join(repo, "package.json"));
const parserSource = readFileSync(join(repo, "src/parser.ts"), "utf8");

// Extension -> grammar, read from the oracle's own table.
const mapBlock = parserSource.slice(parserSource.indexOf("const languageMap"), parserSource.indexOf("const loadedLanguages"));
const grammarOfExt = new Map();
for (const m of mapBlock.matchAll(/^\s+(\w+): \{ module: "([^"]+)"(?:, sub: "(\w+)")? \}/gm)) {
  const module = m[2].replace(/\/bindings\/node\/index\.js$/, "");
  grammarOfExt.set(m[1], { module: m[2], key: m[3] ? `${module}:${m[3]}` : module, sub: m[3] });
}
const literals = new Set([...parserSource.replace(mapBlock, "").matchAll(/"([a-z][a-z0-9_]*)"/g)].map((m) => m[1]));

const languages = new Map(); // key -> { language, named:Set }
async function grammar(g) {
  if (languages.has(g.key)) return languages.get(g.key);
  const mod = await import(require.resolve(g.module));
  const language = g.sub ? mod.default?.[g.sub] ?? mod[g.sub] : mod.default ?? mod;
  const named = new Set(language.nodeTypeInfo.filter((t) => t.named).map((t) => t.type));
  const entry = { language, named, seen: new Set(), goldens: 0 };
  languages.set(g.key, entry);
  return entry;
}

const dir = join(repo, "tests/golden/parse");
for (const file of readdirSync(dir)) {
  const golden = JSON.parse(readFileSync(join(dir, file), "utf8"));
  const ext = golden.path.slice(golden.path.lastIndexOf(".") + 1).toLowerCase();
  const g = grammarOfExt.get(ext);
  if (!g) continue;
  const entry = await grammar(g);
  const source = golden.macroRules?.length ? stripMacros(golden.source, golden.macroRules) : golden.source;
  const parser = new Parser();
  parser.setLanguage(entry.language);
  const cursor = parser.parse(source).walk();
  entry.goldens++;
  for (let done = false; !done; ) {
    if (cursor.nodeIsNamed) entry.seen.add(cursor.nodeType);
    if (cursor.gotoFirstChild() || cursor.gotoNextSibling()) continue;
    for (;;) {
      if (!cursor.gotoParent()) { done = true; break; }
      if (cursor.gotoNextSibling()) break;
    }
  }
}
// Grammars that no golden touched still count their referenced kinds as uncovered.
for (const g of new Map([...grammarOfExt].map(([, v]) => [v.key, v])).values()) await grammar(g);

let total = 0, covered = 0;
const rows = [];
for (const [key, e] of [...languages].sort(([a], [b]) => (a < b ? -1 : 1))) {
  const referenced = [...literals].filter((k) => e.named.has(k)).sort();
  const hit = referenced.filter((k) => e.seen.has(k));
  const miss = referenced.filter((k) => !e.seen.has(k));
  total += referenced.length; covered += hit.length;
  rows.push({ key, goldens: e.goldens, referenced: referenced.length, covered: hit.length, miss });
}
if (process.argv.includes("--markdown")) {
  console.log("| Grammar | Goldens | Referenced kinds | Covered | Not covered |\n|---|---:|---:|---:|---|");
  for (const r of rows) console.log(`| ${r.key} | ${r.goldens} | ${r.referenced} | ${r.covered} | ${r.miss.join(", ") || "none"} |`);
  console.log(`\nTotal: ${covered} of ${total} (grammar, kind) pairs covered.`);
} else {
  for (const r of rows) console.log(`${r.key.padEnd(34)} goldens ${String(r.goldens).padStart(3)}  referenced ${String(r.referenced).padStart(3)}  covered ${String(r.covered).padStart(3)}  missing ${r.miss.length}`);
  console.log(`TOTAL covered ${covered} of ${total}`);
}
