// Macro stripping for C/C++ sources.
//
// tree-sitter cannot expand macros, so calling-convention / compat wrappers
// (`STDMETHODCALLTYPE`, `CALLBACK`, `CPP_11(: Int)`) produce error-recovered
// trees with junk names. Like ctags' `-I`, we blank those tokens before
// parsing — replacing them with spaces so line numbers stay intact. Only
// macros that are structurally empty (or identity wrappers) are ever
// stripped; anything with a real body is left alone.

import { readFileSync } from "fs";
import { compareCodePoints } from "./util.js";
import { resolve } from "path";

export type MacroMode = "empty" | "empty-call" | "identity";

export interface MacroRule {
  name: string;
  mode: MacroMode;
}

const IDENTIFIER = /^[A-Za-z_][A-Za-z0-9_]*$/;

// Spec syntax (mirrors ctags `-I`):
//   NAME      object-like macro that expands to nothing
//   NAME()    function-like macro whose whole invocation expands to nothing
//   NAME(=)   function-like macro that expands to its argument (identity)
export function parseMacroSpec(spec: string): MacroRule | null {
  const trimmed = spec.trim();
  let match = trimmed.match(/^([A-Za-z_][A-Za-z0-9_]*)\(\s*=\s*\)$/);
  if (match) return { name: match[1], mode: "identity" };
  match = trimmed.match(/^([A-Za-z_][A-Za-z0-9_]*)\(\s*\)$/);
  if (match) return { name: match[1], mode: "empty-call" };
  if (IDENTIFIER.test(trimmed)) return { name: trimmed, mode: "empty" };
  return null;
}

export function formatMacroSpec(rule: MacroRule): string {
  switch (rule.mode) {
    case "identity":
      return `${rule.name}(=)`;
    case "empty-call":
      return `${rule.name}()`;
    default:
      return rule.name;
  }
}

// Reads `ignoreMacros` from `<root>/.ace.json`, if present.
export function loadMacroConfig(projectRoot: string): MacroRule[] {
  let raw: string;
  try {
    raw = readFileSync(resolve(projectRoot, ".ace.json"), "utf-8");
  } catch {
    return [];
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error(".ace.json is not valid JSON");
  }

  const specs = (parsed as { ignoreMacros?: unknown })?.ignoreMacros;
  if (specs === undefined) return [];
  if (!Array.isArray(specs) || !specs.every((spec) => typeof spec === "string")) {
    throw new Error(".ace.json: ignoreMacros must be an array of strings");
  }

  const rules: MacroRule[] = [];
  for (const spec of specs) {
    const rule = parseMacroSpec(spec);
    if (!rule) {
      throw new Error(`.ace.json: invalid ignoreMacros entry "${spec}" (use NAME, NAME(), or NAME(=))`);
    }
    rules.push(rule);
  }
  return rules;
}

// Discovers macros defined in the project itself that are provably safe to
// strip: `#define X` (empty body), `#define X(a, b)` (empty body), and
// `#define X(a) a` (identity).
const EMPTY_OBJECT = /^\s*#\s*define\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:\/[/*].*)?$/;
const EMPTY_CALL = /^\s*#\s*define\s+([A-Za-z_][A-Za-z0-9_]*)\(\s*(?:[A-Za-z_][A-Za-z0-9_]*(?:\s*,\s*[A-Za-z_][A-Za-z0-9_]*)*)?\s*\)\s*(?:\/[/*].*)?$/;
const IDENTITY = /^\s*#\s*define\s+([A-Za-z_][A-Za-z0-9_]*)\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:\/[/*].*)?$/;

