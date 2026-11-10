// Module-loader hook: wraps parseFile, stripMacros and seedMacroRules in the compiled oracle so
// each call appends one NDJSON record to $ACE_GOLDEN_DIR/<pid>.ndjson. Does nothing when
// ACE_GOLDEN_DIR is unset. Calls pass through unchanged; only the recording is added.

const RECORDER = `
import { appendFileSync as __aceAppend, mkdirSync as __aceMkdir } from "node:fs";
function __aceRecord(record) {
  const dir = process.env.ACE_GOLDEN_DIR;
  if (!dir) return;
  __aceMkdir(dir, { recursive: true });
  __aceAppend(dir + "/" + process.pid + ".ndjson", JSON.stringify(record) + "\\n");
}
`;

function wrap(source, specs, extra) {
  let out = source;
  for (const { name, signature } of specs) {
    const exported = new RegExp(`export (async )?function ${name}\\(`);
    if (!exported.test(out)) throw new Error(`golden hook: ${name} not found`);
    out = out.replace(exported, (_, isAsync) => `${isAsync ?? ""}function ${name}__original(`);
    out += `\n${signature}\n`;
  }
  return RECORDER + out + extra;
}

export async function load(url, context, nextLoad) {
  const result = await nextLoad(url, context);
  if (result.format !== "module" || result.source == null) return result;
  const text = result.source.toString();
  if (url.endsWith("/dist/parser.js")) {
    return { ...result, source: wrap(text, [{
      name: "parseFile",
      signature: `export async function parseFile(rawContent, filePath, options = {}) {
  const result = await parseFile__original(rawContent, filePath, options);
  __aceRecord({ kind: "parse", path: filePath, source: rawContent, macroRules: options.macroRules ?? null, result });
  return result;
}`,
    }], "") };
  }
  if (url.endsWith("/dist/macros.js")) {
    return { ...result, source: wrap(text, [
      { name: "stripMacros", signature: `export function stripMacros(source, rules) {
  const output = stripMacros__original(source, rules);
  __aceRecord({ kind: "stripMacros", source, rules, output });
  return output;
}` },
      { name: "seedMacroRules", signature: `export function seedMacroRules(source) {
  const rules = seedMacroRules__original(source);
  __aceRecord({ kind: "seedMacroRules", source, rules });
  return rules;
}` },
    ], "") };
  }
  return result;
}
