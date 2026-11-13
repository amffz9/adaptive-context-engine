// Parses every supported file under tests/fixtures once, through the recording hook.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { parseFile, supportedExtensions } from "../../dist/parser.js";
import { kotlinExtras } from "./kotlin-extras.mjs";

const root = fileURLToPath(new URL("../../tests/fixtures", import.meta.url));
const supported = new Set(supportedExtensions());
const files = [];
(function walk(dir) {
  for (const name of readdirSync(dir).sort()) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path);
    else files.push(path);
  }
})(root);
let count = 0;
for (const path of files) {
  const ext = path.slice(path.lastIndexOf(".") + 1).toLowerCase();
  if (!supported.has(ext)) continue;
  await parseFile(readFileSync(path, "utf8"), relative(root, path));
  count++;
}
for (const [ext, source] of kotlinExtras) {
  await parseFile(source, `extra.${ext}`);
  count++;
}
console.error(`parsed ${count} fixture files`);