export function seedMacroRules(source: string): MacroRule[] {
  const rules: MacroRule[] = [];
  for (const line of source.split(/\r?\n/)) {
    if (!line.includes("#")) continue;
    if (line.trimEnd().endsWith("\\")) continue; // multi-line body: not empty

    let match = line.match(IDENTITY);
    if (match) {
      if (match[2] === match[3]) rules.push({ name: match[1], mode: "identity" });
      continue;
    }
    match = line.match(EMPTY_CALL);
    if (match) {
      rules.push({ name: match[1], mode: "empty-call" });
      continue;
    }
    match = line.match(EMPTY_OBJECT);
    if (match) {
      rules.push({ name: match[1], mode: "empty" });
    }
  }
  return rules;
}

// Merges rule lists. Earlier lists win over later ones (explicit config over
// seeded rules). Within one list a macro defined both ways
// (`#define CPP_11(x) x` under C++11, `#define CPP_11(x)` otherwise) keeps
// the identity form, which preserves the wrapped source.
const MODE_PRIORITY: Record<MacroMode, number> = { identity: 2, "empty-call": 1, empty: 0 };

export function mergeMacroRules(...lists: MacroRule[][]): MacroRule[] {
  const byName = new Map<string, MacroRule>();
  const settled = new Set<string>();
  for (const list of lists) {
    const fromThisList = new Set<string>();
    for (const rule of list) {
      if (settled.has(rule.name)) continue;
      const current = byName.get(rule.name);
      if (!current || MODE_PRIORITY[rule.mode] > MODE_PRIORITY[current.mode]) {
        byName.set(rule.name, rule);
      }
      fromThisList.add(rule.name);
    }
    for (const name of fromThisList) settled.add(name);
  }
  return Array.from(byName.values()).sort((a, b) => compareCodePoints(a.name, b.name));
}

// Stable identity for cache invalidation.
export function macroRulesKey(rules: MacroRule[]): string {
  return mergeMacroRules(rules).map(formatMacroSpec).join(",");
}

function blank(text: string): string {
  // Preserve newlines so positions on later lines are unaffected.
  return text.replace(/[^\n]/g, " ");
}

function isIdentifierChar(ch: string | undefined): boolean {
  return ch !== undefined && /[A-Za-z0-9_]/.test(ch);
}

// Finds the index of the `)` matching the `(` at `openIndex`, or -1.
function matchingParen(source: string, openIndex: number): number {
  let depth = 0;
  for (let i = openIndex; i < source.length; i++) {
    const ch = source[i];
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

export function stripMacros(source: string, rules: MacroRule[]): string {
  if (rules.length === 0) return source;

  let result = source;
  for (const rule of rules) {
    let searchFrom = 0;
    while (true) {
      const index = result.indexOf(rule.name, searchFrom);
      if (index === -1) break;
      searchFrom = index + rule.name.length;

      // Whole-word match only.
      if (isIdentifierChar(result[index - 1]) || isIdentifierChar(result[index + rule.name.length])) {
        continue;
      }

      // Never strip the macro's own #define line.
      const lineStart = result.lastIndexOf("\n", index) + 1;
      if (/^\s*#\s*define\b/.test(result.slice(lineStart, index))) {
        continue;
      }

      if (rule.mode === "empty") {
        result = result.slice(0, index) + blank(rule.name) + result.slice(index + rule.name.length);
        continue;
      }

      // Function-like: require `(` after optional whitespace.
      let openIndex = index + rule.name.length;
      while (openIndex < result.length && /[ \t]/.test(result[openIndex])) openIndex++;
      if (result[openIndex] !== "(") continue;
      const closeIndex = matchingParen(result, openIndex);
      if (closeIndex === -1) continue;

      if (rule.mode === "empty-call") {
        result =
          result.slice(0, index) + blank(result.slice(index, closeIndex + 1)) + result.slice(closeIndex + 1);
      } else {
        // identity: keep the argument, blank `NAME(` and `)`.
        result =
          result.slice(0, index) +
          blank(result.slice(index, openIndex + 1)) +
          result.slice(openIndex + 1, closeIndex) +
          " " +
          result.slice(closeIndex + 1);
      }
    }
  }
  return result;
}
