import type { QueryMatch } from "./contracts.js";
import type { FileIndex, SymbolInfo } from "./types.js";

function tokenize(text: string): string[] {
  return text
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9$]+/)
    .map((part) => part.trim().toLowerCase())
    .filter(Boolean);
}

function pathPrefixSimilarity(a?: string, b?: string): number {
  if (!a || !b) return 0;

  const aParts = a.split(/[\\/]+/).filter(Boolean);
  const bParts = b.split(/[\\/]+/).filter(Boolean);
  let count = 0;
  while (count < aParts.length && count < bParts.length && aParts[count] === bParts[count]) {
    count++;
  }
  return count;
}

function pushMatches(
  bucket: string[],
  prefix: string,
  tokens: string[],
  haystack: string
): number {
  let hits = 0;
  for (const token of tokens) {
    if (haystack.includes(token)) {
      bucket.push(`${prefix}:${token}`);
      hits++;
    }
  }
  return hits;
}

function scoreSymbol(
  file: FileIndex,
  symbol: SymbolInfo,
  queryTokens: string[],
  from?: string,
  exact = false,
  rawQuery = ""
): QueryMatch | null {
  const matchedOn: string[] = [];
  const name = symbol.name.toLowerCase();
  const signature = symbol.signature.toLowerCase();
  const doc = (symbol.docComment ?? "").toLowerCase();
  const path = file.relativePath.toLowerCase();

  const nameHits = pushMatches(matchedOn, "name", queryTokens, name);
  const signatureHits = pushMatches(matchedOn, "signature", queryTokens, signature);
  const docHits = pushMatches(matchedOn, "doc", queryTokens, doc);
  const pathHits = pushMatches(matchedOn, "path", queryTokens, path);
  const referenceHits = file.references.filter((reference) =>
    queryTokens.some((token) => reference.name.toLowerCase().includes(token))
  ).length;

  const exactName = symbol.name.toLowerCase() === rawQuery.toLowerCase();
  const exactSegment = name.split(".").at(-1) === rawQuery.toLowerCase();

  if (exact && !exactName && !exactSegment) {
    return null;
  }

  if (nameHits + signatureHits + docHits + pathHits === 0 && !exactName && !exactSegment) {
    return null;
  }

  let score = 0;
  if (exactName || exactSegment) score += 500;
  if (nameHits === queryTokens.length && nameHits > 0) score += 300;
  if (nameHits + docHits + signatureHits + pathHits >= queryTokens.length) score += 150;
  score += nameHits * 90;
  score += signatureHits * 35;
  score += docHits * 25;
  score += pathHits * 20;
  score += referenceHits * 3;
  if (symbol.exported) score += 15;
  score += pathPrefixSimilarity(from, file.relativePath) * 20;

  return {
    file: file.relativePath,
    line: symbol.lineStart,
    kind: symbol.kind,
    symbol: symbol.name,
    signature: symbol.signature,
    score,
    matchedOn: Array.from(new Set(matchedOn)),
    suggestedCommand: `ace inspect ${file.relativePath} --symbol ${symbol.name}`,
  };
}

function scoreFile(
  file: FileIndex,
  queryTokens: string[],
  from?: string,
  exact = false,
  rawQuery = ""
): QueryMatch | null {
  const path = file.relativePath.toLowerCase();
  const matchedOn: string[] = [];
  const pathHits = pushMatches(matchedOn, "path", queryTokens, path);
  const importHits = file.imports.filter((imp) =>
    queryTokens.some(
      (token) =>
        imp.source.toLowerCase().includes(token) ||
        imp.names.some((name) => name.toLowerCase().includes(token))
    )
  ).length;

  const exactPath = path === rawQuery.toLowerCase();
  if (exact && !exactPath) {
    return null;
  }

  if (pathHits === 0 && importHits === 0 && !exactPath) {
    return null;
  }

  const score =
    (exactPath ? 500 : 0) +
    pathHits * 40 +
    importHits * 15 +
    pathPrefixSimilarity(from, file.relativePath) * 20;

  return {
    file: file.relativePath,
    score,
    matchedOn: Array.from(new Set(matchedOn)),
    suggestedCommand: `ace inspect ${file.relativePath}`,
  };
}

export function runQuery(
  files: FileIndex[],
  options: { query: string; from?: string; max?: number; exact?: boolean }
): QueryMatch[] {
  const queryTokens = tokenize(options.query);
  const results: QueryMatch[] = [];

  for (const file of files) {
    for (const symbol of file.symbols) {
      const match = scoreSymbol(
        file,
        symbol,
        queryTokens,
        options.from,
        options.exact ?? false,
        options.query
      );
      if (match) {
        results.push(match);
      }
    }

    const fileMatch = scoreFile(
      file,
      queryTokens,
      options.from,
      options.exact ?? false,
      options.query
    );
    if (fileMatch) {
      results.push(fileMatch);
    }
  }

  results.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    const pathCmp = a.file.localeCompare(b.file);
    if (pathCmp !== 0) return pathCmp;
    return (a.line ?? 0) - (b.line ?? 0);
  });

  return results.slice(0, options.max ?? 20);
}
